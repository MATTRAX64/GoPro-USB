#![windows_subsystem = "windows"]

use eframe::egui;
mod download;
mod engine;
mod flow;
mod install;
mod modern;
mod modes;
mod updates;
mod vcam;
mod watch;
mod web;
use engine::Plan;
use std::{
    io::Read,
    net::Ipv4Addr,
    os::windows::process::CommandExt,
    process::{Child, Command, Stdio},
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, Mutex,
    },
    thread,
    time::{Duration, Instant},
};

// Taille de l’aperçu dans la fenêtre (la caméra virtuelle reçoit toujours l’image complète).
const WIDTH: usize = 1280;
const HEIGHT: usize = 720;

fn hidden(program: &str) -> Command {
    let mut command = Command::new(program);
    command.creation_flags(0x08000000);
    command
}
fn webcam_get(ip: Ipv4Addr, command: &str) -> Result<String, String> {
    let url = format!("http://{ip}:8080/gopro/webcam/{command}");
    let response = hidden("curl.exe")
        .args([
            "--noproxy",
            "*",
            "--silent",
            "--show-error",
            "--fail",
            "--max-time",
            "5",
            &url,
        ])
        .output()
        .map_err(|error| format!("Impossible de lancer curl : {error}"))?;
    if !response.status.success() {
        return Err(String::from_utf8_lossy(&response.stderr).trim().to_owned());
    }
    Ok(String::from_utf8_lossy(&response.stdout).into_owned())
}

fn camera(ip: Ipv4Addr, command: &str) -> Result<String, String> {
    let _ownership = if command.starts_with("start") || command == "stop" {
        Some(watch::lock()?)
    } else {
        None
    };
    if command.starts_with("start") {
        watch::claim(ip, command)?;
    }

    let body = webcam_get(ip, command)?;
    let error = body.split_once("\"error\"").and_then(|(_, value)| {
        let (_, value) = value.split_once(':')?;
        value
            .trim_start()
            .split(|c: char| !c.is_ascii_digit())
            .next()?
            .parse::<u32>()
            .ok()
    });
    if error == Some(0) {
        Ok(body)
    } else {
        Err(format!("Réponse de la caméra : {body}"))
    }
}

#[derive(Clone, Copy, PartialEq, serde::Serialize, serde::Deserialize)]
struct ImageSettings {
    brightness: f32,
    contrast: f32,
    saturation: f32,
    gamma: f32,
    sharpness: f32,
    zoom: f32,
    mirror: bool,
    flip: bool,
}
impl Default for ImageSettings {
    fn default() -> Self {
        Self {
            brightness: 0.0,
            contrast: 1.0,
            saturation: 1.0,
            gamma: 1.0,
            sharpness: 0.0,
            zoom: 1.0,
            mirror: false,
            flip: false,
        }
    }
}

/// Réduit l’image finale à la taille de l’aperçu, ou en montre le centre à sa vraie taille.
fn draw_preview(
    pixels: &[u8],
    (width, height): (usize, usize),
    real_size: bool,
    preview_width: usize,
    target: &mut Vec<u8>,
) {
    let (wide, high) = (preview_width, preview_width * 9 / 16);
    target.resize(wide * high * 4, 0);
    if real_size && width >= wide && height >= high {
        let (left, top) = ((width - wide) / 2, (height - high) / 2);
        for (y, row) in target.chunks_exact_mut(wide * 4).enumerate() {
            let from = ((top + y) * width + left) * 4;
            row.copy_from_slice(&pixels[from..from + wide * 4]);
        }
        return;
    }
    let columns: Vec<usize> = (0..wide).map(|x| x * width / wide * 4).collect();
    // Quatre points par pixel quand l’image est réduite : sans cela, les bords scintillent.
    let across = if width > wide { (width / wide).div_ceil(2).max(1) * 4 } else { 0 };
    let down = if height > high { (height / high).div_ceil(2).max(1) } else { 0 };
    for (y, row) in target.chunks_exact_mut(wide * 4).enumerate() {
        let line = y * height / high;
        let first = &pixels[line * width * 4..][..width * 4];
        let second = &pixels[(line + down).min(height - 1) * width * 4..][..width * 4];
        for (pixel, &from) in row.chunks_exact_mut(4).zip(&columns) {
            if across == 0 {
                pixel.copy_from_slice(&first[from..from + 4]);
                continue;
            }
            let next = (from + across).min(width * 4 - 4);
            for c in 0..3 {
                pixel[c] = ((first[from + c] as u16
                    + first[next + c] as u16
                    + second[from + c] as u16
                    + second[next + c] as u16
                    + 2)
                    >> 2) as u8;
            }
            pixel[3] = 255;
        }
    }
}

#[derive(Default)]
struct Shared {
    frame: Option<Vec<u8>>,
    status: String,
    finished: bool,
    fps: f32,
    /// Images de la caméra sautées par seconde, parce que le PC ne suit pas.
    lost: u32,
    /// Temps entre la réception d’une image et son affichage, en millisecondes.
    delay: u32,
}

#[derive(Clone)]
struct Session {
    shared: Arc<Mutex<Shared>>,
    /// Reçoit et ouvre la vidéo ; continue pendant que les réglages changent.
    decoder: Arc<Mutex<Option<Child>>>,
    /// Réglages d’image, images générées, agrandissement.
    child: Arc<Mutex<Option<Child>>>,
    processing: Arc<Mutex<Plan>>,
    image: Arc<Mutex<ImageSettings>>,
    cancel: Arc<AtomicBool>,
    /// Aperçu de la fenêtre, alimenté directement : il ne dépend plus du rafraîchissement de l’interface.
    sink: Arc<Mutex<Option<Arc<Mutex<web::Content>>>>>,
}

impl Session {
    fn update_image(&self, image: ImageSettings) {
        *self.image.lock().unwrap() = image;
    }

    fn show_in(&self, content: Option<Arc<Mutex<web::Content>>>) {
        *self.sink.lock().unwrap() = content;
    }

    fn update_processing(&self, next: Plan) {
        let mut current = self.processing.lock().unwrap();
        if *current == next {
            return;
        }
        *current = next;
        drop(current);
        {
            let mut shared = self.shared.lock().unwrap();
            shared.fps = 0.0;
            shared.lost = 0;
        }
        if let Some(child) = self.child.lock().unwrap().as_mut() {
            let _ = child.kill();
        }
    }

