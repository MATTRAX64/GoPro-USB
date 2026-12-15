//! Installation et désinstallation, sans outil externe : le programme s'installe lui-même.
//!  - « GoPro-USB-Setup.exe » (le même programme, renommé) ou « --install » : copie dans
//!    %LOCALAPPDATA%\Programs\GoPro USB, raccourci du menu Démarrer, inscription dans les applications Windows.
//!  - « --uninstall » : retire tout cela. Les réglages de l'utilisateur sont conservés.
//!  - « --quiet » : sans question ni message (mise à jour automatique).
use super::*;
use std::path::{Path, PathBuf};

const UNINSTALL: &str = r"HKCU\Software\Microsoft\Windows\CurrentVersion\Uninstall\GoPro USB";
const PROGRAM: &str = "GoPro USB.exe";
const QUIT_EVENT: &str = "Local\\GoPro USB.Quit";

#[link(name = "user32")]
unsafe extern "system" {
    fn MessageBoxW(window: isize, text: *const u16, title: *const u16, kind: u32) -> i32;
}
#[link(name = "kernel32")]
unsafe extern "system" {
    fn CreateEventW(
        attributes: *const std::ffi::c_void,
        manual: i32,
        state: i32,
        name: *const u16,
    ) -> isize;
    fn OpenEventW(access: u32, inherit: i32, name: *const u16) -> isize;
    fn SetEvent(handle: isize) -> i32;
    fn WaitForSingleObject(handle: isize, timeout: u32) -> u32;
}

fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain(Some(0)).collect()
}
fn message(text: &str, kind: u32) -> i32 {
    unsafe { MessageBoxW(0, wide(text).as_ptr(), wide("GoPro USB").as_ptr(), kind) }
}
const QUESTION: u32 = 0x4 | 0x20 | 0x10000;
const INFORMATION: u32 = 0x40 | 0x10000;
const FAILURE: u32 = 0x10 | 0x10000;
const YES: i32 = 6;

fn folder() -> Result<PathBuf, String> {
    Ok(
        PathBuf::from(std::env::var_os("LOCALAPPDATA").ok_or("AppData indisponible")?)
            .join("Programs")
            .join("GoPro USB"),
    )
}
fn program() -> Option<PathBuf> {
    Some(folder().ok()?.join(PROGRAM))
}
/// Vrai seulement pour le programme installé, jamais pour une version en développement.
pub fn is_installed_program() -> bool {
    let (Ok(current), Some(installed)) = (std::env::current_exe(), program()) else {
        return false;
    };
    current
        .to_string_lossy()
        .eq_ignore_ascii_case(&installed.to_string_lossy())
}

fn menu() -> Result<PathBuf, String> {
    Ok(
        PathBuf::from(std::env::var_os("APPDATA").ok_or("AppData indisponible")?)
            .join(r"Microsoft\Windows\Start Menu\Programs"),
    )
}
fn menu_link() -> Result<PathBuf, String> {
    Ok(menu()?.join("GoPro USB.lnk"))
}
fn startup_link() -> Result<PathBuf, String> {
    Ok(menu()?.join("Startup").join("GoPro USB.lnk"))
}

pub fn starts_with_windows() -> bool {
    startup_link().is_ok_and(|path| path.is_file())
}
pub fn start_with_windows(active: bool) -> Result<(), String> {
    let link = startup_link()?;
    if active {
        let target = program()
            .filter(|path| path.is_file())
            .ok_or("Installe d'abord l'application.")?;
        shortcut(&link, &target, "--background")
    } else if link.is_file() {
        std::fs::remove_file(link).map_err(|e| e.to_string())
    } else {
        Ok(())
    }
}

fn shortcut(link: &Path, target: &Path, arguments: &str) -> Result<(), String> {
    // Les chemins passent par l'environnement : aucun caractère spécial ne peut devenir une commande.
    let script = "$s=(New-Object -ComObject WScript.Shell).CreateShortcut($env:GP_LINK);\
        $s.TargetPath=$env:GP_TARGET;$s.Arguments=$env:GP_ARGUMENTS;\
        $s.WorkingDirectory=Split-Path $env:GP_TARGET;$s.Description='GoPro USB';$s.Save()";
    let status = hidden("powershell.exe")
        .args(["-NoProfile", "-NonInteractive", "-Command", script])
        .env("GP_LINK", link)
        .env("GP_TARGET", target)
        .env("GP_ARGUMENTS", arguments)
        .status()
        .map_err(|e| e.to_string())?;
    if status.success() && link.is_file() {
        Ok(())
    } else {
        Err("Raccourci impossible à créer.".into())
    }
}

