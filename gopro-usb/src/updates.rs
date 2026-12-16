//! Mise à jour depuis la page GitHub du projet.
//!  - L'application regarde la dernière version publiée au démarrage, puis toutes les 6 heures.
//!  - Elle télécharge « GoPro-USB-Setup.exe » et vérifie l'empreinte SHA-256 donnée par GitHub
//!    et le numéro de version écrit dans le programme.
//!  - Trouvée juste après le démarrage, ou caméra libre : installée tout de suite (3 secondes de coupure).
//!    Plus tard, jamais pendant que la caméra sert : un bouton apparaît en haut de la fenêtre.
//!
//! Pour publier : changer `version` dans Cargo.toml, compiler, puis créer sur GitHub la version du même
//! numéro (v1.3.0) avec « GoPro-USB-Setup.exe » dedans. Si les numéros ne vont pas ensemble, rien n'est installé.
use super::*;
use std::path::{Path, PathBuf};

const FEED: &str = "https://api.github.com/repos/MATTRAX64/GoPro-USB/releases/latest";
const DOWNLOADS: &str = "https://github.com/MATTRAX64/GoPro-USB/releases/download/";
const SETUP: &str = "GoPro-USB-Setup.exe";
type Version = (u32, u32, u32);

#[derive(Clone, Default, serde::Serialize)]
pub struct Status {
    /// "", "checking", "current", "ready" ou "error"
    pub state: String,
    pub version: String,
}
static STATUS: Mutex<Option<Status>> = Mutex::new(None);
static ASKED: AtomicBool = AtomicBool::new(false);

pub fn status() -> Status {
    STATUS.lock().unwrap().clone().unwrap_or_default()
}
fn set(state: &str, version: &str) {
    *STATUS.lock().unwrap() = Some(Status {
        state: state.into(),
        version: version.into(),
    });
}
/// Bouton « Vérifier maintenant ».
pub fn ask() {
    ASKED.store(true, Ordering::Relaxed);
}

fn parse(text: &str) -> Option<Version> {
    let mut parts = text.trim().trim_start_matches(['v', 'V']).split('.');
    let version = (
        parts.next()?.parse().ok()?,
        parts.next()?.parse().ok()?,
        parts.next().unwrap_or("0").parse().ok()?,
    );
    parts.next().is_none().then_some(version)
}
fn show(version: Version) -> String {
    format!("{}.{}.{}", version.0, version.1, version.2)
}
fn folder() -> Option<PathBuf> {
    Some(config_path()?.with_file_name("Updates"))
}

#[link(name = "version")]
unsafe extern "system" {
    fn GetFileVersionInfoSizeW(file: *const u16, handle: *mut u32) -> u32;
    fn GetFileVersionInfoW(file: *const u16, handle: u32, size: u32, data: *mut u8) -> i32;
    fn VerQueryValueW(
        data: *const u8,
        block: *const u16,
        value: *mut *const u32,
        size: *mut u32,
    ) -> i32;
}
fn version_inside(path: &Path) -> Option<Version> {
    let file: Vec<u16> = path.to_str()?.encode_utf16().chain(Some(0)).collect();
    let root: Vec<u16> = "\\".encode_utf16().chain(Some(0)).collect();
    unsafe {
        let mut handle = 0;
        let size = GetFileVersionInfoSizeW(file.as_ptr(), &mut handle);
        if size == 0 {
            return None;
        }
        let mut data = vec![0u8; size as usize];
        if GetFileVersionInfoW(file.as_ptr(), 0, size, data.as_mut_ptr()) == 0 {
            return None;
        }
        let (mut value, mut length) = (std::ptr::null(), 0);
        if VerQueryValueW(data.as_ptr(), root.as_ptr(), &mut value, &mut length) == 0 || length < 16
        {
            return None;
        }
        let high = value.add(2).read_unaligned();
        let low = value.add(3).read_unaligned();
        Some((high >> 16, high & 0xFFFF, low >> 16))
    }
}

struct Release {
    version: Version,
    url: String,
    sha256: String,
}
fn read_release(page: &str) -> Result<Option<Release>, String> {
    let page: serde_json::Value = serde_json::from_str(page).map_err(|e| e.to_string())?;
    let version = page["tag_name"]
        .as_str()
        .and_then(parse)
        .ok_or("numéro de version illisible")?;
    let Some(asset) = page["assets"]
        .as_array()
        .and_then(|list| list.iter().find(|a| a["name"].as_str() == Some(SETUP)))
    else {
        return Ok(None);
    };
    let url = asset["browser_download_url"].as_str().unwrap_or_default();
    let sha256 = asset["digest"]
        .as_str()
        .and_then(|digest| digest.strip_prefix("sha256:"))
        .unwrap_or_default();
    if !url.starts_with(DOWNLOADS) || sha256.len() != 64 {
        return Err("fichier non vérifiable".into());
    }
    Ok(Some(Release {
        version,
        url: url.into(),
        sha256: sha256.to_ascii_lowercase(),
    }))
}

