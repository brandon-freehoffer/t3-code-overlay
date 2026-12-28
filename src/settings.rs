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

/// Where the user dragged the strip to, in screen pixels.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct Spot {
    pub point: [f32; 2],
    /// Which part of the strip `point` is: 0 is its left or top edge, 0.5 the middle, 1 its right
    /// or bottom edge. The strip changes size, and has to grow away from the side it sits on.
    pub anchor: [f32; 2],
}

impl Spot {
    pub fn new(min: [f32; 2], size: [f32; 2], screen: [f32; 2]) -> Self {
        let middle = |i: usize| (min[i] + size[i] / 2.0).rem_euclid(screen[i]) / screen[i];
        let across = match middle(0) {
            ..0.34 => 0.0,
            0.34..0.66 => 0.5,
            _ => 1.0,
        };
        let anchor = [across, if middle(1) < 0.5 { 0.0 } else { 1.0 }];
        Self { point: [min[0] + anchor[0] * size[0], min[1] + anchor[1] * size[1]], anchor }
    }

    /// The top left corner of a strip this big.
    pub fn min(&self, size: [f32; 2]) -> [f32; 2] {
        [self.point[0] - self.anchor[0] * size[0], self.point[1] - self.anchor[1] * size[1]]
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "kebab-case")]
pub enum Theme {
    #[default]
    Dark,
    Light,
    Custom,
}

impl Theme {
    pub const ALL: [(Theme, &'static str); 3] =
        [(Theme::Dark, "Dark"), (Theme::Light, "Light"), (Theme::Custom, "Custom")];
}

/// The colors a theme is made of, as red, green and blue. The rest are mixed from these.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Colors {
    pub background: [u8; 3],
    pub text: [u8; 3],
    pub attention: [u8; 3],
    pub working: [u8; 3],
    pub finished: [u8; 3],
    pub failed: [u8; 3],
}

impl Colors {
    pub const DARK: Colors = Colors {
        background: [0x15, 0x17, 0x1c],
        text: [0xec, 0xea, 0xe5],
        attention: [0xf3, 0xb9, 0x4d],
        working: [0x7c, 0xb0, 0xff],
        finished: [0x74, 0xc6, 0x95],
        failed: [0xf4, 0x83, 0x7d],
    };
    pub const LIGHT: Colors = Colors {
        background: [0xf7, 0xf7, 0xf5],
        text: [0x1c, 0x1f, 0x25],
        attention: [0x8c, 0x54, 0x00],
        working: [0x1d, 0x5c, 0xb8],
        finished: [0x1c, 0x6e, 0x42],
        failed: [0xb0, 0x30, 0x2a],
    };
}

impl Default for Colors {
    fn default() -> Self {
        Self::DARK
    }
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
    /// Set once the strip is dragged; picking a corner clears it.
    pub strip_spot: Option<Spot>,
    pub theme: Theme,
    /// Kept while another theme is in use. None until Custom is first picked.
    pub custom_colors: Option<Colors>,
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
            strip_spot: None,
            theme: Theme::default(),
            custom_colors: None,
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

    pub fn colors(&self) -> Colors {
        match self.theme {
            Theme::Dark => Colors::DARK,
            Theme::Light => Colors::LIGHT,
            Theme::Custom => self.custom_colors.unwrap_or_default(),
        }
    }

    /// Custom starts from the colors that were on screen.
    pub fn set_theme(&mut self, theme: Theme) {
        if theme == Theme::Custom && self.custom_colors.is_none() {
            self.custom_colors = Some(self.colors());
        }
        self.theme = theme;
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
        assert_eq!(sparse.colors(), Colors::DARK);
    }

    #[test]
    fn a_dragged_strip_grows_away_from_its_side() {
        let screen = [1920.0, 1080.0];
        let right = Spot::new([1700.0, 20.0], [200.0, 30.0], screen);
        assert_eq!(right.min([200.0, 30.0]), [1700.0, 20.0]);
        assert_eq!(right.min([300.0, 80.0]), [1600.0, 20.0]);
        let bottom_left = Spot::new([10.0, 1000.0], [200.0, 30.0], screen);
        assert_eq!(bottom_left.min([300.0, 80.0]), [10.0, 950.0]);
        // On a second screen to the left, positions are negative.
        let other = Spot::new([-220.0, 20.0], [200.0, 30.0], screen);
        assert_eq!(other.min([300.0, 30.0]), [-320.0, 20.0]);
    }

    #[test]
    fn custom_starts_from_the_current_theme_and_is_kept() {
        let mut s = Settings::default();
        s.set_theme(Theme::Light);
        s.set_theme(Theme::Custom);
        assert_eq!(s.colors(), Colors::LIGHT);
        s.custom_colors.as_mut().unwrap().text = [1, 2, 3];
        s.set_theme(Theme::Dark);
        let mut s: Settings = serde_json::from_str(&serde_json::to_string(&s).unwrap()).unwrap();
        assert_eq!(s.colors(), Colors::DARK);
        s.set_theme(Theme::Custom);
        assert_eq!(s.colors().text, [1, 2, 3]);
    }
}