fn registry(arguments: &[&str]) -> bool {
    hidden("reg.exe")
        .args(arguments)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|status| status.success())
}

fn register(program: &Path) -> Result<(), String> {
    let path = program.to_string_lossy();
    let place = folder()?.to_string_lossy().into_owned();
    let size = std::fs::metadata(program).map_or(0, |data| data.len() / 1024);
    let remove = format!("\"{path}\" --uninstall");
    let remove_quietly = format!("\"{path}\" --uninstall --quiet");
    let values = [
        ("DisplayName", "REG_SZ", "GoPro USB"),
        ("DisplayVersion", "REG_SZ", env!("CARGO_PKG_VERSION")),
        ("Publisher", "REG_SZ", "Mattrax"),
        ("DisplayIcon", "REG_SZ", &path),
        ("InstallLocation", "REG_SZ", &place),
        ("UninstallString", "REG_SZ", &remove),
        ("QuietUninstallString", "REG_SZ", &remove_quietly),
        ("EstimatedSize", "REG_DWORD", &size.to_string()),
        ("NoModify", "REG_DWORD", "1"),
        ("NoRepair", "REG_DWORD", "1"),
    ];
    for (name, kind, value) in values {
        if !registry(&["add", UNINSTALL, "/v", name, "/t", kind, "/d", value, "/f"]) {
            return Err("Inscription dans Windows impossible.".into());
        }
    }
    Ok(())
}

/// L'application en cours écoute cet événement : l'installateur peut ainsi la fermer proprement.
pub fn listen_for_quit(quit: Arc<AtomicBool>, context: egui::Context) {
    let handle = unsafe { CreateEventW(std::ptr::null(), 1, 0, wide(QUIT_EVENT).as_ptr()) };
    if handle == 0 {
        return;
    }
    thread::spawn(move || {
        if unsafe { WaitForSingleObject(handle, u32::MAX) } == 0 {
            quit.store(true, Ordering::Relaxed);
            context.request_repaint();
        }
    });
}

/// Les autres exemplaires en cours : (numéro, est-ce le gardien lancé par l'application ?).
fn others() -> Vec<(u32, bool)> {
    let all: Vec<_> = watch::processes()
        .into_iter()
        .filter(|process| {
            process.name.eq_ignore_ascii_case(PROGRAM)
                || process.name.eq_ignore_ascii_case("gopro-usb.exe")
        })
        .collect();
    all.iter()
        .filter(|process| process.pid != std::process::id())
        .map(|process| {
            let guardian = all.iter().any(|parent| parent.pid == process.parent);
            (process.pid, guardian)
        })
        .collect()
}
fn wait_until_closed(seconds: u64) -> bool {
    let limit = Instant::now() + Duration::from_secs(seconds);
    while !others().is_empty() {
        if Instant::now() >= limit {
            return false;
        }
        thread::sleep(Duration::from_millis(150));
    }
    true
}

fn close_running() {
    if others().is_empty() {
        return;
    }
    let handle = unsafe { OpenEventW(2, 0, wide(QUIT_EVENT).as_ptr()) };
    if handle != 0 {
        unsafe {
            SetEvent(handle);
            CloseHandle(handle);
        }
        if wait_until_closed(12) {
            return;
        }
    }
    // Les anciennes versions ne connaissent pas cet événement. On arrête l'application, et on laisse
    // le temps à son gardien d'éteindre la caméra ; il n'est arrêté que s'il ne finit pas de lui-même.
    for (pid, guardian) in others() {
        if !guardian {
            watch::terminate(pid);
        }
    }
    if !wait_until_closed(12) {
        for (pid, _) in others() {
            watch::terminate(pid);
        }
        wait_until_closed(3);
    }
}

