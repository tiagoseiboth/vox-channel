use std::collections::HashSet;
use std::fs;
use std::path::PathBuf;

use strsim::jaro_winkler;
use windows::core::PCWSTR;
use windows::Win32::System::Registry::{
    RegCloseKey, RegOpenKeyExW, RegQueryValueExW, HKEY, HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE,
    KEY_QUERY_VALUE, REG_VALUE_TYPE,
};

use crate::config::normalize_index_key;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SteamGame {
    pub app_id: String,
    pub name: String,
    pub normalized_name: String,
    pub aliases: Vec<String>,
}

#[derive(Debug, Clone, Default)]
pub struct SteamLibraryIndex {
    games: Vec<SteamGame>,
}

impl SteamLibraryIndex {
    pub fn scan_default() -> Self {
        let mut roots = Vec::new();
        if let Some(steam_root) = detect_steam_install_dir() {
            let vdf_path = steam_root.join("steamapps").join("libraryfolders.vdf");
            if let Ok(vdf_content) = fs::read_to_string(&vdf_path) {
                for p in parse_library_folders_vdf(&vdf_content) {
                    push_unique_path(&mut roots, p);
                }
            }
            push_unique_path(&mut roots, steam_root);
        }
        Self::scan_library_dirs(&roots)
    }

    pub fn scan_library_dirs(library_roots: &[PathBuf]) -> Self {
        let mut games = Vec::new();
        let mut seen_ids = HashSet::new();

        for lib_root in library_roots {
            let steamapps = lib_root.join("steamapps");
            let Ok(entries) = fs::read_dir(&steamapps) else {
                continue;
            };
            for entry in entries.flatten() {
                let path = entry.path();
                let Some(fname) = path.file_name().and_then(|s| s.to_str()) else {
                    continue;
                };
                if !fname.starts_with("appmanifest_") || !fname.ends_with(".acf") {
                    continue;
                }
                let Ok(content) = fs::read_to_string(&path) else {
                    continue;
                };
                let Some((app_id, name)) = parse_appmanifest_acf(&content) else {
                    continue;
                };
                if is_non_game_tool(&app_id, &name) || !seen_ids.insert(app_id.clone()) {
                    continue;
                }
                games.push(build_steam_game(app_id, name));
            }
        }

        games.sort_by(|a, b| a.name.cmp(&b.name));
        Self { games }
    }

    pub fn from_games(games: Vec<SteamGame>) -> Self {
        Self { games }
    }

    pub fn games(&self) -> &[SteamGame] {
        &self.games
    }

    pub fn len(&self) -> usize {
        self.games.len()
    }

    pub fn is_empty(&self) -> bool {
        self.games.is_empty()
    }

    pub fn find_by_app_id(&self, app_id: &str) -> Option<&SteamGame> {
        let trimmed = app_id.trim();
        self.games.iter().find(|g| g.app_id == trimmed)
    }

    pub fn find_game(&self, query: &str) -> Option<&SteamGame> {
        let q = normalize_index_key(query);
        if q.is_empty() || q == "steam" {
            return None;
        }

        // 1. Correspondência exata por nome normalizado ou apelido
        for game in &self.games {
            if game.normalized_name == q || game.aliases.iter().any(|a| a == &q) {
                return Some(game);
            }
        }

        // 2. Substring ou Jaro-Winkler controlado
        let mut best: Option<(&SteamGame, f64)> = None;
        for game in &self.games {
            let mut score = if game.normalized_name.contains(&q) && q.len() >= 4 {
                0.93
            } else {
                jaro_winkler(&q, &game.normalized_name)
            };
            for alias in &game.aliases {
                let a_score = if alias.contains(&q) && q.len() >= 4 {
                    0.92
                } else {
                    jaro_winkler(&q, alias)
                };
                if a_score > score {
                    score = a_score;
                }
            }
            if score >= 0.84 && best.as_ref().is_none_or(|(_, b)| score > *b) {
                best = Some((game, score));
            }
        }

        best.map(|(g, _)| g)
    }
}