    fn stop(&self) {
        self.cancel.store(true, Ordering::Relaxed);
        for process in [&self.decoder, &self.child] {
            if let Some(child) = process.lock().unwrap().as_mut() {
                let _ = child.kill();
            }
        }
    }
    fn run(
        source: Option<(Ipv4Addr, u32, u32)>,
        plan: Plan,
        gpu: Option<u32>,
        target: Option<vcam::Target>,
    ) -> Self {
        let session = Self {
            shared: Arc::new(Mutex::new(Shared {
                status: "Connexion à la GoPro…".into(),
                ..Default::default()
            })),
            decoder: Arc::new(Mutex::new(None)),
            child: Arc::new(Mutex::new(None)),
            image: Arc::new(Mutex::new(ImageSettings::default())),
            processing: Arc::new(Mutex::new(plan)),
            sink: Arc::new(Mutex::new(None)),
            cancel: Arc::new(AtomicBool::new(false)),
        };
        let worker = session.clone();
        thread::spawn(move || {
            let result = worker.receive(source, gpu, target);
            let mut shared = worker.shared.lock().unwrap();
            shared.status = if worker.cancel.load(Ordering::Relaxed) {
                "Aperçu arrêté".into()
            } else {
                result.err().unwrap_or_else(|| "Flux terminé".into())
            };
            shared.finished = true;
        });
        session
    }
    fn receive(
        &self,
        source: Option<(Ipv4Addr, u32, u32)>,
        gpu: Option<u32>,
        target: Option<vcam::Target>,
    ) -> Result<(), String> {
        let delivery = target.clone().map(vcam::Delivery::start);
        let modern_delivery=target.clone().filter(|_|modern::ready()).map(vcam::Delivery::start_modern);
        let port = target.as_ref().map_or(8554, |t| 8554 + t.slot);
        let mut camera_started = false;
        let mut outcome = Ok(());
        let mut input: Option<Decoder> = None;
        while !self.cancel.load(Ordering::Relaxed) {
            let config = self.processing.lock().unwrap().clone();
            if input.as_ref().is_none_or(|input| input.size != config.source) {
                drop(input.take());
                input = Some(self.decode(source, gpu, port, config.source)?);
                if self.cancel.load(Ordering::Relaxed) {
                    break;
                }
            }
            let frames = input.as_ref().unwrap().frames.clone();
            if !camera_started {
                if let Some((ip, res, lens)) = source {
                    match camera(
                        ip,
                        &format!("start?res={res}&fov={lens}&protocol=TS&port={port}"),
                    ) {
                        Ok(_) => camera_started = true,
                        Err(error) => {
                            outcome = Err(error);
                            self.stop();
                            break;
                        }
                    }
                }
            }
            let (width, height) = config.output;
            let binding = std::net::TcpListener::bind("127.0.0.1:0").map_err(|e| e.to_string())?;
            let control_port = binding.local_addr().map_err(|e| e.to_string())?.port();
            drop(binding);
            let mut command = hidden(&engine::ffmpeg());
            command.current_dir(engine::work_folder());
            command.args(["-hide_banner", "-nostdin", "-loglevel", "error"]);
            if config.graphics() {
                command.args(engine::device_arguments(&config.device));
            }
            let (source_width, source_height) = config.source;
            command.args([
                "-probesize",
                "32",
                "-analyzeduration",
                "0",
                "-f",
                "rawvideo",
                "-pixel_format",
                "yuv420p",
                "-video_size",
                &format!("{source_width}x{source_height}"),
                "-framerate",
                &config.native_fps.to_string(),
                "-i",
                "pipe:0",
                "-an",
                "-filter_threads",
                "4",
                "-vf",
                &format!(
                    r"zmq=b='tcp\://127.0.0.1\:{control_port}',{}",
                    config.filters()
                ),
                "-pix_fmt",
                "rgba",
                "-threads",
                "1",
                "-fps_mode",
                "passthrough",
                "-flush_packets",
                "1",
                "-f",
                "rawvideo",
                "pipe:1",
            ]);
            let (pixels_in, mut camera_side) = large_pipe(frames.bytes)?;
            let (mut pixels_out, pixels_written) = large_pipe(width * height * 4)?;
            let mut child = command
                .stdin(pixels_in)
                .stdout(pixels_written)
                .stderr(Stdio::piped())
                .spawn()
                .map_err(|e| format!("FFmpeg introuvable : {e}"))?;
            // « command » garde une copie des tuyaux : la fermer, sinon leur fin ne serait jamais vue.
            drop(command);
            let logs = read_log(&mut child);
            {
                let mut current = self.child.lock().unwrap();
                *current = Some(child);
                if *self.processing.lock().unwrap() != config || self.cancel.load(Ordering::Relaxed) {
                    if let Some(child) = current.as_mut() {
                        let _ = child.kill();
                    }
                }
            }
            let control_done = Arc::new(AtomicBool::new(false));
            let control_stop = control_done.clone();
            let image = self.image.clone();
            let control = thread::spawn(move || live_controls(control_port, image, control_stop));

            let flow = Arc::new(flow::Flow::new(config.native_fps, config.fps));
            let feeder = {
                let (flow, frames) = (flow.clone(), frames.clone());
                thread::spawn(move || flow.feed(&frames, &mut camera_side))
            };
            let collector = {
                let flow = flow.clone();
                thread::spawn(move || flow.collect(&mut pixels_out, width * height * 4))
            };
            let started = Instant::now();
            let mut clock = Instant::now();
            let mut count = 0;
            let mut received = false;
            let mut late = 0;
            let mut delays = Duration::ZERO;
            // L’aperçu ne doit jamais ralentir la vidéo elle-même.
            let preview_interval = Duration::from_millis(if width > 1920 { 30 } else { 15 });
            let mut preview_clock = Instant::now() - Duration::from_secs(1);
            let mut preview = Vec::new();
            while let Some((pixels, captured)) = flow.next(&self.cancel) {
                let first = !received;
                received = true;
                thread::scope(|scope| {
                    // Les deux caméras virtuelles en même temps : une image 4K pèse 33 Mo.
                    if let Some(delivery) = &delivery {
                        scope.spawn(|| delivery.frame(&pixels, width, height));
                    }
                    if let Some(delivery) = &modern_delivery {
                        scope.spawn(|| delivery.frame(&pixels, width, height));
                    }
                    if preview_clock.elapsed() >= preview_interval {
                        preview_clock = Instant::now();
                        let sink = self.sink.lock().unwrap();
                        let real_size = web::real_size();
                        let preview_width = if sink.is_some() && !real_size { web::preview_width() } else { WIDTH };
                        draw_preview(&pixels, (width, height), real_size, preview_width, &mut preview);
                        if let Some(content) = &*sink {
                            content.lock().unwrap().show(&mut preview);
                        } else {
                            // La fenêtre ne prend que la dernière image, jamais une file d’anciennes.
                            self.shared.lock().unwrap().frame = Some(std::mem::take(&mut preview));
                        }
                    }
                });
                count += 1;
                delays += captured.elapsed();
                flow.recycle(pixels);
                if first {
                    frames.take_lost();
                }
                if first || clock.elapsed().as_secs_f32() >= 1.0 {
                    let mut shared = self.shared.lock().unwrap();
                    shared.status = if source.is_some() {
                        "En direct"
                    } else {
                        "Signal de test"
                    }
                    .into();
                    if clock.elapsed().as_secs_f32() >= 1.0 {
                        let seconds = clock.elapsed().as_secs_f32();
                        shared.fps = count as f32 / seconds;
                        shared.delay = (delays.as_millis() / count.max(1) as u128) as u32;
                        let lost = (frames.take_lost() as f32 / seconds).round() as u32;
                        // Une image sautée de temps en temps ne mérite pas d’alerte, ni le démarrage.
                        let slow = lost >= 2 && started.elapsed() > Duration::from_secs(4);
                        late = if slow { late + 1 } else { 0 };
                        shared.lost = if late >= 3 { lost } else { 0 };
                        count = 0;
                        delays = Duration::ZERO;
                        clock = Instant::now();
                    }
                }
            }
            flow.stop();
            control_done.store(true, Ordering::Relaxed);
            if let Some(mut child) = self.child.lock().unwrap().take() {
                let _ = child.kill();
                let _ = child.wait();
            }
            let _ = (control.join(), feeder.join(), collector.join());
            let mut error = logs.join().unwrap_or_default();
            // La carte graphique a refusé ce travail : on continue avec le processeur au lieu de s’arrêter.
            if !received
                && !frames.ended()
                && config.graphics()
                && !self.cancel.load(Ordering::Relaxed)
                && graphics_error(&error)
            {
                engine::graphics_failed();
                let mut processing = self.processing.lock().unwrap();
                if *processing == config {
                    *processing = config.without_graphics();
                }
                continue;
            }
            if frames.ended() || *self.processing.lock().unwrap() == config {
                if !self.cancel.load(Ordering::Relaxed) && outcome.is_ok() {
                    if frames.ended() {
                        error = input.take().map(Decoder::finish).unwrap_or_default();
                    }
                    outcome = Err(if error.is_empty() {
                        "Le flux vidéo s’est interrompu".into()
                    } else {
                        error
                    });
                }
                break;
            }
        }
        drop(input);
        if camera_started {
            if let Some((ip, _, _)) = source {
                let _ = camera(ip, "stop");
            }
        }
        outcome
    }

    /// Lance la réception. Elle garde toujours l’image la plus récente, et jette les autres.
    fn decode(
        &self,
        source: Option<(Ipv4Addr, u32, u32)>,
        gpu: Option<u32>,
        port: u32,
        size: (usize, usize),
    ) -> Result<Decoder, String> {
        let mut command = hidden(&engine::ffmpeg());
        command.args([
            "-hide_banner",
            "-nostdin",
            "-loglevel",
            "error",
            "-probesize",
            "262144",
            "-analyzeduration",
            "500000",
            "-flags",
            "low_delay",
        ]);
        if gpu.is_none() && source.is_some() {
            command.args(["-hwaccel", "auto"]);
        }
        if let Some(adapter) = gpu.filter(|id| *id != u32::MAX && source.is_some()) {
            command.args(["-hwaccel", "d3d11va", "-hwaccel_device", &adapter.to_string()]);
        }
        if let Some((ip, _, _)) = source {
            // Une réserve de quelques secondes, vide en temps normal. Trop petite, des morceaux de vidéo
            // se perdent dès que le PC est occupé, et l’image sort cassée (blocs, traînées).
            command.args([
                "-i",
                &format!("udp://0.0.0.0:{port}?timeout=7000000&{RECEIVE_BUFFER}&sources={ip}"),
            ]);
        } else {
            command.args([
                "-re",
                "-f",
                "lavfi",
                "-i",
                "testsrc2=size=1920x1080:rate=30000/1001,format=yuv420p",
            ]);
        }
        let (width, height) = size;
        command.args([
            "-an",
            "-vf",
            &format!("scale={width}:{height}:out_range=limited:out_color_matrix=bt709,format=yuv420p"),
            "-fps_mode",
            "passthrough",
            "-threads",
            "1",
            "-flush_packets",
            "1",
            "-f",
            "rawvideo",
            "pipe:1",
        ]);
        let bytes = width * height + width.div_ceil(2) * height.div_ceil(2) * 2;
        let (mut output, written) = large_pipe(bytes)?;
        let mut child = command
            .stdout(written)
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|e| format!("FFmpeg introuvable : {e}"))?;
        drop(command);
        let logs = read_log(&mut child);
        *self.decoder.lock().unwrap() = Some(child);
        if self.cancel.load(Ordering::Relaxed) {
            self.stop();
        }
        let frames = Arc::new(flow::Latest::new(bytes));
        let reader = frames.clone();
        Ok(Decoder {
            size,
            frames,
            process: self.decoder.clone(),
            reader: Some(thread::spawn(move || reader.read_from(&mut output))),
            logs: Some(logs),
        })
    }
}

struct Decoder {
    size: (usize, usize),
    frames: Arc<flow::Latest>,
    process: Arc<Mutex<Option<Child>>>,
    reader: Option<thread::JoinHandle<()>>,
    logs: Option<thread::JoinHandle<String>>,
}
impl Decoder {
    fn finish(mut self) -> String {
        self.close()
    }
    fn close(&mut self) -> String {
        if let Some(mut child) = self.process.lock().unwrap().take() {
            let _ = child.kill();
            let _ = child.wait();
        }
        if let Some(reader) = self.reader.take() {
            let _ = reader.join();
        }
        self.logs
            .take()
            .and_then(|logs| logs.join().ok())
            .unwrap_or_default()
    }
}
impl Drop for Decoder {
    fn drop(&mut self) {
        self.close();
    }
}

