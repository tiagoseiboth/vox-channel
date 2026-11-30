use std::fs;
use std::path::Path;
use std::ptr::null_mut;

use thiserror::Error;
use windows::core::PCWSTR;
use windows::Win32::Foundation::{HLOCAL, LocalFree};
use windows::Win32::Security::Cryptography::{
    CryptProtectData, CryptUnprotectData, CRYPTPROTECT_UI_FORBIDDEN, CRYPT_INTEGER_BLOB,
};

#[derive(Debug, Error)]
pub enum SecretsError {
    #[error("Erro de E/S ao acessar segredos: {0}")]
    Io(#[from] std::io::Error),
    #[error("Falha na criptografia DPAPI: {0}")]
    Dpapi(String),
    #[error("Segredo inválido (UTF-8): {0}")]
    Utf8(#[from] std::string::FromUtf8Error),
}

pub fn save_api_key(path: &Path, api_key: &str) -> Result<(), SecretsError> {
    let trimmed = api_key.trim();
    if trimmed.is_empty() {
        if path.exists() {
            fs::remove_file(path)?;
        }
        return Ok(());
    }
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }

    let mut plain = trimmed.as_bytes().to_vec();
    let in_blob = CRYPT_INTEGER_BLOB {
        cbData: plain.len() as u32,
        pbData: plain.as_mut_ptr(),
    };
    let mut out_blob = CRYPT_INTEGER_BLOB::default();

    let desc: Vec<u16> = "VoxChannel Gemini API Key\0".encode_utf16().collect();
    let res = unsafe {
        CryptProtectData(
            &in_blob,
            PCWSTR(desc.as_ptr()),
            None,
            None,
            None,
            CRYPTPROTECT_UI_FORBIDDEN,
            &mut out_blob,
        )
    };

    if let Err(e) = res {
        return Err(SecretsError::Dpapi(e.to_string()));
    }

    let encrypted =
        unsafe { std::slice::from_raw_parts(out_blob.pbData, out_blob.cbData as usize) }.to_vec();
    unsafe {
        let _ = LocalFree(HLOCAL(out_blob.pbData as *mut _));
    }

    fs::write(path, encrypted)?;
    Ok(())
}

pub fn load_api_key(path: &Path) -> Result<Option<String>, SecretsError> {
    if !path.exists() {
        return Ok(None);
    }
    let mut encrypted = fs::read(path)?;
    if encrypted.is_empty() {
        return Ok(None);
    }

    let in_blob = CRYPT_INTEGER_BLOB {
        cbData: encrypted.len() as u32,
        pbData: encrypted.as_mut_ptr(),
    };
    let mut out_blob = CRYPT_INTEGER_BLOB::default();

    let res = unsafe {
        CryptUnprotectData(
            &in_blob,
            Some(null_mut()),
            None,
            None,
            None,
            CRYPTPROTECT_UI_FORBIDDEN,
            &mut out_blob,
        )
    };

    if let Err(e) = res {
        return Err(SecretsError::Dpapi(e.to_string()));
    }

    let decrypted =
        unsafe { std::slice::from_raw_parts(out_blob.pbData, out_blob.cbData as usize) }.to_vec();
    unsafe {
        let _ = LocalFree(HLOCAL(out_blob.pbData as *mut _));
    }

    let key = String::from_utf8(decrypted)?.trim().to_string();
    if key.is_empty() {
        Ok(None)
    } else {
        Ok(Some(key))
    }
}

pub fn resolve_api_key(path: &Path) -> Option<String> {
    if let Ok(Some(key)) = load_api_key(path) {
        return Some(key);
    }
    std::env::var("GEMINI_API_KEY")
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dpapi_round_trip_hides_plaintext_on_disk() {
        let mut dir = std::env::temp_dir();
        dir.push(format!("vox_sec_test_{}", std::process::id()));
        let path = dir.join("secrets.bin");
        let _ = fs::remove_dir_all(&dir);

        let fake_key = "test-fake-api-key-for-dpapi-round-trip-12345";
        save_api_key(&path, fake_key).expect("dpapi protect");

        let raw = fs::read(&path).expect("read encrypted");
        assert!(!raw.windows(fake_key.len()).any(|w| w == fake_key.as_bytes()));

        let loaded = load_api_key(&path).expect("dpapi unprotect");
        assert_eq!(loaded.as_deref(), Some(fake_key));

        let _ = fs::remove_dir_all(&dir);
    }
}
