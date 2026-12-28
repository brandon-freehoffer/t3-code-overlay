//! Settings file. On Windows the access token is encrypted for the signed-in user (DPAPI).
use serde::{Deserialize, Serialize};
use std::{fs, io, path::PathBuf};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "kebab-case")]
pub enum Corner {
    TopLeft,
    TopCenter,
    #[default]
    TopRight,
    BottomLeft,
    BottomRight,
}

impl Corner {
    pub const ALL: [(Corner, &'static str); 5] = [
        (Corner::TopLeft, "Top left"),
        (Corner::TopCenter, "Top center"),
        (Corner::TopRight, "Top right"),
        (Corner::BottomLeft, "Bottom left"),
        (Corner::BottomRight, "Bottom right"),
    ];
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    pub base_url: Option<String>,
    /// Encrypted on Windows; see `protect`.
    token: Option<String>,
    pub hotkey: String,
    pub strip: bool,
    pub strip_corner: Corner,
    pub panel_pos: Option<[f32; 2]>,
    pub panel_size: [f32; 2],
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            base_url: None,
            token: None,
            hotkey: DEFAULT_HOTKEY.into(),
            strip: true,
            strip_corner: Corner::default(),
            panel_pos: None,
            panel_size: [440.0, 620.0],
        }
    }
}

pub const DEFAULT_HOTKEY: &str = "Ctrl+Shift+Space";

fn path() -> PathBuf {
    let base = std::env::var_os("T3_OVERLAY_HOME").map(PathBuf::from).unwrap_or_else(|| {
        let root = if cfg!(windows) {
            std::env::var_os("APPDATA").map(PathBuf::from)
        } else {
            std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".config"))
        };
        root.unwrap_or_else(std::env::temp_dir).join("t3-overlay")
    });
    base.join("settings.json")
}

impl Settings {
    pub fn load() -> Self {
        fs::read(path()).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default()
    }

    pub fn save(&self) -> io::Result<()> {
        let path = path();
        fs::create_dir_all(path.parent().unwrap())?;
        let tmp = path.with_extension("tmp");
        fs::write(&tmp, serde_json::to_vec_pretty(self)?)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&tmp, fs::Permissions::from_mode(0o600))?;
        }
        fs::rename(tmp, path)
    }

    pub fn token(&self) -> Option<String> {
        self.token.as_deref().and_then(unprotect)
    }

    pub fn set_token(&mut self, token: Option<&str>) {
        self.token = token.and_then(protect);
    }
}

#[cfg(windows)]
fn dpapi(input: &[u8], encrypt: bool) -> Option<Vec<u8>> {
    use windows_sys::Win32::Foundation::LocalFree;
    use windows_sys::Win32::Security::Cryptography::{
        CRYPT_INTEGER_BLOB, CRYPTPROTECT_UI_FORBIDDEN, CryptProtectData, CryptUnprotectData,
    };
    let source = CRYPT_INTEGER_BLOB { cbData: input.len() as u32, pbData: input.as_ptr() as *mut u8 };
    let mut out = CRYPT_INTEGER_BLOB { cbData: 0, pbData: std::ptr::null_mut() };
    // SAFETY: `source` outlives the call, and `out` is freed with LocalFree as documented.
    unsafe {
        use std::ptr::{null, null_mut};
        let ok = if encrypt {
            CryptProtectData(&source, null(), null(), null(), null(), CRYPTPROTECT_UI_FORBIDDEN, &mut out)
        } else {
            CryptUnprotectData(
                &source,
                null_mut(),
                null(),
                null(),
                null(),
                CRYPTPROTECT_UI_FORBIDDEN,
                &mut out,
            )
        };
        if ok == 0 {
            return None;
        }
        let bytes = std::slice::from_raw_parts(out.pbData, out.cbData as usize).to_vec();
        LocalFree(out.pbData as _);
        Some(bytes)
    }
}

#[cfg(windows)]
fn protect(token: &str) -> Option<String> {
    Some(dpapi(token.as_bytes(), true)?.iter().map(|b| format!("{b:02x}")).collect())
}

#[cfg(windows)]
fn unprotect(stored: &str) -> Option<String> {
    let bytes: Option<Vec<u8>> = stored
        .as_bytes()
        .chunks(2)
        .map(|c| u8::from_str_radix(std::str::from_utf8(c).ok()?, 16).ok())
        .collect();
    String::from_utf8(dpapi(&bytes?, false)?).ok()
}

#[cfg(not(windows))]
fn protect(token: &str) -> Option<String> {
    Some(token.into())
}

#[cfg(not(windows))]
fn unprotect(stored: &str) -> Option<String> {
    Some(stored.into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn token_round_trips_and_old_files_still_load() {
        let mut s = Settings::default();
        s.set_token(Some("abc.def"));
        let back: Settings = serde_json::from_str(&serde_json::to_string(&s).unwrap()).unwrap();
        assert_eq!(back.token().as_deref(), Some("abc.def"));
        let sparse: Settings = serde_json::from_str(r#"{"strip":false,"later":1}"#).unwrap();
        assert!(!sparse.strip && sparse.hotkey == DEFAULT_HOTKEY);
    }
}
