//! Téléchargement par curl (fourni avec Windows) et empreinte SHA-256 par Windows.
use super::*;
use std::path::Path;

fn curl(arguments: &[&str]) -> Result<Vec<u8>, String> {
    let output = hidden("curl.exe")
        .args([
            "--silent",
            "--show-error",
            "--fail",
            "--location",
            "--proto",
            "=https",
            "--proto-redir",
            "=https",
            "--user-agent",
            "GoPro-USB",
        ])
        .args(arguments)
        .output()
        .map_err(|e| e.to_string())?;
    if output.status.success() {
        Ok(output.stdout)
    } else {
        Err(String::from_utf8_lossy(&output.stderr).trim().to_owned())
    }
}

pub fn fetch(url: &str, target: &Path, seconds: u32) -> Result<(), String> {
    curl(&[
        "--max-filesize",
        "400000000",
        "--max-time",
        &seconds.to_string(),
        "--output",
        target.to_str().ok_or("Chemin invalide")?,
        url,
    ])
    .map(|_| ())
}

pub fn text(url: &str) -> Result<String, String> {
    curl(&["--max-time", "20", url]).map(|bytes| String::from_utf8_lossy(&bytes).into_owned())
}

#[link(name = "bcrypt")]
unsafe extern "system" {
    fn BCryptHash(
        algorithm: usize,
        secret: *const u8,
        secret_length: u32,
        input: *const u8,
        input_length: u32,
        output: *mut u8,
        output_length: u32,
    ) -> i32;
}
const BCRYPT_SHA256_ALG_HANDLE: usize = 0x41;

pub fn digest(bytes: &[u8]) -> Result<String, String> {
    let length = u32::try_from(bytes.len()).map_err(|e| e.to_string())?;
    let mut output = [0u8; 32];
    let status = unsafe {
        BCryptHash(
            BCRYPT_SHA256_ALG_HANDLE,
            std::ptr::null(),
            0,
            bytes.as_ptr(),
            length,
            output.as_mut_ptr(),
            32,
        )
    };
    if status != 0 {
        return Err(format!("empreinte impossible (0x{status:08X})"));
    }
    Ok(output.iter().map(|byte| format!("{byte:02x}")).collect())
}

pub fn sha256(path: &Path) -> Result<String, String> {
    digest(&std::fs::read(path).map_err(|e| e.to_string())?)
}

#[cfg(test)]
mod tests {
    #[test]
    fn known_digest() {
        assert_eq!(
            super::digest(b"abc").unwrap(),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
    }
}
