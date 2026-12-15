//! Circulation des images : toujours la plus récente, jamais de file d'attente qui s'allonge.
//!  - `Latest` : la dernière image reçue de la caméra. Si le traitement est occupé, elle est remplacée.
//!  - `Flow` : limite le nombre d'images en cours de traitement, puis espace régulièrement celles qui
//!    sortent (les images générées arrivent collées à la vraie, ce qui donnait des saccades).
use std::{
    collections::VecDeque,
    io::{Read, Write},
    sync::{
        atomic::{AtomicBool, Ordering},
        Condvar, Mutex,
    },
    thread,
    time::{Duration, Instant},
};

#[derive(Default)]
struct Slot {
    frame: Option<(Vec<u8>, Instant)>,
    spare: Vec<u8>,
    lost: u32,
    ended: bool,
}
pub struct Latest {
    pub bytes: usize,
    slot: Mutex<Slot>,
    wake: Condvar,
}
impl Latest {
    pub fn new(bytes: usize) -> Self {
        Self {
            bytes,
            slot: Mutex::default(),
            wake: Condvar::new(),
        }
    }
    pub fn read_from(&self, source: &mut impl Read) {
        let mut buffer = vec![0; self.bytes];
        while source.read_exact(&mut buffer).is_ok() {
            let mut slot = self.slot.lock().unwrap();
            let spare = std::mem::take(&mut slot.spare);
            let replaced = slot.frame.replace((buffer, Instant::now()));
            slot.lost += replaced.is_some() as u32;
            buffer = replaced.map_or(spare, |(old, _)| old);
            buffer.resize(self.bytes, 0);
            self.wake.notify_all();
        }
        self.slot.lock().unwrap().ended = true;
        self.wake.notify_all();
    }
    pub fn ended(&self) -> bool {
        self.slot.lock().unwrap().ended
    }
    pub fn take_lost(&self) -> u32 {
        std::mem::take(&mut self.slot.lock().unwrap().lost)
    }
    fn take(&self) -> Option<(Vec<u8>, Instant)> {
        let slot = self.slot.lock().unwrap();
        let (mut slot, _) = self
            .wake
            .wait_timeout_while(slot, Duration::from_millis(100), |slot| {
                slot.frame.is_none() && !slot.ended
            })
            .unwrap();
        slot.frame.take()
    }
    fn give_back(&self, buffer: Vec<u8>) {
        self.slot.lock().unwrap().spare = buffer;
    }
}

struct State {
    sent: u64,
    /// Moment de réception des images envoyées au traitement, la plus ancienne portant le numéro `oldest`.
    captured: VecDeque<Instant>,
    oldest: u64,
    produced: u64,
    ready: VecDeque<(Vec<u8>, Instant)>,
    spare: Vec<Vec<u8>>,
    limit: u64,
    stopped: bool,
    due: Instant,
}
pub struct Flow {
    native: u64,
    wanted: u64,
    state: Mutex<State>,
    wake: Condvar,
}
impl Flow {
    pub fn new(native: u32, wanted: u32) -> Self {
        Self {
            native: native as u64,
            wanted: wanted as u64,
            state: Mutex::new(State {
                sent: 0,
                captured: VecDeque::new(),
                oldest: 0,
                produced: 0,
                ready: VecDeque::new(),
                spare: Vec::new(),
                // Créer une image demande aussi la suivante : une de plus en cours.
                limit: if wanted > native { 3 } else { 2 },
                stopped: false,
                due: Instant::now(),
            }),
            wake: Condvar::new(),
        }
    }
    /// Combien d'images de la caméra sont encore dans le traitement.
    fn waiting(&self, state: &State) -> u64 {
        state
            .sent
            .saturating_sub(state.produced * self.native / self.wanted)
    }

