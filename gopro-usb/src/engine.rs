//! Moteur vidéo : trouve FFmpeg, vérifie ce que la carte graphique sait vraiment faire,
//! et construit la chaîne de traitement.
//!
//!  - Agrandissement : libplacebo (carte graphique), sinon « lanczos » sur le processeur.
//!  - Images générées : fruc_vulkan (puce Optical Flow des cartes Nvidia RTX, FFmpeg 9.1 et plus),
//!    sinon simple mélange de deux images sur le processeur.
//!
//! Rien n'est supposé d'après le nom de la carte : chaque fonction est essayée une fois au démarrage
//! sur une petite image de test. Si elle échoue, l'application prend la solution suivante toute seule.
use super::*;
use std::{path::PathBuf, sync::RwLock};

/// FFmpeg officiel (gyan.dev, publié sur GitHub). L'empreinte est fixée ici : un autre fichier est refusé.
const PACKAGE: &str =
    "https://github.com/GyanD/codexffmpeg/releases/download/9.1/ffmpeg-9.1-full_build.7z";
const PACKAGE_SHA256: &str = "1a86f2c8b51b4990ae9a0b0f8bd4f345f5c79389d293ac3fda128a58ec507b16";

#[derive(Clone, Default, PartialEq, serde::Serialize)]
pub struct Capabilities {
    pub checked: bool,
    pub found: bool,
    pub version: String,
    /// Appareil Vulkan utilisé par les filtres (vide : choix automatique de FFmpeg).
    pub device: String,
    pub upscale: bool,
    pub generate: bool,
}

static CAPABILITIES: RwLock<Option<Capabilities>> = RwLock::new(None);
static INSTALL: Mutex<String> = Mutex::new(String::new());
static INSTALLING: AtomicBool = AtomicBool::new(false);

pub fn capabilities() -> Capabilities {
    CAPABILITIES.read().unwrap().clone().unwrap_or_default()
}

/// La chaîne « carte graphique » a échoué pendant l'utilisation : on n'y revient plus avant le prochain démarrage.
pub fn graphics_failed() {
    if let Some(value) = CAPABILITIES.write().unwrap().as_mut() {
        value.upscale = false;
        value.generate = false;
    }
}

fn own_folder() -> Option<PathBuf> {
    Some(config_path()?.parent()?.join("ffmpeg"))
}

/// Le FFmpeg de l'application s'il est installé, sinon celui de Windows (PATH).
pub fn ffmpeg() -> String {
    own_folder()
        .map(|folder| folder.join("ffmpeg.exe"))
        .filter(|path| path.is_file())
        .and_then(|path| path.to_str().map(str::to_owned))
        .unwrap_or_else(|| "ffmpeg.exe".into())
}

/// Lance une commande courte ; elle est arrêtée si elle ne répond pas.
fn succeeds(arguments: &[String], limit: Duration) -> bool {
    let Ok(mut child) = hidden(&ffmpeg())
        .current_dir(work_folder())
        .args(arguments)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
    else {
        return false;
    };
    let deadline = Instant::now() + limit;
    loop {
        match child.try_wait() {
            Ok(Some(status)) => return status.success(),
            Ok(None) if Instant::now() < deadline => thread::sleep(Duration::from_millis(25)),
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                return false;
            }
        }
    }
}

pub fn device_arguments(device: &str) -> Vec<String> {
    let name = if device.is_empty() {
        "vulkan=gpu".to_owned()
    } else {
        format!("vulkan=gpu:{device}")
    };
    ["-init_hw_device", &name, "-filter_hw_device", "gpu"]
        .map(str::to_owned)
        .to_vec()
}

fn works(device: &str, filters: &str) -> bool {
    let graph = format!("format=yuv420p,hwupload,{filters},hwdownload,format=rgba");
    let mut arguments: Vec<String> = ["-hide_banner", "-nostdin", "-loglevel", "quiet"]
        .map(str::to_owned)
        .to_vec();
    arguments.extend(device_arguments(device));
    arguments.extend(
        [
            "-f",
            "lavfi",
            "-i",
            "testsrc2=size=640x360:rate=30",
            "-frames:v",
            "6",
            "-vf",
            &graph,
            "-f",
            "null",
            "NUL",
        ]
        .map(str::to_owned),
    );
    succeeds(&arguments, Duration::from_secs(25))
}