fn replace_program(current: &Path, target: &Path, folder: &Path) -> Result<(), String> {
    let fresh = folder.join("GoPro USB.nouveau");
    let old = folder.join("GoPro USB.ancien");
    std::fs::copy(current, &fresh).map_err(|e| e.to_string())?;
    for _ in 0..20 {
        let _ = std::fs::remove_file(&old);
        if !target.exists() || std::fs::rename(target, &old).is_ok() {
            if let Err(error) = std::fs::rename(&fresh, target) {
                // Jamais sans programme : l'ancien revient à sa place.
                let _ = std::fs::rename(&old, target);
                let _ = std::fs::remove_file(&fresh);
                return Err(error.to_string());
            }
            let _ = std::fs::remove_file(&old);
            return Ok(());
        }
        thread::sleep(Duration::from_millis(300));
    }
    let _ = std::fs::remove_file(&fresh);
    Err("L'ancienne version est encore ouverte.".into())
}

fn install(background: bool) -> Result<(), String> {
    let current = std::env::current_exe().map_err(|e| e.to_string())?;
    let folder = folder()?;
    let target = folder.join(PROGRAM);
    close_running();
    std::fs::create_dir_all(&folder).map_err(|e| e.to_string())?;
    if !is_installed_program() {
        replace_program(&current, &target, &folder)?;
    }
    shortcut(&menu_link()?, &target, "")?;
    register(&target)?;
    let mut start = Command::new(&target);
    start.current_dir(&folder);
    if background {
        start.arg("--background");
    }
    start.spawn().map(|_| ()).map_err(|e| e.to_string())
}

fn uninstall() -> Result<(), String> {
    close_running();
    vcam::unregister_all();
    for link in [menu_link()?, startup_link()?] {
        if link.is_file() {
            std::fs::remove_file(link).map_err(|e| e.to_string())?;
        }
    }
    registry(&["delete", UNINSTALL, "/f"]);
    // Un programme ne peut pas effacer son propre fichier : une commande discrète s'en charge juste après.
    // Seul ce fichier est effacé, puis le dossier s'il est vide.
    let folder = folder()?;
    hidden("cmd.exe")
        .raw_arg("/d /c ping -n 4 127.0.0.1 >nul & del /q \"%GP_PROGRAM%\" & rmdir \"%GP_FOLDER%\"")
        .env("GP_PROGRAM", folder.join(PROGRAM))
        .env("GP_FOLDER", &folder)
        .current_dir(std::env::temp_dir())
        .spawn()
        .map(|_| ())
        .map_err(|e| e.to_string())
}

fn finish(result: Result<(), String>, quiet: bool, done: Option<&str>, failed: &str) -> i32 {
    match result {
        Ok(()) => {
            if let Some(text) = done.filter(|_| !quiet) {
                message(text, INFORMATION);
            }
            0
        }
        Err(error) => {
            if !quiet {
                message(&format!("{failed}\n{error}"), FAILURE);
            }
            2
        }
    }
}

pub fn helper() -> Option<i32> {
    let arguments: Vec<_> = std::env::args().skip(1).collect();
    let has = |name: &str| arguments.iter().any(|argument| argument == name);
    let quiet = has("--quiet");
    if has("--uninstall") {
        let question =
            "Désinstaller GoPro USB de cet ordinateur ?\n\nTes réglages sont conservés.";
        if !quiet && message(question, QUESTION) != YES {
            return Some(1);
        }
        return Some(finish(
            uninstall(),
            quiet,
            Some("GoPro USB a été désinstallé."),
            "La désinstallation n'a pas pu se terminer :",
        ));
    }
    let setup = std::env::current_exe().is_ok_and(|path| {
        path.file_name().is_some_and(|name| {
            name.to_string_lossy()
                .to_ascii_lowercase()
                .starts_with("gopro-usb-setup")
        })
    });
    // Les autres commandes internes (caméra Windows, gardien…) restent possibles, même dans le fichier Setup.
    let plain = arguments
        .iter()
        .all(|argument| argument == "--quiet" || argument == "--background");
    if !has("--install") && !(setup && plain) {
        return None;
    }
    let question = "Installer GoPro USB sur cet ordinateur ?\n\nIl apparaîtra dans le menu Démarrer et dans les applications installées.";
    if !quiet && message(question, QUESTION) != YES {
        return Some(1);
    }
    Some(finish(
        install(has("--background")),
        quiet,
        None,
        "L'installation n'a pas pu se terminer :",
    ))
}