    pub fn feed(&self, frames: &Latest, target: &mut impl Write) {
        loop {
            let mut state = self.state.lock().unwrap();
            let mut seen = state.produced;
            while !state.stopped && self.waiting(&state) >= state.limit {
                let (next, timeout) = self
                    .wake
                    .wait_timeout(state, Duration::from_millis(400))
                    .unwrap();
                state = next;
                // Rien ne sort du tout : le traitement a besoin d'une image de plus pour avancer.
                if timeout.timed_out() && state.produced == seen && state.limit < 12 {
                    state.limit += 1;
                }
                seen = state.produced;
            }
            if state.stopped {
                return;
            }
            drop(state);
            // Prise seulement maintenant : c'est donc bien la plus récente.
            let Some((frame, captured)) = frames.take() else {
                if frames.ended() {
                    return;
                }
                continue;
            };
            {
                let mut state = self.state.lock().unwrap();
                state.sent += 1;
                state.captured.push_back(captured);
            }
            if target.write_all(&frame).is_err() {
                return;
            }
            frames.give_back(frame);
        }
    }

    pub fn collect(&self, source: &mut impl Read, bytes: usize) {
        let mut buffer = vec![0; bytes];
        while source.read_exact(&mut buffer).is_ok() {
            let mut state = self.state.lock().unwrap();
            if state.stopped {
                return;
            }
            let origin = state.produced * self.native / self.wanted;
            while state.oldest < origin && state.captured.len() > 1 {
                state.captured.pop_front();
                state.oldest += 1;
            }
            let captured = state.captured.front().copied().unwrap_or_else(Instant::now);
            state.produced += 1;
            state.ready.push_back((buffer, captured));
            // Jamais plus d'un groupe d'images générées en attente d'affichage.
            while state.ready.len() as u64 > self.wanted.div_ceil(self.native) {
                if let Some((old, _)) = state.ready.pop_front() {
                    state.spare.push(old);
                }
            }
            buffer = state.spare.pop().unwrap_or_default();
            buffer.resize(bytes, 0);
            self.wake.notify_all();
        }
        self.stop();
    }

    /// La prochaine image à montrer, au bon moment. `None` : c'est terminé.
    pub fn next(&self, cancel: &AtomicBool) -> Option<(Vec<u8>, Instant)> {
        let mut state = self.state.lock().unwrap();
        loop {
            if cancel.load(Ordering::Relaxed) || state.stopped {
                return None;
            }
            if !state.ready.is_empty() {
                break;
            }
            state = self
                .wake
                .wait_timeout(state, Duration::from_millis(100))
                .unwrap()
                .0;
        }
        if self.wanted > self.native {
            let due = state.due;
            drop(state);
            thread::sleep(due.saturating_duration_since(Instant::now()));
            state = self.state.lock().unwrap();
            // Un peu plus court que la cadence exacte : le retard se résorbe toujours de lui-même.
            let step = Duration::from_secs_f64(0.96 / self.wanted as f64);
            state.due = due.max(Instant::now() - step / 2) + step;
        }
        state.ready.pop_front()
    }
    pub fn recycle(&self, buffer: Vec<u8>) {
        let mut state = self.state.lock().unwrap();
        if state.spare.len() < 3 {
            state.spare.push(buffer);
        }
    }
    pub fn stop(&self) {
        self.state.lock().unwrap().stopped = true;
        self.wake.notify_all();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_slow_consumer_gets_the_newest_frame_and_the_loss_is_counted() {
        let frames = Latest::new(2);
        frames.read_from(&mut &[1u8, 1, 2, 2, 3, 3][..]);
        assert_eq!(frames.take().unwrap().0, [3, 3]);
        assert_eq!(frames.take_lost(), 2);
        assert!(frames.take().is_none() && frames.ended());
    }

    #[test]
    fn generated_frames_are_spread_evenly() {
        let flow = Flow::new(30, 60);
        {
            let mut state = flow.state.lock().unwrap();
            state.sent = 2;
            let now = Instant::now();
            state.ready.extend([(vec![1], now), (vec![2], now)]);
        }
        let cancel = AtomicBool::new(false);
        assert_eq!(flow.next(&cancel).unwrap().0, [1]);
        let first = Instant::now();
        assert_eq!(flow.next(&cancel).unwrap().0, [2]);
        assert!(first.elapsed() > Duration::from_millis(12));
    }
}