fn read_log(child: &mut Child) -> thread::JoinHandle<String> {
    let mut stderr = child.stderr.take().unwrap();
    thread::spawn(move || {
        let mut log = String::new();
        let _ = stderr.read_to_string(&mut log);
        log
    })
}

const RECEIVE_BUFFER: &str = "fifo_size=100000&buffer_size=8388608&overrun_nonfatal=1";

/// Un tuyau assez grand pour des images entières. Celui de base ne prend que quelques kilo-octets à la fois,
/// ce qui bloquait la 4K autour de 30 images par seconde.
fn large_pipe(size: usize) -> Result<(std::fs::File, std::fs::File), String> {
    use std::os::windows::io::FromRawHandle;
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn CreatePipe(
            read: *mut isize,
            write: *mut isize,
            attributes: *const std::ffi::c_void,
            size: u32,
        ) -> i32;
    }
    let (mut read, mut write) = (0, 0);
    if unsafe { CreatePipe(&mut read, &mut write, std::ptr::null(), size as u32) } == 0 {
        return Err(std::io::Error::last_os_error().to_string());
    }
    unsafe {
        Ok((
            std::fs::File::from_raw_handle(read as _),
            std::fs::File::from_raw_handle(write as _),
        ))
    }
}

fn graphics_error(log: &str) -> bool {
    let log = log.to_ascii_lowercase();
    ["vulkan", "libplacebo", "fruc", "hwupload", "hwdownload", "filter"]
        .iter()
        .any(|word| log.contains(word))
}

fn live_controls(port: u16, image: Arc<Mutex<ImageSettings>>, stop: Arc<AtomicBool>) {
    use zeromq::{Socket, SocketRecv, SocketSend};
    let Ok(runtime) = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
    else {
        return;
    };
    runtime.block_on(async move {
        let mut previous = None::<ImageSettings>;
        let mut socket = zeromq::ReqSocket::new();
        loop {
            if stop.load(Ordering::Relaxed) {
                return;
            }
            if matches!(
                tokio::time::timeout(
                    Duration::from_millis(500),
                    socket.connect(&format!("tcp://127.0.0.1:{port}"))
                )
                .await,
                Ok(Ok(_))
            ) {
                break;
            }
            socket = zeromq::ReqSocket::new();
            tokio::time::sleep(Duration::from_millis(30)).await;
        }
        while !stop.load(Ordering::Relaxed) {
            let next = *image.lock().unwrap();
            if previous != Some(next) {
                let mut commands = Vec::<(&str, &str, String)>::new();
                let changes = [
                    (
                        "brightness",
                        next.brightness,
                        previous.map(|p| p.brightness),
                    ),
                    ("contrast", next.contrast, previous.map(|p| p.contrast)),
                    (
                        "saturation",
                        next.saturation,
                        previous.map(|p| p.saturation),
                    ),
                    ("gamma", next.gamma, previous.map(|p| p.gamma)),
                ];
                for (name, value, old) in changes {
                    if old != Some(value) {
                        commands.push(("eq@image", name, format!("{value:.3}")));
                    }
                }
                if previous.is_none_or(|p| p.zoom != next.zoom) {
                    commands.push(("crop@zoom", "w", format!("trunc(iw/{:.3}/2)*2", next.zoom)));
                    commands.push(("crop@zoom", "h", format!("trunc(ih/{:.3}/2)*2", next.zoom)));
                }
                if previous.is_none_or(|p| p.sharpness != next.sharpness) {
                    commands.push(("cas@sharp", "strength", format!("{:.3}", next.sharpness)));
                    commands.push((
                        "cas@sharp",
                        "enable",
                        u8::from(next.sharpness > 0.0).to_string(),
                    ));
                }
                if previous.is_none_or(|p| p.mirror != next.mirror) {
                    commands.push(("hflip@mirror", "enable", u8::from(next.mirror).to_string()));
                }
                if previous.is_none_or(|p| p.flip != next.flip) {
                    commands.push(("vflip@flip", "enable", u8::from(next.flip).to_string()));
                }
                let mut succeeded = true;
                for (target, option, value) in commands {
                    if stop.load(Ordering::Relaxed) {
                        return;
                    }
                    let request = format!("{target} {option} {value}");
                    let result = tokio::time::timeout(Duration::from_millis(300), async {
                        socket.send(request.into()).await?;
                        socket.recv().await
                    })
                    .await;
                    match result {
                        Ok(Ok(response)) => {
                            let text = String::try_from(response).unwrap_or_default();
                            if !text.starts_with("0 ") {
                                #[cfg(test)]
                                eprintln!("FFmpeg control reply: {text}");
                                succeeded = false;
                            }
                        }
                        _ => {
                            socket = zeromq::ReqSocket::new();
                            if !matches!(
                                tokio::time::timeout(
                                    Duration::from_millis(300),
                                    socket.connect(&format!("tcp://127.0.0.1:{port}"))
                                )
                                .await,
                                Ok(Ok(_))
                            ) {
                                return;
                            }
                            succeeded = false;
                            break;
                        }
                    }
                }
                if succeeded {
                    previous = Some(next);
                }
            }
            tokio::time::sleep(Duration::from_millis(15)).await;
        }
    });
}

const LANGUAGES: [&str; 6] = [
    "Français",
    "English",
    "Español",
    "日本語",
    "Русский",
    "Deutsch",
];