/// Nvidia Image Scaling : l'agrandissement fait par Nvidia pour les jeux, qui marche aussi sur une vidéo.
/// (DLSS ne le peut pas : il lui faut les mouvements et la profondeur calculés par un jeu.)
const SHADER: &str = "NVScaler.glsl";

/// FFmpeg travaille dans ce dossier : le filtre y est trouvé par son nom, sans chemin à protéger.
pub fn work_folder() -> PathBuf {
    let folder = own_folder().unwrap_or_else(std::env::temp_dir);
    let _ = std::fs::create_dir_all(&folder);
    folder
}

pub fn check() {
    let shader = work_folder().join(SHADER);
    let content = include_bytes!("../assets/NVScaler.glsl");
    if std::fs::read(&shader).ok().as_deref() != Some(content) {
        let _ = std::fs::write(&shader, content);
    }
    let mut result = Capabilities {
        checked: true,
        ..Default::default()
    };
    if let Ok(output) = hidden(&ffmpeg())
        .args(["-hide_banner", "-version"])
        .output()
    {
        result.found = output.status.success();
        result.version = String::from_utf8_lossy(&output.stdout)
            .split_whitespace()
            .nth(2)
            .unwrap_or_default()
            .split('-')
            .next()
            .unwrap_or_default()
            .to_owned();
    }
    if result.found {
        // La carte Nvidia d'abord : sur un portable, Windows propose souvent la puce Intel en premier.
        for device in ["NVIDIA", ""] {
            if works(device, &format!("libplacebo=w=1280:h=720:upscaler=bilinear:custom_shader_path={SHADER}:format=rgba")) {
                result.device = device.into();
                result.upscale = true;
                result.generate = works(
                    device,
                    "fruc_vulkan=fps=60,libplacebo=w=1280:h=720:format=rgba",
                );
                break;
            }
        }
    }
    *CAPABILITIES.write().unwrap() = Some(result);
}

/// Ce que l'utilisateur a demandé, pour une caméra donnée.
#[derive(Clone, PartialEq, Debug)]
pub struct Plan {
    pub source: (usize, usize),
    pub native_fps: u32,
    pub output: (usize, usize),
    pub fps: u32,
    /// Agrandir avec la carte graphique.
    pub upscale: bool,
    /// Générer les images avec la puce Nvidia.
    pub generate: bool,
    pub device: String,
}

impl Plan {
    pub fn new(
        source: (usize, usize),
        native_fps: u32,
        output: (usize, usize),
        fps: u32,
        graphics: bool,
    ) -> Self {
        let available = capabilities();
        let bigger = output.0 > source.0 || output.1 > source.1;
        let more = fps > native_fps;
        Self {
            source,
            native_fps,
            output,
            fps,
            // Seulement avec des images créées : ce filtre attend l'image suivante, soit 30 à 50 ms de retard
            // de plus. Sans elles, le processeur agrandit aussi bien et tout de suite.
            upscale: graphics && available.upscale && bigger && more,
            generate: graphics && available.generate && more,
            device: available.device,
        }
    }

    pub fn graphics(&self) -> bool {
        self.upscale || self.generate
    }

    pub fn without_graphics(&self) -> Self {
        Self {
            upscale: false,
            generate: false,
            ..self.clone()
        }
    }

    /// Les réglages d'image passent avant l'agrandissement : même rendu, et beaucoup moins de travail.
    pub fn filters(&self) -> String {
        let (source_width, source_height) = self.source;
        let (width, height) = self.output;
        let more = self.fps > self.native_fps;
        let mut graph = vec![
            // La vidéo arrive brute : on lui redonne ses couleurs HD.
            "setparams=range=limited:colorspace=bt709:color_primaries=bt709:color_trc=bt709".to_string(),
            "eq@image=brightness=0:contrast=1:saturation=1:gamma=1".to_string(),
        ];
        if self.fps < self.native_fps {
            graph.push(format!("fps={}", self.fps));
        }
        graph.push("crop@zoom=w=iw:h=ih".into());
        // Taille fixe après le zoom : la suite de la chaîne ne change jamais de taille en cours de route.
        graph.push(format!("scale={source_width}:{source_height}:flags=bicubic"));
        graph.push("cas@sharp=strength=0:enable=0".into());
        graph.push("hflip@mirror=enable=0".into());
        graph.push("vflip@flip=enable=0".into());
        if more && !self.generate {
            graph.push(format!("framerate=fps={}:flags=0", self.fps));
        }
        if self.graphics() {
            graph.push("format=yuv420p".into());
            graph.push("hwupload".into());
            if self.generate {
                graph.push(format!("fruc_vulkan=fps={}:perf=fast", self.fps));
            }
            if self.upscale {
                graph.push(format!(
                    "libplacebo=w={width}:h={height}:upscaler=bilinear:custom_shader_path={SHADER}:format=rgba"
                ));
                // libplacebo rend l'image lui-même : avec « hwdownload », FFmpeg 9.1 tombe à 3 images par seconde.
                graph.push("format=rgba".into());
            } else {
                graph.push("hwdownload".into());
                graph.push("format=yuv420p".into());
            }
        }
        if !self.upscale && self.output != self.source {
            graph.push(format!("scale={width}:{height}:flags=lanczos"));
        }
        graph.push("setsar=1".into());
        graph.join(",")
    }
}

