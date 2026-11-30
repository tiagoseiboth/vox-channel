use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use thiserror::Error;
use unicode_normalization::UnicodeNormalization;
use windows::core::{PCWSTR, PWSTR};
use windows::Win32::System::Registry::{
    RegCloseKey, RegDeleteValueW, RegOpenKeyExW, RegQueryValueExW, RegSetValueExW, HKEY,
    HKEY_CURRENT_USER, KEY_QUERY_VALUE, KEY_SET_VALUE, REG_SZ,
};

#[derive(Debug, Error)]
pub enum ConfigError {
    #[error("Erro de E/S ao acessar configuração: {0}")]
    Io(#[from] std::io::Error),
    #[error("JSON de configuração inválido: {0}")]
    Json(#[from] serde_json::Error),
    #[error("Erro no registro do Windows: {0}")]
    Registry(String),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum Modifier {
    LAlt,
    RAlt,
    LCtrl,
    RCtrl,
    LShift,
    RShift,
    LWin,
}

impl Modifier {
    pub fn display_name(self) -> &'static str {
        match self {
            Modifier::LAlt => "Left Alt",
            Modifier::RAlt => "Right Alt",
            Modifier::LCtrl => "Left Ctrl",
            Modifier::RCtrl => "Right Ctrl",
            Modifier::LShift => "Left Shift",
            Modifier::RShift => "Right Shift",
            Modifier::LWin => "Left Win",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HotkeyConfig {
    pub modifiers: Vec<Modifier>,
    pub key_vk: u32,
    pub key_name: String,
}

impl Default for HotkeyConfig {
    fn default() -> Self {
        Self {
            modifiers: vec![Modifier::LAlt],
            key_vk: 0x47, // 'G'
            key_name: "G".to_string(),
        }
    }
}

impl HotkeyConfig {
    pub fn display_label(&self) -> String {
        let mut parts: Vec<String> = self
            .modifiers
            .iter()
            .map(|m| m.display_name().to_string())
            .collect();
        parts.push(self.key_name.clone());
        parts.join(" + ")
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct AudioConfig {
    pub input_device_id: Option<String>,
    pub max_record_secs: u64,
    pub min_record_ms: u64,
}

impl Default for AudioConfig {
    fn default() -> Self {
        Self {
            input_device_id: None,
            max_record_secs: 30,
            min_record_ms: 250,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct WhisperConfig {
    pub model: String,
    pub threads: usize,
    pub idle_unload_secs: u64,
}

impl Default for WhisperConfig {
    fn default() -> Self {
        Self {
            model: "ggml-small-q5_1.bin".to_string(),
            threads: 4,
            idle_unload_secs: 180,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct GeminiConfig {
    pub model: String,
    pub timeout_ms: u64,
    pub base_url: Option<String>,
}

impl Default for GeminiConfig {
    fn default() -> Self {
        Self {
            model: "gemini-4-hydrogen".to_string(),
            timeout_ms: 8000,
            base_url: None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct FeedbackConfig {
    pub beeps_enabled: bool,
    pub tts_enabled: bool,
    pub competitive_audio_only_in_games: bool,
}

impl Default for FeedbackConfig {
    fn default() -> Self {
        Self {
            beeps_enabled: true,
            tts_enabled: false,
            competitive_audio_only_in_games: false,
        }
    }
}

pub fn default_browser_path() -> String {
    let mut candidates = vec![
        PathBuf::from(r"C:\Program Files\Google\Chrome\Application\chrome.exe"),
        PathBuf::from(r"C:\Program Files (x86)\Google\Chrome\Application\chrome.exe"),
    ];
    if let Ok(local) = std::env::var("LOCALAPPDATA") {
        candidates.push(
            PathBuf::from(local)
                .join("Google")
                .join("Chrome")
                .join("Application")
                .join("chrome.exe"),
        );
    }
    candidates
        .into_iter()
        .find(|p| p.is_file())
        .map(|p| p.to_string_lossy().to_string())
        .unwrap_or_else(|| "chrome.exe".to_string())
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct TtsConfig {
    pub provider: String,
    pub model: String,
    pub voice: String,
    pub style: String,
}

impl Default for TtsConfig {
    fn default() -> Self {
        Self {
            provider: "gemini".to_string(),
            model: "gemini-3.8-flash-lite-tts".to_string(),
            voice: "Laura".to_string(),
            style: "natural, claro e amigável em português do Brasil".to_string(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct AppConfig {
    pub hotkey: HotkeyConfig,
    pub audio: AudioConfig,
    pub whisper: WhisperConfig,
    pub gemini: GeminiConfig,
    pub tts: TtsConfig,
    pub feedback: FeedbackConfig,
    #[serde(default = "default_browser_path")]
    pub browser: String,
    pub apps: BTreeMap<String, String>,
    pub sites: BTreeMap<String, String>,
    pub shortcuts: BTreeMap<String, Vec<String>>,
    pub scripts: BTreeMap<String, String>,
}

impl Default for AppConfig {
    fn default() -> Self {
        let chrome = default_browser_path();
        let mut apps = BTreeMap::new();
        apps.insert("calculadora".to_string(), "calc.exe".to_string());
        apps.insert("bloco de notas".to_string(), "notepad.exe".to_string());
        apps.insert("explorador".to_string(), "explorer.exe".to_string());
        apps.insert("arquivos".to_string(), "explorer.exe".to_string());
        apps.insert("navegador".to_string(), chrome.clone());
        apps.insert("chrome".to_string(), chrome.clone());
        apps.insert("google chrome".to_string(), chrome.clone());
        apps.insert("edge".to_string(), "msedge.exe".to_string());

        let mut sites = BTreeMap::new();
        sites.insert("youtube".to_string(), "https://www.youtube.com".to_string());
        sites.insert("google".to_string(), "https://www.google.com".to_string());

        let mut shortcuts = BTreeMap::new();
        shortcuts.insert("copiar".to_string(), vec!["Ctrl".into(), "C".into()]);
        shortcuts.insert("colar".to_string(), vec!["Ctrl".into(), "V".into()]);
        shortcuts.insert("salvar".to_string(), vec!["Ctrl".into(), "S".into()]);
        shortcuts.insert("desfazer".to_string(), vec!["Ctrl".into(), "Z".into()]);
        shortcuts.insert("alt tab".to_string(), vec!["Alt".into(), "Tab".into()]);
        shortcuts.insert("print".to_string(), vec!["Win".into(), "Shift".into(), "S".into()]);

        Self {
            hotkey: HotkeyConfig::default(),
            audio: AudioConfig::default(),
            whisper: WhisperConfig::default(),
            gemini: GeminiConfig::default(),
            tts: TtsConfig::default(),
            feedback: FeedbackConfig::default(),
            browser: chrome,
            apps,
            sites,
            shortcuts,
            scripts: BTreeMap::new(),
        }
    }
}

impl AppConfig {
    pub fn load_or_create(path: &Path) -> Result<Self, ConfigError> {
        if path.exists() {
            let content = fs::read_to_string(path)?;
            let parsed: AppConfig = serde_json::from_str(&content)?;
            Ok(parsed)
        } else {
            let cfg = AppConfig::default();
            cfg.save(path)?;
            Ok(cfg)
        }
    }

    pub fn save(&self, path: &Path) -> Result<(), ConfigError> {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        let json = serde_json::to_string_pretty(self)?;
        fs::write(path, json)?;
        Ok(())
    }
}

/// Retorna `%LOCALAPPDATA%\VoxChannel` (com fallback para diretório atual).
pub fn data_dir() -> PathBuf {
    if let Ok(local) = std::env::var("LOCALAPPDATA") {
        return PathBuf::from(local).join("VoxChannel");
    }
    std::env::current_dir()
        .unwrap_or_else(|_| PathBuf::from("."))
        .join(".vox-channel")
}

pub fn config_file_path() -> PathBuf {
    data_dir().join("config.json")
}

pub fn secrets_file_path() -> PathBuf {
    data_dir().join("secrets.bin")
}

pub fn log_file_path() -> PathBuf {
    data_dir().join("vox-channel.log")
}

/// Índice de atalhos `.lnk` do Menu Iniciar para abrir aplicativos instalados sem cadastro manual.
#[derive(Debug, Clone, Default)]
pub struct StartMenuIndex {
    entries: BTreeMap<String, PathBuf>,
}

impl StartMenuIndex {
    pub fn scan_default_locations() -> Self {
        let mut dirs = Vec::new();
        if let Ok(appdata) = std::env::var("APPDATA") {
            dirs.push(
                PathBuf::from(appdata)
                    .join("Microsoft")
                    .join("Windows")
                    .join("Start Menu")
                    .join("Programs"),
            );
        }
        if let Ok(program_data) = std::env::var("ProgramData") {
            dirs.push(
                PathBuf::from(program_data)
                    .join("Microsoft")
                    .join("Windows")
                    .join("Start Menu")
                    .join("Programs"),
            );
        }
        let mut idx = Self::scan_dirs(&dirs);
        for env_key in ["USERPROFILE", "PUBLIC"] {
            if let Ok(base) = std::env::var(env_key) {
                let desktop = PathBuf::from(base).join("Desktop");
                if desktop.exists() {
                    collect_lnk_shallow(&desktop, &mut idx.entries);
                }
            }
        }
        idx
    }

    pub fn scan_dirs(dirs: &[PathBuf]) -> Self {
        let mut entries = BTreeMap::new();
        for dir in dirs {
            if dir.exists() {
                collect_lnk_recursive(dir, &mut entries);
            }
        }
        Self { entries }
    }

    pub fn from_entries(entries: BTreeMap<String, PathBuf>) -> Self {
        Self { entries }
    }

    pub fn get(&self, normalized_name: &str) -> Option<&PathBuf> {
        self.entries.get(normalized_name)
    }

    pub fn keys(&self) -> impl Iterator<Item = &String> {
        self.entries.keys()
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }
}

fn collect_lnk_shallow(dir: &Path, out: &mut BTreeMap<String, PathBuf>) {
    let Ok(read_dir) = fs::read_dir(dir) else {
        return;
    };
    for entry in read_dir.flatten() {
        let path = entry.path();
        if path.is_file()
            && path
                .extension()
                .and_then(|e| e.to_str())
                .is_some_and(|e| e.eq_ignore_ascii_case("lnk"))
        {
            if let Some(stem) = path.file_stem().and_then(|s| s.to_str()) {
                let key = normalize_index_key(stem);
                if !key.is_empty() && !key.contains("uninstall") && !key.contains("desinstalar") {
                    out.entry(key).or_insert(path);
                }
            }
        }
    }
}

fn collect_lnk_recursive(dir: &Path, out: &mut BTreeMap<String, PathBuf>) {
    let Ok(read_dir) = fs::read_dir(dir) else {
        return;
    };
    for entry in read_dir.flatten() {
        let path = entry.path();
        if path.is_dir() {
            collect_lnk_recursive(&path, out);
        } else if path
            .extension()
            .and_then(|e| e.to_str())
            .is_some_and(|e| e.eq_ignore_ascii_case("lnk"))
        {
            if let Some(stem) = path.file_stem().and_then(|s| s.to_str()) {
                let key = normalize_index_key(stem);
                if !key.is_empty() && !key.contains("uninstall") && !key.contains("desinstalar") {
                    out.entry(key).or_insert(path);
                }
            }
        }
    }
}

pub fn normalize_index_key(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut last_space = true;
    for ch in input.nfd() {
        if ('\u{0300}'..='\u{036F}').contains(&ch) {
            continue;
        }
        let lower = ch.to_ascii_lowercase();
        if lower.is_alphanumeric() {
            out.push(lower);
            last_space = false;
        } else if !last_space {
            out.push(' ');
            last_space = true;
        }
    }
    out.trim().to_string()
}

const RUN_SUBKEY: &str = "Software\\Microsoft\\Windows\\CurrentVersion\\Run";
const RUN_VALUE_NAME: &str = "VoxChannel";

fn to_wide_null(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

pub fn is_autostart_enabled() -> bool {
    let subkey = to_wide_null(RUN_SUBKEY);
    let val_name = to_wide_null(RUN_VALUE_NAME);
    let mut hkey = HKEY::default();
    unsafe {
        if RegOpenKeyExW(
            HKEY_CURRENT_USER,
            PCWSTR(subkey.as_ptr()),
            0,
            KEY_QUERY_VALUE,
            &mut hkey,
        )
        .is_err()
        {
            return false;
        }
        let res = RegQueryValueExW(
            hkey,
            PCWSTR(val_name.as_ptr()),
            None,
            None,
            None,
            None,
        );
        let _ = RegCloseKey(hkey);
        res.is_ok()
    }
}

pub fn set_autostart(enabled: bool) -> Result<(), ConfigError> {
    let subkey = to_wide_null(RUN_SUBKEY);
    let val_name = to_wide_null(RUN_VALUE_NAME);
    let mut hkey = HKEY::default();
    unsafe {
        RegOpenKeyExW(
            HKEY_CURRENT_USER,
            PCWSTR(subkey.as_ptr()),
            0,
            KEY_SET_VALUE,
            &mut hkey,
        )
        .ok()
        .map_err(|e| ConfigError::Registry(e.to_string()))?;

        let result = if enabled {
            let exe = std::env::current_exe().map_err(|e| {
                let _ = RegCloseKey(hkey);
                ConfigError::Io(e)
            })?;
            let quoted = format!("\"{}\"", exe.display());
            let wide = to_wide_null(&quoted);
            let bytes = std::slice::from_raw_parts(wide.as_ptr() as *const u8, wide.len() * 2);
            RegSetValueExW(hkey, PCWSTR(val_name.as_ptr()), 0, REG_SZ, Some(bytes)).ok()
        } else {
            let _ = RegDeleteValueW(hkey, PCWSTR(val_name.as_ptr()));
            Ok(())
        };

        let _ = RegCloseKey(hkey);
        result.map_err(|e| ConfigError::Registry(e.to_string()))
    }
}

#[allow(dead_code)]
fn _unused_pwstr(_: PWSTR) {}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_hotkey_is_left_alt_g() {
        let cfg = AppConfig::default();
        assert_eq!(cfg.hotkey.modifiers, vec![Modifier::LAlt]);
        assert_eq!(cfg.hotkey.key_vk, 0x47);
        assert_eq!(cfg.hotkey.display_label(), "Left Alt + G");
    }

    #[test]
    fn config_json_round_trip() {
        let mut dir = std::env::temp_dir();
        dir.push(format!("vox_cfg_test_{}", std::process::id()));
        let path = dir.join("config.json");
        let _ = fs::remove_dir_all(&dir);

        let mut cfg = AppConfig::default();
        cfg.feedback.tts_enabled = true;
        cfg.apps.insert("steam".into(), "C:\\Steam\\steam.exe".into());
        cfg.save(&path).expect("save config");

        let loaded = AppConfig::load_or_create(&path).expect("load config");
        assert_eq!(cfg, loaded);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn start_menu_index_ignores_uninstallers() {
        let mut dir = std::env::temp_dir();
        dir.push(format!("vox_lnk_test_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("Discord.lnk"), b"dummy").unwrap();
        fs::write(dir.join("Uninstall Discord.lnk"), b"dummy").unwrap();

        let idx = StartMenuIndex::scan_dirs(&[dir.clone()]);
        assert!(idx.get("discord").is_some());
        assert!(idx.get("uninstall discord").is_none());

        let _ = fs::remove_dir_all(&dir);
    }
}