fn height(res: u32) -> u32 {
    match res {
        7 => 720,
        12 => 1080,
        _ => res,
    }
}
fn tr(lang: usize, labels: [&'static str; 6]) -> &'static str {
    labels[lang]
}

fn discover() -> Vec<Ipv4Addr> {
    let script = r#"Get-CimInstance Win32_NetworkAdapter | Where-Object {
        $_.PNPDeviceID -like 'USB\VID_2672*' -and $_.InterfaceIndex
    } | ForEach-Object {
        Get-NetIPAddress -InterfaceIndex $_.InterfaceIndex -AddressFamily IPv4 -ErrorAction SilentlyContinue
    } | Select-Object -ExpandProperty IPAddress"#;
    let Ok(output) = hidden("powershell.exe")
        .args(["-NoProfile", "-NonInteractive", "-Command", script])
        .output()
    else {
        return Vec::new();
    };
    let mut cameras = Vec::new();
    for address in String::from_utf8_lossy(&output.stdout).lines() {
        let Ok(ip) = address.trim().parse::<Ipv4Addr>() else {
            continue;
        };
        let [a, b, c, _] = ip.octets();
        if a != 172 || !(16..=31).contains(&b) {
            continue;
        }
        let candidate = Ipv4Addr::new(a, b, c, 51);
        if !cameras.contains(&candidate) && camera(candidate, "status").is_ok() {
            cameras.push(candidate);
        }
    }
    cameras
}

type Mode = (u32, u32, u32, u32, String);

fn preferred_mode(modes: &[Mode], output: u32, lens: u32) -> Option<&Mode> {
    let target = height(output);
    let wanted = if modes.iter().any(|m| m.3 == target) {
        target
    } else {
        modes.iter().map(|m| m.3).max()?
    };
    modes
        .iter()
        .find(|m| m.3 == wanted && m.1 == lens)
        .or_else(|| modes.iter().find(|m| m.3 == wanted))
}
fn gpu_adapters() -> Vec<String> {
    (0..8)
        .map_while(|id| {
            let out = hidden(&engine::ffmpeg())
                .args([
                    "-hide_banner",
                    "-loglevel",
                    "verbose",
                    "-init_hw_device",
                    &format!("d3d11va=probe:{id}"),
                    "-f",
                    "lavfi",
                    "-i",
                    "color=s=32x32",
                    "-frames:v",
                    "1",
                    "-f",
                    "null",
                    "NUL",
                ])
                .output()
                .ok()?;
            if !out.status.success() {
                return None;
            }
            let log = String::from_utf8_lossy(&out.stderr);
            let entry = log.lines().find(|line| line.contains("Using device"))?;
            Some(entry.split_once(" (")?.1.trim_end_matches(").").to_owned())
        })
        .collect()
}

fn probe_modes(ip: Ipv4Addr, cancel: &AtomicBool) -> Vec<Mode> {
    let mut modes = Vec::new();
    let Ok(status) = camera(ip, "status") else {
        return modes;
    };
    let status: String = status.chars().filter(|c| !c.is_whitespace()).collect();
    if !status.contains("\"status\":0") && !status.contains("\"status\":1") {
        return modes;
    }
    const ENDPOINT: &str = "udp://0.0.0.0:8554?timeout=2500000&fifo_size=100000&buffer_size=8388608&overrun_nonfatal=1";
    for res in [12, 7, 4] {
        for lens in [0, 4, 2, 3] {
            if cancel.load(Ordering::Relaxed) {
                return modes;
            }
            let Ok(mut probe) = hidden(&engine::ffmpeg())
                .args([
                    "-hide_banner",
                    "-nostdin",
                    "-loglevel",
                    "info",
                    "-probesize",
                    "128k",
                    "-analyzeduration",
                    "250000",
                    "-i",
                    &format!("{ENDPOINT}&sources={ip}"),
                    "-map",
                    "0:v:0",
                    "-frames:v",
                    "1",
                    "-vf",
                    "scale=16:16,format=gray",
                    "-f",
                    "rawvideo",
                    "pipe:1",
                ])
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .spawn()
            else {
                return modes;
            };
            let result = if camera(ip, &format!("start?res={res}&fov={lens}&protocol=TS")).is_ok() {
                let deadline = Instant::now() + Duration::from_secs(4);
                while matches!(probe.try_wait(), Ok(None))
                    && Instant::now() < deadline
                    && !cancel.load(Ordering::Relaxed)
                {
                    thread::sleep(Duration::from_millis(20));
                }
                if matches!(probe.try_wait(), Ok(None)) {
                    let _ = probe.kill();
                }
                let out = probe.wait_with_output().ok();
                let _ = camera(ip, "stop");
                out
            } else {
                let _ = probe.kill();
                let _ = probe.wait();
                None
            };
            let Some(output) = result else { continue };
            if !output.status.success() || output.stdout.len() != 256 {
                continue;
            }
            let log = String::from_utf8_lossy(&output.stderr);
            let metadata = log
                .lines()
                .find(|line| line.contains("Video:") && line.contains(" fps"));
            if let Some(metadata) = metadata {
                let dimensions = metadata
                    .split(|c: char| !(c.is_ascii_digit() || c == 'x'))
                    .find_map(|item| {
                        let (w, h) = item.split_once('x')?;
                        let (w, h): (u32, u32) = (w.parse().ok()?, h.parse().ok()?);
                        (w >= 320 && h >= 240).then_some((w, h))
                    });
                let rate = metadata
                    .split(" fps")
                    .next()
                    .and_then(|prefix| prefix.split_whitespace().last());
                if let (Some((w, h)), Some(rate)) = (dimensions, rate) {
                    modes.push((res, lens, w, h, rate.to_owned()));
                }
            }
        }
    }
    modes
}

fn usage() -> String {
    let script = r#"$cpu=(Get-CimInstance Win32_PerfFormattedData_PerfOS_Processor -Filter "Name='_Total'").PercentProcessorTime
    "CPU $cpu %"
    Get-CimInstance Win32_PerfFormattedData_GPUPerformanceCounters_GPUEngine -ErrorAction SilentlyContinue |
      Where-Object Name -match 'phys_\d+' | Group-Object { [regex]::Match($_.Name,'luid_0x[0-9a-f]+_0x[0-9a-f]+_phys_\d+').Value } |
      Sort-Object Name | ForEach-Object -Begin { $index=0 } -Process { $gpu=($_.Group | Group-Object { $_.Name -replace '^pid_\d+_', '' } | ForEach-Object { ($_.Group | Measure-Object UtilizationPercentage -Sum).Sum } | Measure-Object -Maximum).Maximum
      "GPU $index $([Math]::Min(100,$gpu)) %"; $index++ }"#;
    hidden("powershell.exe")
        .args(["-NoProfile", "-NonInteractive", "-Command", script])
        .output()
        .ok()
        .map(|o| {
            String::from_utf8_lossy(&o.stdout)
                .lines()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .collect::<Vec<_>>()
                .join("   ·   ")
        })
        .unwrap_or_default()
}

struct Studio {
    saved: String,
    web: Option<web::Interface>,
    virtual_cameras: Option<vcam::Cameras>,
    virtual_error: String,
    session_ip: Option<Ipv4Addr>,
    lang: usize,
    confirmed: std::collections::HashMap<Ipv4Addr, Vec<Mode>>,
    probing: Option<std::sync::mpsc::Receiver<(Ipv4Addr, Vec<Mode>)>>,
    rescan_modes: bool,
    mode_retries: std::collections::BTreeSet<Ipv4Addr>,
    attempted: Option<String>,
    cancel_probe: Arc<AtomicBool>,
    next_search: Instant,
    refresh: bool,
    closing: bool,
    tray: Option<Tray>,
    /// Premier lancement : la langue est demandée une fois.
    ask_language: bool,
    quit_requested: Arc<AtomicBool>,
    background_on_launch: bool,
    demo: bool,
    actual_fps: f32,
    adapters: Vec<String>,
    adapter_scan: std::sync::mpsc::Receiver<Vec<String>>,
    gpu: Option<u32>,
    metrics: std::sync::mpsc::Receiver<String>,
    usage: String,
    cameras: Vec<Ipv4Addr>,
    discovery: Option<std::sync::mpsc::Receiver<Vec<Ipv4Addr>>>,
    ip: String,
    resolution: u32,
    lens: u32,
    fps: u32,
    image: ImageSettings,
    session: Option<Session>,
    texture: Option<egui::TextureHandle>,
    status: String,
    camera_info: Option<std::sync::mpsc::Receiver<Result<String, String>>>,
    capabilities: String,
    /// Amélioration par la carte graphique (sinon : processeur).
    graphics: bool,
    /// Ce qui est réellement en cours, pour l’afficher.
    plan: Option<Plan>,
    lost: u32,
    delay: u32,
    app_error: String,
    busy: Arc<AtomicBool>,
}

impl Default for Studio {
    fn default() -> Self {
        Self {
            lang: 0,
            saved: String::new(),
            web: None,
            virtual_cameras: None,
            virtual_error: String::new(),
            session_ip: None,
            confirmed: Default::default(),
            probing: None,
            rescan_modes: false,
            mode_retries: Default::default(),
            attempted: None,
            cancel_probe: Arc::new(AtomicBool::new(false)),
            next_search: Instant::now() + Duration::from_secs(15),
            refresh: false,
            closing: false,
            tray: None,
            ask_language: false,
            quit_requested: Arc::new(AtomicBool::new(false)),
            background_on_launch: false,
            demo: std::env::args().any(|arg| arg == "--demo"),
            actual_fps: 0.0,
            adapters: Vec::new(),
            adapter_scan: {
                let (send, receive) = std::sync::mpsc::channel();
                thread::spawn(move || {
                    let _ = send.send(gpu_adapters());
                });
                receive
            },
            gpu: None,
            metrics: {
                let (sender, receiver) = std::sync::mpsc::channel();
                thread::spawn(move || loop {
                    if sender.send(usage()).is_err() {
                        break;
                    }
                    thread::sleep(Duration::from_secs(3));
                });
                receiver
            },
            usage: String::new(),
            cameras: Vec::new(),
            discovery: {
                let (sender, receiver) = std::sync::mpsc::channel();
                thread::spawn(move || {
                    let _ = sender.send(discover());
                });
                Some(receiver)
            },
            ip: String::new(),
            resolution: 12,
            lens: 0,
            fps: 30,
            image: ImageSettings::default(),
            session: None,
            texture: None,
            status: "Branche et allume ta GoPro.".into(),
            camera_info: None,
            capabilities: String::new(),
            graphics: true,
            plan: None,
            lost: 0,
            delay: 0,
            app_error: String::new(),
            busy: Arc::new(AtomicBool::new(false)),
        }
    }
}
impl Drop for Studio {
    fn drop(&mut self) {
        self.cancel_probe.store(true, Ordering::Relaxed);
        if let Some(session) = &self.session {
            session.stop();
        }
    }
}

fn translate<'a>(lang: usize, text: &'a str) -> &'a str {
    match text {
        "Caméra" => tr(
            lang,
            ["Caméra", "Camera", "Cámara", "カメラ", "Камера", "Kamera"],
        ),
        "Connexion USB" => tr(
            lang,
            [
                "Connexion USB",
                "USB connection",
                "Conexión USB",
                "USB 接続",
                "Подключение USB",
                "USB-Verbindung",
            ],
        ),
        "Adresse de la caméra" => tr(
            lang,
            [
                "Adresse de la caméra",
                "Camera address",
                "Dirección de la cámara",
                "カメラのアドレス",
                "Адрес камеры",
                "Kameraadresse",
            ],
        ),
        "Lire les capacités caméra" => tr(
            lang,
            [
                "Lire les capacités caméra",
                "Read camera capabilities",
                "Consultar capacidades",
                "カメラ機能を取得",
                "Проверить возможности",
                "Kamerafunktionen abfragen",
            ],
        ),
        "Réponse de la caméra" => tr(
            lang,
            [
                "Réponse de la caméra",
                "Camera response",
                "Respuesta de la cámara",
                "カメラの応答",
                "Ответ камеры",
                "Kameraantwort",
            ],
        ),
        "Champ de vision" => tr(
            lang,
            [
                "Champ de vision",
                "Field of view",
                "Campo de visión",
                "画角",
                "Угол обзора",
                "Sichtfeld",
            ],
        ),
        "Large" => tr(lang, ["Large", "Wide", "Amplio", "広角", "Широкий", "Weit"]),
        "Linéaire" => tr(
            lang,
            [
                "Linéaire",
                "Linear",
                "Lineal",
                "リニア",
                "Линейный",
                "Linear",
            ],
        ),
        "Étroit" => tr(
            lang,
            ["Étroit", "Narrow", "Estrecho", "狭角", "Узкий", "Schmal"],
        ),
        "Vidéo" => tr(lang, ["Vidéo", "Video", "Vídeo", "映像", "Видео", "Video"]),
        "Réglages de l’image" => tr(
            lang,
            [
                "Réglages de l’image",
                "Image filters",
                "Filtros de imagen",
                "映像フィルター",
                "Фильтры изображения",
                "Bildfilter",
            ],
        ),
        "Luminosité" => tr(
            lang,
            [
                "Luminosité",
                "Brightness",
                "Brillo",
                "明るさ",
                "Яркость",
                "Helligkeit",
            ],
        ),
        "Contraste" => tr(
            lang,
            [
                "Contraste",
                "Contrast",
                "Contraste",
                "コントラスト",
                "Контраст",
                "Kontrast",
            ],
        ),
        "Saturation" => tr(
            lang,
            [
                "Saturation",
                "Saturation",
                "Saturación",
                "彩度",
                "Насыщенность",
                "Sättigung",
            ],
        ),
        "Zoom numérique" => tr(
            lang,
            [
                "Zoom numérique",
                "Digital zoom",
                "Zoom digital",
                "デジタルズーム",
                "Цифровой зум",
                "Digitalzoom",
            ],
        ),
        "Miroir" => tr(
            lang,
            [
                "Miroir",
                "Mirror",
                "Espejo",
                "左右反転",
                "Отражение",
                "Spiegeln",
            ],
        ),
        "Réinitialiser l’image" => tr(
            lang,
            [
                "Réinitialiser l’image",
                "Reset image",
                "Restablecer imagen",
                "映像をリセット",
                "Сбросить фильтры",
                "Bild zurücksetzen",
            ],
        ),
        "Arrêter" => tr(
            lang,
            [
                "Arrêter",
                "Stop",
                "Detener",
                "停止",
                "Остановить",
                "Stoppen",
            ],
        ),
        "Démarrer" => tr(
            lang,
            [
                "Démarrer",
                "Start",
                "Iniciar",
                "開始",
                "Запустить",
                "Starten",
            ],
        ),
        "Aperçu" => tr(
            lang,
            [
                "Aperçu",
                "Preview",
                "Vista previa",
                "プレビュー",
                "Предпросмотр",
                "Vorschau",
            ],
        ),
        "Aucun flux vidéo" => tr(
            lang,
            [
                "Aucun flux vidéo",
                "No video feed",
                "Sin señal de vídeo",
                "映像信号なし",
                "Нет видеосигнала",
                "Kein Videosignal",
            ],
        ),
        "Branche et allume ta GoPro." => tr(
            lang,
            [
                "Branche et allume ta GoPro.",
                "Connect and turn on your GoPro.",
                "Conecta y enciende tu GoPro.",
                "GoPro を接続して電源を入れてください。",
                "Подключите и включите GoPro.",
                "GoPro verbinden und einschalten.",
            ],
        ),
        "Connexion à la GoPro…" => tr(
            lang,
            [
                "Connexion à la GoPro…",
                "Connecting to GoPro…",
                "Conectando con la GoPro…",
                "GoPro に接続中…",
                "Подключение к GoPro…",
                "Verbindung zur GoPro…",
            ],
        ),
        "En direct" => tr(
            lang,
            [
                "En direct",
                "Live",
                "En directo",
                "ライブ",
                "В эфире",
                "Live",
            ],
        ),
        "Aperçu arrêté" => tr(
            lang,
            [
                "Aperçu arrêté",
                "Preview stopped",
                "Vista previa detenida",
                "プレビュー停止",
                "Предпросмотр остановлен",
                "Vorschau gestoppt",
            ],
        ),
        "Flux terminé" => tr(
            lang,
            [
                "Flux terminé",
                "Stream ended",
                "Transmisión finalizada",
                "配信終了",
                "Поток завершён",
                "Stream beendet",
            ],
        ),
        "Adresse IPv4 invalide." => tr(
            lang,
            [
                "Adresse IPv4 invalide.",
                "Invalid IPv4 address.",
                "Dirección IPv4 no válida.",
                "IPv4 アドレスが無効です。",
                "Неверный адрес IPv4.",
                "Ungültige IPv4-Adresse.",
            ],
        ),
        "Lecture en cours…" => tr(
            lang,
            [
                "Lecture en cours…",
                "Reading…",
                "Consultando…",
                "読み込み中…",
                "Чтение…",
                "Wird abgefragt…",
            ],
        ),
        _ => text,
    }
}