pub fn build_steam_game(app_id: String, name: String) -> SteamGame {
    let normalized_name = normalize_index_key(&name);
    let mut aliases = Vec::new();
    let mut add_alias = |raw: &str| {
        let k = normalize_index_key(raw);
        if !k.is_empty() && k != normalized_name && !aliases.contains(&k) {
            aliases.push(k);
        }
    };

    for suffix in [" demo", " edition", " definitive edition", " remastered"] {
        if let Some(stripped) = normalized_name.strip_suffix(suffix) {
            add_alias(stripped);
        }
    }

    // Gera sigla automática (ex.: "Counter-Strike 2" -> "cs2", "cs 2", "cs")
    let words: Vec<&str> = normalized_name.split_whitespace().collect();
    if words.len() >= 2 {
        let mut initials = String::new();
        let mut alpha_initials = String::new();
        let mut trailing_nums = Vec::new();
        for w in &words {
            if w.chars().all(|c| c.is_ascii_digit()) {
                initials.push_str(w);
                trailing_nums.push(*w);
            } else if let Some(first) = w.chars().next() {
                initials.push(first);
                alpha_initials.push(first);
            }
        }
        if alpha_initials.len() >= 2 {
            add_alias(&initials);
            add_alias(&alpha_initials);
            if !trailing_nums.is_empty() {
                add_alias(&format!("{alpha_initials} {}", trailing_nums.join(" ")));
            }
        }
    }

    // Apelidos comuns para títulos populares
    match app_id.as_str() {
        "730" => {
            for a in ["cs", "cs2", "cs 2", "cs go", "csgo", "counter strike"] {
                add_alias(a);
            }
        }
        "570" => {
            for a in ["dota", "dota 2", "dota dois"] {
                add_alias(a);
            }
        }
        "440" => {
            for a in ["tf2", "team fortress", "team fortress 2"] {
                add_alias(a);
            }
        }
        "271590" => {
            for a in ["gta", "gta 5", "gta v", "grand theft auto"] {
                add_alias(a);
            }
        }
        "1172470" => {
            for a in ["apex", "apex legends"] {
                add_alias(a);
            }
        }
        "359550" => {
            for a in ["r6", "rainbow six", "rainbow six siege"] {
                add_alias(a);
            }
        }
        "1086940" => {
            for a in ["bg3", "baldurs gate", "baldurs gate 3"] {
                add_alias(a);
            }
        }
        _ => {}
    }

    SteamGame {
        app_id,
        name,
        normalized_name,
        aliases,
    }
}

pub fn parse_library_folders_vdf(content: &str) -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    for line in content.lines() {
        if let Some((k, v)) = parse_vdf_kv(line) {
            if k.eq_ignore_ascii_case("path") && !v.is_empty() {
                let unescaped = v.replace("\\\\", "\\").replace('/', "\\");
                push_unique_path(&mut dirs, PathBuf::from(unescaped));
            }
        }
    }
    dirs
}

pub fn parse_appmanifest_acf(content: &str) -> Option<(String, String)> {
    let mut app_id = None;
    let mut name = None;
    for line in content.lines() {
        if let Some((k, v)) = parse_vdf_kv(line) {
            if k.eq_ignore_ascii_case("appid") && app_id.is_none() {
                app_id = Some(v);
            } else if k.eq_ignore_ascii_case("name") && name.is_none() {
                name = Some(v);
            }
            if app_id.is_some() && name.is_some() {
                break;
            }
        }
    }
    match (app_id, name) {
        (Some(id), Some(n)) if !id.is_empty() && !n.is_empty() && id.chars().all(|c| c.is_ascii_digit()) => {
            Some((id, n))
        }
        _ => None,
    }
}

fn parse_vdf_kv(line: &str) -> Option<(String, String)> {
    let mut parts = Vec::new();
    let mut chars = line.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '"' {
            let mut val = String::new();
            while let Some(inner) = chars.next() {
                if inner == '\\' {
                    if let Some(next_ch) = chars.peek().copied() {
                        val.push('\\');
                        val.push(next_ch);
                        chars.next();
                        continue;
                    }
                }
                if inner == '"' {
                    break;
                }
                val.push(inner);
            }
            parts.push(val);
            if parts.len() == 2 {
                break;
            }
        }
    }
    if parts.len() == 2 {
        Some((parts[0].clone(), parts[1].clone()))
    } else {
        None
    }
}

fn is_non_game_tool(app_id: &str, name: &str) -> bool {
    if app_id == "228980" {
        return true;
    }
    let norm = normalize_index_key(name);
    norm.starts_with("steamworks common")
        || norm.starts_with("proton ")
        || norm.starts_with("steam linux runtime")
}

fn push_unique_path(out: &mut Vec<PathBuf>, path: PathBuf) {
    let key = path.to_string_lossy().replace('/', "\\").to_ascii_lowercase();
    if !out
        .iter()
        .any(|p| p.to_string_lossy().replace('/', "\\").to_ascii_lowercase() == key)
    {
        out.push(path);
    }
}