/// "" : rien, "download" : en cours, "error:…" : échec.
pub fn install_status() -> String {
    INSTALL.lock().unwrap().clone()
}

/// Télécharge FFmpeg pour l'application seulement ; celui de Windows n'est pas touché.
pub fn install() {
    if INSTALLING.swap(true, Ordering::Relaxed) {
        return;
    }
    *INSTALL.lock().unwrap() = "download".into();
    thread::spawn(|| {
        let result = install_package();
        if result.is_ok() {
            check();
        }
        *INSTALL.lock().unwrap() = match result {
            Ok(()) => String::new(),
            Err(error) => format!("error:{error}"),
        };
        INSTALLING.store(false, Ordering::Relaxed);
    });
}

fn install_package() -> Result<(), String> {
    let folder = own_folder().ok_or("AppData indisponible")?;
    let work = folder.with_file_name("ffmpeg-nouveau");
    let _ = std::fs::remove_dir_all(&work);
    std::fs::create_dir_all(&work).map_err(|e| e.to_string())?;
    let result = extract_package(&work, &folder);
    let _ = std::fs::remove_dir_all(&work);
    result
}

fn extract_package(work: &std::path::Path, folder: &std::path::Path) -> Result<(), String> {
    let package = work.join("ffmpeg.7z");
    download::fetch(PACKAGE, &package, 900)?;
    if download::sha256(&package)? != PACKAGE_SHA256 {
        return Err("le fichier téléchargé n'est pas le bon, il a été supprimé".into());
    }
    let system = std::env::var_os("SystemRoot").ok_or("SystemRoot indisponible")?;
    let tar = PathBuf::from(system).join("System32").join("tar.exe");
    let extracted = hidden(tar.to_str().ok_or("Chemin invalide")?)
        .args([
            "-xf",
            "ffmpeg.7z",
            "--strip-components=2",
            "*/bin/ffmpeg.exe",
        ])
        .current_dir(work)
        .output()
        .map_err(|e| e.to_string())?;
    if !extracted.status.success() || !work.join("ffmpeg.exe").is_file() {
        return Err(format!(
            "ouverture du fichier impossible : {}",
            String::from_utf8_lossy(&extracted.stderr).trim()
        ));
    }
    std::fs::create_dir_all(folder).map_err(|e| e.to_string())?;
    std::fs::rename(work.join("ffmpeg.exe"), folder.join("ffmpeg.exe")).map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    fn plan(output: (usize, usize), fps: u32) -> Plan {
        Plan {
            source: (1920, 1080),
            native_fps: 30,
            output,
            fps,
            upscale: false,
            generate: false,
            device: String::new(),
        }
    }
    #[test]
    #[ignore = "Télécharge FFmpeg (75 Mo) dans le dossier de l’application"]
    fn downloads_ffmpeg_and_generates_frames() {
        install_package().unwrap();
        check();
        let found = capabilities();
        println!("{} {} {} {}", found.version, found.device, found.upscale, found.generate);
        assert!(found.generate);
    }

    #[test]
    fn native_output_has_no_generated_frames() {
        let graph = plan((1920, 1080), 30).filters();
        assert!(!graph.contains("framerate") && !graph.contains("hwupload"));
    }
    #[test]
    fn graphics_chain_generates_before_upscaling() {
        let mut value = plan((3840, 2160), 60);
        value.upscale = true;
        value.generate = true;
        let graph = value.filters();
        assert!(graph.find("fruc_vulkan").unwrap() < graph.find("libplacebo").unwrap());
        assert!(!graph.contains("framerate="));
        let processor = value.without_graphics().filters();
        assert!(processor.contains("framerate=fps=60") && !processor.contains("hwupload"));
    }
}