fn status_color(status: &str) -> egui::Color32 {
    let (red, green, blue) = match status {
        "En direct" | "Signal de test" => (28, 238, 31),
        "Connexion à la GoPro…" | "Vérification des images caméra…" => (245, 199, 0),
        "Branche et allume ta GoPro." | "Aperçu arrêté" | "Flux terminé" => (183, 231, 252),
        _ => (239, 62, 46),
    };
    egui::Color32::from_rgb(red, green, blue)
}

type Preferences = (
    usize,
    String,
    u32,
    u32,
    u32,
    Option<u32>,
    ImageSettings,
    bool,
);
/// Format des versions 1.0 et 1.1, sans le dernier réglage.
type OldPreferences = (usize, String, u32, u32, u32, Option<u32>, ImageSettings);
fn read_preferences(text: &str) -> Option<Preferences> {
    serde_json::from_str::<Preferences>(text).ok().or_else(|| {
        let (lang, ip, res, lens, fps, gpu, image) =
            serde_json::from_str::<OldPreferences>(text).ok()?;
        Some((lang, ip, res, lens, fps, gpu, image, true))
    })
}

fn config_path() -> Option<std::path::PathBuf> {
    Some(
        std::path::PathBuf::from(std::env::var_os("LOCALAPPDATA")?)
            .join("GoPro USB")
            .join("settings.json"),
    )
}

fn language_marker() -> Option<std::path::PathBuf> {
    Some(config_path()?.with_file_name("langue-choisie"))
}

/// La langue de Windows, proposée en premier (anglais si l’application ne la connaît pas).
fn system_language() -> usize {
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetUserDefaultUILanguage() -> u16;
    }
    match unsafe { GetUserDefaultUILanguage() } & 0x3ff {
        0x0c => 0,
        0x0a => 2,
        0x11 => 3,
        0x19 => 4,
        0x07 => 5,
        _ => 1,
    }
}

impl Studio {
    fn load() -> Self {
        let mut app = Self::default();
        if let Some(text) = config_path().and_then(|p| std::fs::read_to_string(p).ok()) {
            if let Some((lang, ip, res, lens, fps, gpu, image, graphics)) = read_preferences(&text) {
                app.graphics = graphics;
                app.lang = lang.min(LANGUAGES.len() - 1);
                app.ip = ip;
                if [360, 480, 7, 12, 1440, 2160].contains(&res) {
                    app.resolution = res;
                }
                if [0, 2, 3, 4].contains(&lens) {
                    app.lens = lens;
                }
                if [15, 24, 30, 50, 60, 75, 100, 120].contains(&fps) {
                    app.fps = fps;
                }
                app.gpu = gpu;
                app.image = image;
                if let Some(marker) = config_path().map(|p| p.with_file_name("orientation-v2")) {
                    if !marker.exists() {
                        app.image.flip = false;
                        let _ =
                            std::fs::write(marker, "DirectShow top-down RGBA conversion corrected");
                    }
                }
                app.saved = text;
            }
        } else {
            app.lang = system_language();
        }
        app.ask_language = language_marker().is_some_and(|marker| !marker.exists());
        app
    }

    fn choose_language(&mut self, lang: usize) {
        self.lang = lang;
        if std::mem::take(&mut self.ask_language) {
            if let Some(marker) = language_marker() {
                let _ = std::fs::create_dir_all(marker.parent().unwrap());
                let _ = std::fs::write(marker, LANGUAGES[lang]);
            }
        }
    }

    fn save(&mut self) {
        let Ok(text) = serde_json::to_string(&(
            self.lang,
            &self.ip,
            self.resolution,
            self.lens,
            self.fps,
            self.gpu,
            self.image,
            self.graphics,
        )) else {
            return;
        };
        if text == self.saved {
            return;
        }
        if let Some(path) = config_path() {
            let temp = path.with_extension("tmp");
            if std::fs::create_dir_all(path.parent().unwrap())
                .and_then(|_| std::fs::write(&temp, &text))
                .and_then(|_| std::fs::rename(temp, path))
                .is_ok()
            {
                self.saved = text;
            }
        }
    }
}

const RATES: [u32; 8] = [15, 24, 30, 50, 60, 75, 100, 120];

fn output_size(resolution: u32) -> (usize, usize) {
    match height(resolution) {
        360 => (640, 360),
        480 => (854, 480),
        720 => (1280, 720),
        1440 => (2560, 1440),
        2160 => (3840, 2160),
        _ => (1920, 1080),
    }
}