fn detect_steam_install_dir() -> Option<PathBuf> {
    if let Some(p) = read_reg_string(HKEY_CURRENT_USER, "Software\\Valve\\Steam", "SteamPath") {
        let pb = PathBuf::from(p.replace('/', "\\"));
        if pb.is_dir() {
            return Some(pb);
        }
    }
    if let Some(p) = read_reg_string(
        HKEY_LOCAL_MACHINE,
        "SOFTWARE\\WOW6432Node\\Valve\\Steam",
        "InstallPath",
    ) {
        let pb = PathBuf::from(p.replace('/', "\\"));
        if pb.is_dir() {
            return Some(pb);
        }
    }
    let fallback = PathBuf::from(r"C:\Program Files (x86)\Steam");
    if fallback.is_dir() {
        Some(fallback)
    } else {
        None
    }
}

fn read_reg_string(root: HKEY, subkey: &str, value_name: &str) -> Option<String> {
    let subkey_w: Vec<u16> = subkey.encode_utf16().chain(std::iter::once(0)).collect();
    let val_w: Vec<u16> = value_name.encode_utf16().chain(std::iter::once(0)).collect();
    let mut hkey = HKEY::default();
    unsafe {
        if RegOpenKeyExW(root, PCWSTR(subkey_w.as_ptr()), 0, KEY_QUERY_VALUE, &mut hkey).is_err() {
            return None;
        }
        let mut ty = REG_VALUE_TYPE::default();
        let mut size = 0u32;
        let ok = RegQueryValueExW(
            hkey,
            PCWSTR(val_w.as_ptr()),
            None,
            Some(&mut ty),
            None,
            Some(&mut size),
        )
        .is_ok();
        if !ok || size < 2 {
            let _ = RegCloseKey(hkey);
            return None;
        }
        let mut buf = vec![0u16; (size as usize).div_ceil(2)];
        let ok2 = RegQueryValueExW(
            hkey,
            PCWSTR(val_w.as_ptr()),
            None,
            Some(&mut ty),
            Some(buf.as_mut_ptr().cast()),
            Some(&mut size),
        )
        .is_ok();
        let _ = RegCloseKey(hkey);
        if !ok2 {
            return None;
        }
        let end = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
        let s = String::from_utf16_lossy(&buf[..end]).trim().to_string();
        if s.is_empty() {
            None
        } else {
            Some(s)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_vdf_libraries_and_acf_manifests() {
        let vdf = r#"
"libraryfolders"
{
	"0"
	{
		"path"		"C:\\Program Files (x86)\\Steam"
	}
	"1"
	{
		"path"		"E:\\SteamLibrary"
	}
}
"#;
        let paths = parse_library_folders_vdf(vdf);
        assert_eq!(
            paths,
            vec![
                PathBuf::from(r"C:\Program Files (x86)\Steam"),
                PathBuf::from(r"E:\SteamLibrary")
            ]
        );

        let acf = r#"
"AppState"
{
	"appid"		"730"
	"name"		"Counter-Strike 2"
}
"#;
        assert_eq!(
            parse_appmanifest_acf(acf),
            Some(("730".into(), "Counter-Strike 2".into()))
        );
    }

    #[test]
    fn scans_temp_steam_library_and_matches_aliases() {
        let mut dir = std::env::temp_dir();
        dir.push(format!("vox_steam_test_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let steamapps = dir.join("steamapps");
        fs::create_dir_all(&steamapps).unwrap();

        fs::write(
            steamapps.join("appmanifest_228980.acf"),
            "\"AppState\" {\n \"appid\" \"228980\"\n \"name\" \"Steamworks Common Redistributables\"\n}\n",
        )
        .unwrap();
        fs::write(
            steamapps.join("appmanifest_730.acf"),
            "\"AppState\" {\n \"appid\" \"730\"\n \"name\" \"Counter-Strike 2\"\n}\n",
        )
        .unwrap();

        let idx = SteamLibraryIndex::scan_library_dirs(&[dir.clone()]);
        assert_eq!(idx.len(), 1);
        assert!(idx.find_game("steam").is_none());

        for q in ["counter strike 2", "counter strike", "cs2", "cs"] {
            let g = idx.find_game(q).expect(q);
            assert_eq!(g.app_id, "730");
            assert_eq!(g.name, "Counter-Strike 2");
        }

        let _ = fs::remove_dir_all(&dir);
    }
}