/// Renvoie la version prête à installer, ou None si l'application est à jour.
fn fetch() -> Result<Option<Version>, String> {
    let current = parse(env!("CARGO_PKG_VERSION")).ok_or("version actuelle illisible")?;
    let folder = folder().ok_or("AppData indisponible")?;
    let Some(release) = read_release(&download::text(FEED)?)?.filter(|r| r.version > current)
    else {
        let _ = std::fs::remove_dir_all(&folder);
        return Ok(None);
    };
    std::fs::create_dir_all(&folder).map_err(|e| e.to_string())?;
    let setup = folder.join(SETUP);
    let matches = |path: &Path| download::sha256(path).is_ok_and(|found| found == release.sha256);
    if !matches(&setup) {
        let partial = folder.join("telechargement.partiel");
        download::fetch(&release.url, &partial, 600)?;
        if !matches(&partial) {
            let _ = std::fs::remove_file(&partial);
            return Err("téléchargement abîmé".into());
        }
        std::fs::rename(&partial, &setup).map_err(|e| e.to_string())?;
    }
    // Sans cette vérification, un mauvais numéro ferait réinstaller la même version en boucle.
    if version_inside(&setup) != Some(release.version) {
        return Err(format!(
            "le fichier de la version {} porte un autre numéro",
            show(release.version)
        ));
    }
    Ok(Some(release.version))
}

pub fn start(context: egui::Context, busy: Arc<AtomicBool>, window_hidden: fn() -> bool) {
    // Une version en développement ne se remplace jamais toute seule.
    if !install::is_installed_program() {
        return;
    }
    thread::spawn(move || {
        let started = Instant::now();
        let mut next = started + Duration::from_secs(5);
        loop {
            thread::sleep(Duration::from_millis(500));
            if !ASKED.swap(false, Ordering::Relaxed) && Instant::now() < next {
                continue;
            }
            let early = started.elapsed() < Duration::from_secs(300);
            // La caméra démarre avec l'application : l'attendre libre voudrait dire ne jamais se mettre à jour.
            let just_started = started.elapsed() < Duration::from_secs(30);
            next = Instant::now() + Duration::from_secs(6 * 3600);
            set("checking", "");
            context.request_repaint();
            match fetch() {
                Ok(Some(version)) => {
                    let version = show(version);
                    set("ready", &version);
                    if !already_tried(&version) && (just_started || !busy.load(Ordering::Relaxed)) {
                        let _ = install(window_hidden());
                    }
                }
                Ok(None) => set("current", env!("CARGO_PKG_VERSION")),
                Err(error) => {
                    set("error", &error);
                    // Internet peut arriver un peu après l'ouverture de Windows.
                    if early {
                        next = Instant::now() + Duration::from_secs(30);
                    }
                }
            }
            context.request_repaint();
        }
    });
}

/// Une version ne s'installe toute seule qu'une fois ; si ça échoue, il reste le bouton.
fn already_tried(version: &str) -> bool {
    folder()
        .and_then(|folder| std::fs::read_to_string(folder.join("essai.txt")).ok())
        .is_some_and(|text| text.trim() == version)
}

pub fn install(background: bool) -> Result<(), String> {
    let status = status();
    let folder = folder().ok_or("AppData indisponible")?;
    let setup = folder.join(SETUP);
    if status.state != "ready" || !setup.is_file() {
        return Err("Aucune mise à jour prête.".into());
    }
    std::fs::write(folder.join("essai.txt"), &status.version).map_err(|e| e.to_string())?;
    let mut command = hidden(setup.to_str().ok_or("Chemin invalide")?);
    command.arg("--quiet").current_dir(std::env::temp_dir());
    if background {
        command.arg("--background");
    }
    command.spawn().map(|_| ()).map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn versions_compare_by_number() {
        assert!(parse("v1.10.0") > parse("1.9.9"));
        assert_eq!(parse("v2.1"), Some((2, 1, 0)));
        assert_eq!(parse("v1.2.3.4"), None);
        assert_eq!(parse("bêta"), None);
    }
    #[test]
    fn only_verifiable_files_from_the_project_are_accepted() {
        let page = |url: &str, digest: &str| {
            serde_json::json!({"tag_name":"v9.0.0","assets":[
                {"name":SETUP,"browser_download_url":url,"digest":digest}]})
            .to_string()
        };
        let digest = format!("sha256:{}", "a".repeat(64));
        let good = format!("{DOWNLOADS}v9.0.0/{SETUP}");
        assert!(read_release(&page(&good, &digest)).unwrap().is_some());
        assert!(read_release(&page("https://example.com/x.exe", &digest)).is_err());
        assert!(read_release(&page(&good, "")).is_err());
        assert!(read_release(r#"{"tag_name":"v9.0.0","assets":[]}"#)
            .unwrap()
            .is_none());
    }
}