impl eframe::App for Studio {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        if let Some(session) = &self.session {
            let mut state = session.shared.lock().unwrap();
            self.status.clone_from(&state.status);
            self.actual_fps = state.fps;
            if let Some(pixels) = state.frame.take() {
                if self.web.is_none() {
                    let image = egui::ColorImage::from_rgba_unmultiplied([WIDTH, HEIGHT], &pixels);
                    if let Some(texture) = &mut self.texture {
                        texture.set(image, egui::TextureOptions::LINEAR);
                    } else {
                        self.texture =
                            Some(ctx.load_texture("GoPro", image, egui::TextureOptions::LINEAR));
                    }
                }
            }
            let finished = state.finished;
            (self.lost, self.delay) = (state.lost, state.delay);
            if finished&&state.fps==0.0&&!self.closing&&!session.cancel.load(Ordering::Relaxed){
                if let Some(ip)=self.session_ip {
                    if self.mode_retries.insert(ip){
                        self.confirmed.remove(&ip);
                        self.rescan_modes=true;
                        self.refresh=true;
                    }
                }
            }
            let reconnect = finished
                && state.fps > 0.0
                && !self.demo
                && !self.closing
                && !session.cancel.load(Ordering::Relaxed);
            drop(state);
            if finished {
                self.session = None;
                self.session_ip = None;
                self.texture = None;
                self.actual_fps = 0.0;
                if let Some(web) = &self.web {
                    web.clear();
                }
                if reconnect {
                    self.refresh = true;
                }
            } else {
                ctx.request_repaint_after(Duration::from_millis(if self.web.is_some() { 60 } else { 7 }));
            }
        }
        if let Some(receiver) = &self.camera_info {
            match receiver.try_recv() {
                Ok(result) => {
                    self.capabilities =
                        result.unwrap_or_else(|e| format!("Caméra injoignable : {e}"));
                    self.camera_info = None;
                }
                Err(std::sync::mpsc::TryRecvError::Empty) => {
                    ctx.request_repaint_after(Duration::from_millis(100))
                }
                Err(std::sync::mpsc::TryRecvError::Disconnected) => self.camera_info = None,
            }
        }
        if let Some(receiver) = &self.discovery {
            match receiver.try_recv() {
                Ok(cameras) => {
                    if cameras.is_empty() && self.session.is_none() && !self.demo {
                        self.status = "Branche et allume ta GoPro.".into();
                    }
                    self.confirmed.retain(|ip, _| cameras.contains(ip));
                    if let Some(manager) = &mut self.virtual_cameras {
                        manager.sync(&cameras);
                    }
                    if self.session_ip.is_some_and(|ip| !cameras.contains(&ip)) {
                        if let Some(session) = &self.session {
                            session.stop();
                        }
                    }
                    self.cameras = cameras;
                    if let Some(first) = self.cameras.first() {
                        if !self.cameras.iter().any(|ip| ip.to_string() == self.ip) {
                            self.ip = first.to_string();
                        }
                    }
                    self.discovery = None;
                }
                Err(std::sync::mpsc::TryRecvError::Empty) => {
                    ctx.request_repaint_after(Duration::from_millis(100))
                }
                Err(std::sync::mpsc::TryRecvError::Disconnected) => self.discovery = None,
            }
        }
        if let Ok(sample) = self.metrics.try_recv() {
            self.usage = sample;
        }
        if let Ok(adapters) = self.adapter_scan.try_recv() {
            self.adapters = adapters;
        }
        ctx.request_repaint_after(Duration::from_millis(250));
        if self.closing
            && self.session.is_none()
            && self.probing.is_none()
            && self
                .virtual_cameras
                .as_ref()
                .is_none_or(|m| m.background.is_empty())
        {
            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
            return;
        }
        if let Some(tray) = &mut self.tray {
            tray.translate(self.lang);
        }
        let close_requested = ctx.input(|i| i.viewport().close_requested());
        let quit_requested = self.quit_requested.load(Ordering::Relaxed);
        if close_requested {
            ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
        }
        if std::mem::take(&mut self.background_on_launch) && self.tray.is_some() {
            ctx.send_viewport_cmd(egui::ViewportCommand::Visible(false));
        }
        if close_requested && self.tray.is_some() {
            hide_window();
        }
        if (quit_requested || (self.tray.is_none() && close_requested)) && !self.closing {
            self.closing = true;
            self.cancel_probe.store(true, Ordering::Relaxed);
            if let Some(session) = &self.session {
                session.stop();
            }
        }
        if !self.closing
            && !self.demo
            && self.discovery.is_none()
            && self.probing.is_none()
            && (!self.refresh || self.session.is_none())
            && (self.refresh || Instant::now() >= self.next_search)
        {
            if self.refresh {
                self.confirmed.clear();
                self.attempted = None;
            }
            let manual = self
                .refresh
                .then(|| self.ip.trim().parse::<Ipv4Addr>().ok())
                .flatten();
            self.refresh = false;
            self.next_search = Instant::now() + Duration::from_secs(15);
            let (send, receive) = std::sync::mpsc::channel();
            self.discovery = Some(receive);

            thread::spawn(move || {
                let mut cameras = discover();
                if let Some(ip) = manual.filter(|ip| !cameras.contains(ip)) {
                    if camera(ip, "status").is_ok() {
                        cameras.push(ip);
                    }
                }
                let _ = send.send(cameras);
            });
        }
        if let Some(receiver) = &self.probing {
            match receiver.try_recv() {
                Ok((ip, modes)) => {
                    if modes.is_empty() {
                        self.status = "Aucune image confirmée sur cette caméra.".into();
                    }
                    self.confirmed.insert(ip, modes);
                    self.probing = None;
                }
                Err(std::sync::mpsc::TryRecvError::Disconnected) => self.probing = None,
                Err(std::sync::mpsc::TryRecvError::Empty) => {}
            }
        }
        let ip = self.ip.trim().parse::<Ipv4Addr>().ok();
        if let Some(ip) = ip {
            if self.cameras.contains(&ip) && !self.confirmed.contains_key(&ip) {
                if let Some(session) = &self.session {
                    session.stop();
                }
            }
            if self.cameras.contains(&ip)
                && !self.confirmed.contains_key(&ip)
                && self.probing.is_none()
                && self.session.is_none()
                && self.discovery.is_none()
                && !self.refresh
                && !self.demo
                && !self.closing
            {
                let (send, receive) = std::sync::mpsc::channel();
                self.probing = Some(receive);
                self.status = "Vérification des images caméra…".into();
                self.cancel_probe.store(false, Ordering::Relaxed);
                let cancel = self.cancel_probe.clone();
                let force=std::mem::take(&mut self.rescan_modes);
                thread::spawn(move || {
                    let _ = send.send((ip, modes::confirmed(ip, &cancel,force)));
                });
            }
        }
        if let Some(web) = self.web.take() {
            web.apply(self);
            self.web = Some(web);
        }
        let ip = self.ip.trim().parse::<Ipv4Addr>().ok();
        let modes = ip
            .and_then(|ip| self.confirmed.get(&ip))
            .cloned()
            .unwrap_or_default();
        let native_fps = preferred_mode(&modes, self.resolution, self.lens)
            .and_then(|m| m.4.parse::<f32>().ok())
            .map(|fps| fps.round() as u32)
            .unwrap_or(30);
        if let Some(manager) = &mut self.virtual_cameras {
            manager.update_background(
                ip,
                self.closing,
                self.probing.as_ref().map(|_| ip).flatten(),
                self.session_ip,
            );
        }
        let background_stopping = self
            .virtual_cameras
            .as_ref()
            .is_some_and(|m| ip.is_some_and(|ip| m.background.contains_key(&ip)));
        let mode = preferred_mode(&modes, self.resolution, self.lens);
        if !self.closing
            && !self.refresh
            && self.probing.is_none()
            && !background_stopping
            && !ctx.input(|i| i.pointer.any_down())
        {
            let source = ip.zip(mode).map(|(ip, m)| (ip, m.0, m.1));
            if self.demo || source.is_some() {
                if let Some(m) = mode.filter(|_| !self.demo) {
                    self.lens = m.1;
                }
                let source = if self.demo { None } else { source };
                let dimensions = output_size(self.resolution);
                // Ce que la caméra envoie vraiment (le signal de test fait du 1080p à 30 images).
                let (camera_size, camera_fps) = match mode.filter(|_| !self.demo) {
                    Some(m) => ((m.2 as usize, m.3 as usize), native_fps),
                    None => ((1920, 1080), 30),
                };
                let plan = Plan::new(camera_size, camera_fps, dimensions, self.fps, self.graphics);
                self.plan = Some(plan.clone());
                let key = format!("{source:?}|{:?}", self.gpu);
                if self.attempted.as_ref() == Some(&key) {
                    if let Some(session) = &self.session {
                        session.update_processing(plan.clone());
                        session.update_image(self.image);
                    }
                }
                if self.attempted.as_ref() != Some(&key) {
                    if let Some(session) = &self.session {
                        session.stop();
                    } else {
                        self.attempted = Some(key);
                        self.texture = None;
                        self.session_ip = source.map(|(ip, _, _)| ip);
                        let target = self
                            .session_ip
                            .and_then(|ip| self.virtual_cameras.as_ref()?.target(ip));
                        let session = Session::run(source, plan, self.gpu, target);
                        session.update_image(self.image);
                        session.show_in(self.web.as_ref().map(web::Interface::content));
                        self.session = Some(session);
                    }
                }
            } else if let Some(session) = &self.session {
                session.stop();
            }
        }
        self.save();
        self.busy.store(
            self.session.is_some()
                || self
                    .virtual_cameras
                    .as_ref()
                    .is_some_and(|m| !m.background.is_empty()),
            Ordering::Relaxed,
        );
        if let Some(web) = &self.web {
            web.publish(self, &modes, mode, native_fps);
        } else {
            egui::CentralPanel::default().show(ctx, |ui| {
                ui.label(&self.status);
            });
        }
    }
}
#[link(name = "user32")]
unsafe extern "system" {
    fn FindWindowW(class: *const u16, title: *const u16) -> isize;
    fn ShowWindow(hwnd: isize, command: i32) -> i32;
    fn SetForegroundWindow(hwnd: isize) -> i32;
    fn IsWindowVisible(hwnd: isize) -> i32;
    fn PostMessageW(hwnd: isize, message: u32, wparam: usize, lparam: isize) -> i32;
    fn SetTimer(
        hwnd: isize,
        id: usize,
        interval_ms: u32,
        callback: unsafe extern "system" fn(isize, u32, usize, u32),
    ) -> usize;
}

const SW_HIDE: i32 = 0;
const SW_RESTORE: i32 = 9;
const WM_PAINT: u32 = 0x000F;

fn window_handle() -> isize {
    let title: Vec<u16> = "GoPro USB\0".encode_utf16().collect();
    unsafe { FindWindowW(std::ptr::null(), title.as_ptr()) }
}

fn hide_window() {
    let hwnd = window_handle();
    if hwnd != 0 {
        unsafe { ShowWindow(hwnd, SW_HIDE) };
    }
}

fn window_hidden() -> bool {
    let hwnd = window_handle();
    hwnd != 0 && unsafe { IsWindowVisible(hwnd) == 0 }
}

fn open_window() {
    let hwnd = window_handle();
    unsafe {
        if hwnd != 0 {
            ShowWindow(hwnd, SW_RESTORE);
            SetForegroundWindow(hwnd);
        }
    }
}

unsafe extern "system" fn update_hidden_window(hwnd: isize, _: u32, _: usize, _: u32) {
    // Windows stops sending regular paint events while hidden. Keep eframe's camera updates running.
    unsafe {
        if IsWindowVisible(hwnd) == 0 {
            PostMessageW(hwnd, WM_PAINT, 0, 0);
        }
    }
}

static RESTART: AtomicBool = AtomicBool::new(false);

struct Tray {
    _icon: tray_icon::TrayIcon,
    restart: tray_icon::menu::MenuItem,
    exit: tray_icon::menu::MenuItem,
    lang: usize,
}
impl Tray {
    const RESTART: [&str; 6] = ["Redémarrer", "Restart", "Reiniciar", "再起動", "Перезапустить", "Neu starten"];
    const EXIT: [&str; 6] = ["Fermer", "Close", "Cerrar", "終了", "Закрыть", "Beenden"];

    fn translate(&mut self, lang: usize) {
        if self.lang != lang {
            self.lang = lang;
            self.restart.set_text(Self::RESTART[lang]);
            self.exit.set_text(Self::EXIT[lang]);
        }
    }
}

/// Icône près de l’horloge : clic gauche, la fenêtre s’ouvre ; clic droit, redémarrer ou fermer.
fn create_tray(ctx: &egui::Context, quit: Arc<AtomicBool>, lang: usize) -> Option<Tray> {
    use tray_icon::{
        menu::{Menu, MenuEvent, MenuItem},
        Icon, MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent,
    };
    let pixels = eframe::icon_data::from_png_bytes(include_bytes!("../assets/camera.png")).ok()?;
    let icon = Icon::from_rgba(pixels.rgba.clone(), pixels.width, pixels.height).ok()?;
    let menu = Menu::new();
    let restart = MenuItem::new(Tray::RESTART[lang], true, None);
    let exit = MenuItem::new(Tray::EXIT[lang], true, None);
    menu.append_items(&[&restart, &exit]).ok()?;
    let restart_id = restart.id().clone();
    let exit_id = exit.id().clone();
    let tray = TrayIconBuilder::new()
        .with_tooltip("GoPro USB")
        .with_icon(icon)
        .with_menu(Box::new(menu))
        .with_menu_on_left_click(false)
        .build()
        .ok()?;
    let hwnd = window_handle();
    if hwnd == 0 || unsafe { SetTimer(hwnd, 1, 100, update_hidden_window) } == 0 {
        return None;
    }
    let ctx = ctx.clone();
    MenuEvent::set_event_handler(Some(move |event: MenuEvent| {
        if event.id == restart_id || event.id == exit_id {
            RESTART.store(event.id == restart_id, Ordering::Relaxed);
            quit.store(true, Ordering::Relaxed);
            ctx.request_repaint();
        }
    }));
    TrayIconEvent::set_event_handler(Some(|event| {
        if matches!(
            event,
            TrayIconEvent::Click {
                button: MouseButton::Left,
                button_state: MouseButtonState::Up,
                ..
            }
        ) {
            open_window();
        }
    }));
    Some(Tray {
        _icon: tray,
        restart,
        exit,
        lang,
    })
}

#[link(name = "kernel32")]
unsafe extern "system" {
    fn CreateMutexW(attributes: *const std::ffi::c_void, owner: i32, name: *const u16) -> isize;
    fn GetLastError() -> u32;
    fn CloseHandle(handle: isize) -> i32;
}

struct Instance(isize);
impl Drop for Instance {
    fn drop(&mut self) {
        if self.0 != 0 {
            unsafe {
                CloseHandle(self.0);
            }
        }
    }
}

fn main() -> eframe::Result {
    if let Some(code) = install::helper() {
        std::process::exit(code);
    }
    if let Some(code)=modern::helper(){std::process::exit(code);}
    if let Some(code) = watch::helper() {
        std::process::exit(code);
    }
    if let Some(code) = vcam::helper() {
        std::process::exit(code);
    }
    let background = std::env::args().any(|arg| arg == "--background");
    let name: Vec<u16> = "Local\\GoPro USB.Application\0".encode_utf16().collect();
    let (instance, exists) = unsafe {
        let handle = CreateMutexW(std::ptr::null(), 0, name.as_ptr());
        (Instance(handle), handle != 0 && GetLastError() == 183)
    };
    if exists {
        if !background {
            open_window();
        }
        return Ok(());
    }
    let _ = watch::launch();
    modern::auto_install();
    thread::spawn(engine::check);
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_icon(
                eframe::icon_data::from_png_bytes(include_bytes!("../assets/camera.png"))
                    .expect("invalid camera icon"),
            )
            .with_active(!background)
            .with_inner_size([1180.0, 760.0])
            .with_min_inner_size([720.0, 520.0]),
        ..Default::default()
    };
    let result = eframe::run_native(
        "GoPro USB",
        options,
        Box::new(move |cc| {
            let mut style = (*cc.egui_ctx.style()).clone();
            style.spacing.item_spacing = egui::vec2(10.0, 11.0);
            style.spacing.button_padding = egui::vec2(10.0, 6.0);
            style.visuals = egui::Visuals::dark();
            style.visuals.panel_fill = egui::Color32::from_rgb(18, 33, 42);
            style.visuals.window_fill = egui::Color32::from_rgb(19, 40, 70);
            style.visuals.selection.bg_fill = egui::Color32::from_rgb(13, 102, 254);
            for widget in [
                &mut style.visuals.widgets.inactive,
                &mut style.visuals.widgets.hovered,
                &mut style.visuals.widgets.active,
            ] {
                widget.corner_radius = egui::CornerRadius::same(7);
            }
            cc.egui_ctx.set_style(style);
            if let Ok(data) = std::fs::read(r"C:\Windows\Fonts\msgothic.ttc") {
                let mut fonts = egui::FontDefinitions::default();
                fonts
                    .font_data
                    .insert("Japanese".into(), egui::FontData::from_owned(data).into());
                for family in [egui::FontFamily::Proportional, egui::FontFamily::Monospace] {
                    fonts
                        .families
                        .entry(family)
                        .or_default()
                        .push("Japanese".into());
                }
                cc.egui_ctx.set_fonts(fonts);
            }
            let mut studio = Studio::load();
            match vcam::Cameras::load() {
                Ok(manager) => studio.virtual_cameras = Some(manager),
                Err(error) => studio.virtual_error = error,
            }
            studio.tray = create_tray(&cc.egui_ctx, studio.quit_requested.clone(), studio.lang);
            studio.background_on_launch = background;
            install::listen_for_quit(studio.quit_requested.clone(), cc.egui_ctx.clone());
            updates::start(cc.egui_ctx.clone(), studio.busy.clone(), window_hidden);
            match web::Interface::new(cc) {
                Ok(web) => studio.web = Some(web),
                Err(error) => studio.status = format!("WebView2 : {error}"),
            }
            Ok(Box::new(studio))
        }),
    );
    // Libère la place avant de relancer, sinon la nouvelle copie croirait que l’application tourne déjà.
    drop(instance);
    if RESTART.load(Ordering::Relaxed) {
        if let Ok(program) = std::env::current_exe() {
            let _ = Command::new(program).spawn();
        }
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    fn plan(fps: u32, output: (usize, usize)) -> Plan {
        Plan::new((1920, 1080), 30, output, fps, true)
    }

    #[test]
    fn preview_shows_real_pixels_or_the_whole_picture() {
        let (width, height) = (3840, 2160);
        let mut pixels = vec![0u8; width * height * 4];
        pixels[((height / 2) * width + width / 2) * 4] = 200;
        let mut out = Vec::new();
        draw_preview(&pixels, (width, height), true, WIDTH, &mut out);
        assert_eq!(out[((HEIGHT / 2) * WIDTH + WIDTH / 2) * 4], 200);
        draw_preview(&pixels, (width, height), false, 640, &mut out);
        assert_eq!(out.len(), 640 * 360 * 4);
        draw_preview(&vec![90u8; 640 * 360 * 4], (640, 360), false, WIDTH, &mut out);
        assert!(out.len() == WIDTH * HEIGHT * 4 && out.iter().all(|v| *v == 90));
    }

    #[test]
    fn settings_of_older_versions_are_kept() {
        let old = r#"[1,"172.0.0.51",7,4,60,0,{"brightness":0.1,"contrast":1.1,"saturation":1.1,"gamma":1.05,"sharpness":0.4,"zoom":1.0,"mirror":false,"flip":true}]"#;
        let value = read_preferences(old).unwrap();
        assert!(value.4 == 60 && value.6.flip && value.7);
    }

    #[test]
    #[ignore = "Requires the connected GoPro; the desktop app must be stopped first"]
    fn measure_camera_modes() {
        let ip: Ipv4Addr = std::env::var("GOPRO_CHECK_IP")
            .expect("GOPRO_CHECK_IP")
            .parse()
            .unwrap();
        engine::check();
        let session = Session::run(
            Some((ip, 12, 4)),
            plan(30, (1920, 1080)),
            Some(2),
            None,
        );
        let mut results = Vec::new();
        for (h, w) in [
            (360, 640),
            (480, 854),
            (720, 1280),
            (1080, 1920),
            (1440, 2560),
            (2160, 3840),
        ] {
            if std::env::var_os("GOPRO_CHECK_FAST").is_some() && ![720,1080].contains(&h){continue;}
            for fps in [15, 24, 30, 50, 60, 75, 100, 120] {
                if std::env::var_os("GOPRO_CHECK_FAST").is_some() && ![30,100,120].contains(&fps){continue;}
                session.update_processing(plan(fps, (w as usize, h as usize)));
                let mut samples = Vec::new();
                let deadline = Instant::now() + Duration::from_millis(3400);
                while Instant::now() < deadline {
                    let mut state = session.shared.lock().unwrap();
                    if state.finished {
                        panic!("Capture ended: {}", state.status);
                    }
                    if state.fps > 0.0 {
                        samples.push(state.fps);
                        state.fps = 0.0;
                    }
                    drop(state);
                    thread::sleep(Duration::from_millis(20));
                }
                let measured = samples.last().copied().unwrap_or(0.0);
                println!("{w}x{h} target={fps} measured={measured:.1}");
                results.push(serde_json::json!({"width":w,"height":h,"target_fps":fps,"measured_fps":measured}));
            }
        }
        session.stop();
        let deadline = Instant::now() + Duration::from_secs(5);
        while !session.shared.lock().unwrap().finished && Instant::now() < deadline {
            thread::sleep(Duration::from_millis(10));
        }
        let path = config_path()
            .unwrap()
            .with_file_name("performance-last.json");
        std::fs::write(&path, serde_json::to_vec_pretty(&results).unwrap()).unwrap();
        assert!(session.shared.lock().unwrap().finished);
    }

    #[test]
    #[ignore = "Mesure la vitesse de ce PC avec le signal de test (deux minutes)"]
    fn measure_test_signal() {
        engine::check();
        println!("{:?}", engine::capabilities().generate);
        let session = Session::run(None, plan(30, (1920, 1080)), None, None);
        session.show_in(Some(Default::default()));
        for output in [(1280, 720), (1920, 1080), (2560, 1440), (3840, 2160)] {
            for fps in [30, 60, 120] {
                session.update_processing(plan(fps, output));
                thread::sleep(Duration::from_secs(9));
                let state = session.shared.lock().unwrap();
                assert!(!state.finished, "{}", state.status);
                println!("{}p {fps} -> {:.1} fps, {} ms, {} lost/s", output.1, state.fps, state.delay, state.lost);
            }
        }
        session.stop();
    }

    fn wait_for(limit: u64, mut done: impl FnMut() -> bool) -> bool {
        let deadline = Instant::now() + Duration::from_secs(limit);
        while Instant::now() < deadline {
            if done() {
                return true;
            }
            thread::sleep(Duration::from_millis(20));
        }
        false
    }

    #[test]
    #[ignore = "Demande une carte graphique compatible Vulkan"]
    fn graphics_chain_accepts_live_changes_and_falls_back() {
        engine::check();
        assert!(engine::capabilities().upscale);
        let session = Session::run(None, plan(60, (2560, 1440)), None, None);
        let picture = |session: &Session| session.shared.lock().unwrap().frame.take();
        assert!(wait_for(15, || picture(&session).is_some()));
        let decoder = session.child.lock().unwrap().as_ref().unwrap().id();
        let mut before = Vec::new();
        assert!(wait_for(5, || picture(&session).map(|p| before = p).is_some()));
        let image = ImageSettings { zoom: 2.0, sharpness: 0.5, mirror: true, brightness: 0.4, ..Default::default() };
        session.update_image(image);
        let light = |p: &[u8]| p.chunks_exact(4).map(|p| p[0] as u64 + p[1] as u64).sum::<u64>();
        assert!(wait_for(6, || picture(&session).is_some_and(|p| light(&p) > light(&before) * 11 / 10)));
        assert_eq!(session.child.lock().unwrap().as_ref().unwrap().id(), decoder);
        // Une carte qui n’existe pas : l’image doit continuer avec le processeur.
        let mut broken = plan(60, (2560, 1440));
        broken.device = "Carte-inexistante".into();
        session.update_processing(broken);
        assert!(wait_for(10, || !session.processing.lock().unwrap().graphics()));
        picture(&session);
        assert!(wait_for(10, || picture(&session).is_some()));
        assert!(!session.shared.lock().unwrap().finished);
        // Mêmes couleurs avec la carte graphique qu’avec le processeur.
        session.update_image(ImageSettings::default());
        let average = |session: &Session| {
            thread::sleep(Duration::from_secs(3));
            let mut sum = [0u64; 3];
            let mut frame = Vec::new();
            assert!(wait_for(5, || picture(session).map(|p| frame = p).is_some()));
            for p in frame.chunks_exact(4) {
                (0..3).for_each(|c| sum[c] += p[c] as u64);
            }
            sum.map(|s| s as f32 / (WIDTH * HEIGHT) as f32)
        };
        let processor = average(&session);
        engine::check();
        session.update_processing(plan(60, (2560, 1440)));
        let graphics = average(&session);
        println!("{processor:?} {graphics:?}");
        assert!((0..3).all(|c| (processor[c] - graphics[c]).abs() < 4.0));
        session.stop();
    }

    #[test]
    fn lenses_are_filtered_by_actual_source_resolution() {
        let modes = [
            (12, 0, 1920, 1080, "29.97".into()),
            (7, 4, 1280, 720, "29.97".into()),
        ];
        assert_eq!(preferred_mode(&modes, 7, 4).unwrap().1, 4);
        assert_eq!(preferred_mode(&modes, 12, 4).unwrap().1, 0);
        assert_eq!(preferred_mode(&modes, 1440, 4).unwrap().3, 1080);
        assert!(preferred_mode(&[], 12, 0).is_none());
    }

    #[test]
    fn filter_changes_keep_the_decoder_running() {
        let session = Session::run(
            None,
            plan(30, (640, 360)),
            Some(u32::MAX),
            None,
        );
        let wait = |session: &Session| {
            let deadline = Instant::now() + Duration::from_secs(8);
            loop {
                let mut shared = session.shared.lock().unwrap();
                if shared.frame.take().is_some() {
                    return true;
                }
                if shared.finished || Instant::now() >= deadline {
                    return false;
                }
                drop(shared);
                thread::sleep(Duration::from_millis(10));
            }
        };
        assert!(wait(&session));
        let decoder = session.child.lock().unwrap().as_ref().unwrap().id();
        let initial = {
            let deadline = Instant::now() + Duration::from_secs(3);
            loop {
                let mut state = session.shared.lock().unwrap();
                if let Some(frame) = state.frame.take() {
                    let avg = frame
                        .chunks_exact(4)
                        .map(|p| p[0] as u64 + p[1] as u64 + p[2] as u64)
                        .sum::<u64>() as f64
                        / (WIDTH * HEIGHT * 3) as f64;
                    break avg;
                }
                assert!(Instant::now() < deadline);
                drop(state);
                thread::sleep(Duration::from_millis(10));
            }
        };
        let mut image = ImageSettings::default();
        image.brightness = 0.3;
        session.update_image(image);
        let deadline = Instant::now() + Duration::from_secs(4);
        let mut changed = false;
        while Instant::now() < deadline {
            let mut state = session.shared.lock().unwrap();
            if let Some(frame) = state.frame.take() {
                let avg = frame
                    .chunks_exact(4)
                    .map(|p| p[0] as u64 + p[1] as u64 + p[2] as u64)
                    .sum::<u64>() as f64
                    / (WIDTH * HEIGHT * 3) as f64;
                if avg > initial + 20.0 {
                    changed = true;
                    break;
                }
            }
            drop(state);
            thread::sleep(Duration::from_millis(10));
        }
        assert!(
            changed,
            "Live filter command did not modify the actual image"
        );
        assert_eq!(
            session.child.lock().unwrap().as_ref().unwrap().id(),
            decoder
        );
        session.stop();
        let deadline = Instant::now() + Duration::from_secs(4);
        while !session.shared.lock().unwrap().finished && Instant::now() < deadline {
            thread::sleep(Duration::from_millis(10));
        }
        assert!(session.shared.lock().unwrap().finished);
    }

    #[test]
    fn decodes_test_signal_and_stops_cleanly() {
        let mut image = ImageSettings::default();
        image.mirror = true;
        image.flip = true;
        let session = Session::run(None, plan(60, (640, 360)), None, None);
        session.update_image(image);
        let deadline = Instant::now() + Duration::from_secs(10);
        let mut samples = 0;
        while Instant::now() < deadline {
            {
                let mut state = session.shared.lock().unwrap();
                if state
                    .frame
                    .take()
                    .is_some_and(|pixels| pixels.len() == WIDTH * HEIGHT * 4)
                {
                    samples += 1;
                }
                if samples >= 2 || state.finished {
                    break;
                }
            }
            thread::sleep(Duration::from_millis(20));
        }
        session.stop();
        let deadline = Instant::now() + Duration::from_secs(3);
        while !session.shared.lock().unwrap().finished && Instant::now() < deadline {
            thread::sleep(Duration::from_millis(20));
        }
        let state = session.shared.lock().unwrap();
        assert!(samples >= 2, "No filtered preview: {}", state.status);
        assert!(state.finished, "Preview worker still running");
    }
}
