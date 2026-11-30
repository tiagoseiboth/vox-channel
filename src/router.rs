use std::path::PathBuf;

use strsim::jaro_winkler;
use unicode_normalization::UnicodeNormalization;

use crate::config::{AppConfig, StartMenuIndex};
use crate::steam::SteamLibraryIndex;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MediaAction {
    PlayPause,
    Next,
    Previous,
    Stop,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WindowAction {
    Minimize,
    Maximize,
    Restore,
    SwitchNext,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PowerAction {
    Shutdown,
    Restart,
    Suspend,
}

impl PowerAction {
    pub fn label(&self) -> &'static str {
        match self {
            PowerAction::Shutdown => "desligar o computador",
            PowerAction::Restart => "reiniciar o computador",
            PowerAction::Suspend => "suspender o computador",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Command {
    OpenApp { name: String, target: String },
    OpenSite { name: String, url: String },
    OpenSteamGame { name: String, app_id: String },
    SetVolume(u8),
    ChangeVolume(i16),
    ToggleMute(Option<bool>),
    Media(MediaAction),
    Window(WindowAction),
    DictateText(String),
    SendShortcut { name: String, keys: Vec<String> },
    RunScript { name: String, path: PathBuf },
    CloseApp { query: String },
    SystemPower(PowerAction),
    ConfirmPending,
    CancelPending,
    AskGemini(String),
}

impl Command {
    pub fn is_destructive(&self) -> bool {
        matches!(self, Command::CloseApp { .. } | Command::SystemPower(_))
    }

    pub fn confirmation_prompt(&self) -> String {
        match self {
            Command::CloseApp { query } => format!("fechar o aplicativo \"{query}\""),
            Command::SystemPower(p) => p.label().to_string(),
            _ => String::new(),
        }
    }
}

pub fn normalize_pt(input: &str) -> String {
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

pub fn parse_pt_number(text: &str) -> Option<i32> {
    for tok in text.split_whitespace() {
        if let Ok(n) = tok.parse::<i32>() {
            return Some(n);
        }
    }

    let cleaned = text.replace(" e ", " ");
    let words: Vec<&str> = cleaned.split_whitespace().collect();
    if words.is_empty() {
        return None;
    }

    let mut total = 0i32;
    let mut matched = false;
    for w in words {
        let val = match w {
            "zero" => Some(0),
            "um" | "uma" => Some(1),
            "dois" | "duas" => Some(2),
            "tres" => Some(3),
            "quatro" => Some(4),
            "cinco" => Some(5),
            "seis" | "meia" => Some(6),
            "sete" => Some(7),
            "oito" => Some(8),
            "nove" => Some(9),
            "dez" => Some(10),
            "onze" => Some(11),
            "doze" => Some(12),
            "treze" => Some(13),
            "quatorze" | "catorze" => Some(14),
            "quinze" => Some(15),
            "dezesseis" => Some(16),
            "dezessete" => Some(17),
            "dezoito" => Some(18),
            "dezenove" => Some(19),
            "vinte" => Some(20),
            "trinta" => Some(30),
            "quarenta" => Some(40),
            "cinquenta" => Some(50),
            "sessenta" => Some(60),
            "setenta" => Some(70),
            "oitenta" => Some(80),
            "noventa" => Some(90),
            "cem" | "cento" => Some(100),
            _ => None,
        };
        if let Some(v) = val {
            total += v;
            matched = true;
        }
    }

    if matched {
        Some(total)
    } else {
        None
    }
}

pub fn route_transcript(
    raw_text: &str,
    config: &AppConfig,
    start_menu: &StartMenuIndex,
    steam_library: &SteamLibraryIndex,
    has_pending_confirmation: bool,
) -> Command {
    let original = raw_text.trim();
    let norm = normalize_pt(original);
    if norm.is_empty() {
        return Command::AskGemini(original.to_string());
    }
    let norm = strip_politeness(&norm).to_string();

    if has_pending_confirmation {
        if matches!(
            norm.as_str(),
            "confirmar" | "confirma" | "sim" | "pode confirmar" | "executar" | "ok" | "pode"
        ) {
            return Command::ConfirmPending;
        }
        if matches!(
            norm.as_str(),
            "cancelar" | "cancela" | "nao" | "abortar" | "parar" | "deixa"
        ) {
            return Command::CancelPending;
        }
    }

    // Pergunta explícita não deve disparar ações locais por engano
    if is_question_phrase(&norm, original) {
        return Command::AskGemini(original.to_string());
    }

    // Ditado preservando pontuação/caixa original após o prefixo
    if let Some(dictated) = extract_dictation(original) {
        if !dictated.is_empty() {
            return Command::DictateText(dictated);
        }
    }

    // Energia (destrutivo — confirmado depois no Executor)
    if let Some(power) = match_power_command(&norm) {
        return Command::SystemPower(power);
    }

    // Fechar aplicativo (destrutivo)
    for prefix in [
        "fechar ",
        "fecha ",
        "feche ",
        "fecho ",
        "encerrar ",
        "encerra ",
        "encerre ",
    ] {
        if let Some(rest) = norm.strip_prefix(prefix) {
            let q = strip_article(rest);
            if !q.is_empty() {
                return Command::CloseApp {
                    query: q.to_string(),
                };
            }
        }
    }

    // Volume e mudo
    if let Some(cmd) = match_volume_command(&norm) {
        return cmd;
    }

    // Mídia
    if let Some(media) = match_media_command(&norm) {
        return Command::Media(media);
    }

    // Janelas
    if let Some(win) = match_window_command(&norm) {
        return Command::Window(win);
    }

    // Atalhos pré-cadastrados
    if let Some(rest) = norm
        .strip_prefix("atalho ")
        .or_else(|| norm.strip_prefix("executar atalho "))
        .or_else(|| norm.strip_prefix("pressionar "))
    {
        if let Some((name, keys)) = match_shortcut(rest, config) {
            return Command::SendShortcut { name, keys };
        }
    }

    // Scripts pré-cadastrados
    if let Some(rest) = norm
        .strip_prefix("rodar script ")
        .or_else(|| norm.strip_prefix("executar script "))
        .or_else(|| norm.strip_prefix("rodar "))
        .or_else(|| norm.strip_prefix("executar "))
    {
        if let Some((name, path)) = match_script(rest, config) {
            return Command::RunScript { name, path };
        }
    } else if let Some((name, path)) = match_script(&norm, config) {
        return Command::RunScript { name, path };
    }

    // Abrir site, jogo da Steam ou aplicativo
    const OPEN_PREFIXES: &[&str] = &[
        "abrir ",
        "abre ",
        "abra ",
        "abro ",
        "aabro ",
        "iniciar ",
        "inicia ",
        "inicie ",
        "jogar ",
        "joga ",
        "jogue ",
        "ir para ",
        "acessar ",
        "acesse ",
    ];
    if let Some(rest) = OPEN_PREFIXES.iter().find_map(|p| norm.strip_prefix(p)) {
        let trimmed_rest = rest.trim();
        let explicit_site = trimmed_rest.starts_with("site ")
            || trimmed_rest.starts_with("o site ")
            || trimmed_rest.starts_with("a site ")
            || trimmed_rest.starts_with("no site ");
        let target_name = strip_article(rest);
        if let Some((name, url)) = match_site(target_name, config) {
            return Command::OpenSite { name, url };
        }
        if !explicit_site {
            if target_name != "steam" {
                if let Some(game) = steam_library.find_game(target_name) {
                    return Command::OpenSteamGame {
                        name: game.name.clone(),
                        app_id: game.app_id.clone(),
                    };
                }
            }
            if let Some((name, target)) = match_app(target_name, config, start_menu) {
                return Command::OpenApp { name, target };
            }
        }
    }

    // Correspondência direta a um atalho conhecido sem prefixo
    if let Some((name, keys)) = match_shortcut(&norm, config) {
        return Command::SendShortcut { name, keys };
    }

    Command::AskGemini(original.to_string())
}

fn is_question_phrase(norm: &str, original: &str) -> bool {
    if original.trim_end().ends_with('?') {
        return true;
    }
    const STARTERS: &[&str] = &[
        "o que ",
        "qual ",
        "quais ",
        "quem ",
        "onde ",
        "quando ",
        "como ",
        "por que ",
        "porque ",
        "quanto ",
        "quantos ",
        "me explica ",
        "explique ",
        "resuma ",
        "me diga ",
        "me fale ",
        "voce sabe ",
    ];
    STARTERS.iter().any(|s| norm.starts_with(s))
}

fn extract_dictation(original: &str) -> Option<String> {
    let lower = original.to_lowercase();
    let prefixes = [
        "digitar:",
        "digitar ",
        "digite:",
        "digite ",
        "escrever:",
        "escrever ",
        "escreva:",
        "escreva ",
        "ditar:",
        "ditar ",
    ];
    for p in prefixes {
        if lower.starts_with(p) {
            let slice = &original[p.len()..];
            return Some(slice.trim().to_string());
        }
    }
    None
}

fn strip_politeness(mut s: &str) -> &str {
    loop {
        let trimmed = s.trim();
        let mut stripped = None;
        for p in [
            "por favor ",
            "pode ",
            "poderia ",
            "consegue ",
            "quero ",
            "me ",
        ] {
            if let Some(rest) = trimmed.strip_prefix(p) {
                stripped = Some(rest.trim());
                break;
            }
        }
        match stripped {
            Some(next) if !next.is_empty() => s = next,
            _ => return trimmed,
        }
    }
}

fn strip_article(mut s: &str) -> &str {
    loop {
        let trimmed = s.trim();
        let mut stripped = None;
        for art in [
            "o ",
            "a ",
            "os ",
            "as ",
            "do ",
            "da ",
            "um ",
            "uma ",
            "site ",
            "aplicativo ",
            "app ",
            "programa ",
            "jogo ",
            "game ",
        ] {
            if let Some(rest) = trimmed.strip_prefix(art) {
                stripped = Some(rest.trim());
                break;
            }
        }
        match stripped {
            Some(next) if !next.is_empty() => s = next,
            _ => return trimmed,
        }
    }
}

fn match_power_command(norm: &str) -> Option<PowerAction> {
    if norm == "desligar"
        || norm == "desligar pc"
        || norm == "desligar o pc"
        || norm == "desligar computador"
        || norm == "desligar o computador"
    {
        return Some(PowerAction::Shutdown);
    }
    if norm == "reiniciar"
        || norm == "reiniciar pc"
        || norm == "reiniciar o pc"
        || norm == "reiniciar computador"
        || norm == "reiniciar o computador"
    {
        return Some(PowerAction::Restart);
    }
    if norm == "suspender"
        || norm == "suspender pc"
        || norm == "suspender o pc"
        || norm == "suspender computador"
        || norm == "suspender o computador"
    {
        return Some(PowerAction::Suspend);
    }
    None
}

fn match_volume_command(norm: &str) -> Option<Command> {
    if matches!(
        norm,
        "mutar" | "silenciar" | "mudo" | "tirar som" | "sem som" | "mutar som"
    ) {
        return Some(Command::ToggleMute(Some(true)));
    }
    if matches!(
        norm,
        "desmutar" | "ativar som" | "voltar som" | "tirar do mudo"
    ) {
        return Some(Command::ToggleMute(Some(false)));
    }
    if matches!(norm, "alternar mudo" | "som") {
        return Some(Command::ToggleMute(None));
    }

    if norm.contains("aumentar volume")
        || norm.contains("aumenta o volume")
        || norm.contains("subir volume")
        || norm == "mais volume"
    {
        let delta = parse_pt_number(norm).unwrap_or(10).clamp(1, 100) as i16;
        return Some(Command::ChangeVolume(delta));
    }

    if norm.contains("baixar volume")
        || norm.contains("abaixar volume")
        || norm.contains("diminuir volume")
        || norm.contains("diminui o volume")
        || norm == "menos volume"
    {
        let delta = parse_pt_number(norm).unwrap_or(10).clamp(1, 100) as i16;
        return Some(Command::ChangeVolume(-delta));
    }

    if norm.starts_with("volume ") || norm.starts_with("colocar volume ") || norm.starts_with("definir volume ") {
        if let Some(val) = parse_pt_number(norm) {
            return Some(Command::SetVolume(val.clamp(0, 100) as u8));
        }
    }

    None
}

fn match_media_command(norm: &str) -> Option<MediaAction> {
    if matches!(
        norm,
        "pausar"
            | "pause"
            | "pausar musica"
            | "continuar musica"
            | "tocar musica"
            | "play"
            | "play pause"
    ) {
        return Some(MediaAction::PlayPause);
    }
    if matches!(
        norm,
        "proxima musica" | "proxima" | "pular musica" | "avancar musica"
    ) {
        return Some(MediaAction::Next);
    }
    if matches!(
        norm,
        "musica anterior" | "voltar musica" | "anterior"
    ) {
        return Some(MediaAction::Previous);
    }
    if matches!(norm, "parar musica" | "stop musica") {
        return Some(MediaAction::Stop);
    }
    None
}

fn match_window_command(norm: &str) -> Option<WindowAction> {
    if matches!(norm, "minimizar" | "minimizar janela" | "minimiza janela") {
        return Some(WindowAction::Minimize);
    }
    if matches!(norm, "maximizar" | "maximizar janela" | "maximiza janela") {
        return Some(WindowAction::Maximize);
    }
    if matches!(norm, "restaurar janela" | "restaurar") {
        return Some(WindowAction::Restore);
    }
    if matches!(norm, "trocar janela" | "proxima janela") {
        return Some(WindowAction::SwitchNext);
    }
    None
}

fn best_fuzzy_match<'a, I>(query: &str, candidates: I, threshold: f64) -> Option<String>
where
    I: Iterator<Item = &'a String>,
{
    let q = normalize_pt(query);
    if q.is_empty() {
        return None;
    }

    let mut best: Option<(String, f64)> = None;
    for raw_cand in candidates {
        let cand_norm = normalize_pt(raw_cand);
        if cand_norm == q {
            return Some(raw_cand.clone());
        }
        let score = if cand_norm.contains(&q) && q.len() >= 3 {
            0.93
        } else {
            jaro_winkler(&q, &cand_norm)
        };
        if score >= threshold && best.as_ref().is_none_or(|(_, b)| score > *b) {
            best = Some((raw_cand.clone(), score));
        }
    }
    best.map(|(k, _)| k)
}

pub fn match_app(
    query: &str,
    config: &AppConfig,
    start_menu: &StartMenuIndex,
) -> Option<(String, String)> {
    if let Some(key) = best_fuzzy_match(query, config.apps.keys(), 0.84) {
        if let Some(target) = config.apps.get(&key) {
            return Some((key, target.clone()));
        }
    }
    if let Some(key) = best_fuzzy_match(query, start_menu.keys(), 0.86) {
        if let Some(path) = start_menu.get(&key) {
            return Some((key, path.to_string_lossy().to_string()));
        }
    }
    None
}

pub fn match_site(query: &str, config: &AppConfig) -> Option<(String, String)> {
    let key = best_fuzzy_match(query, config.sites.keys(), 0.84)?;
    config.sites.get(&key).map(|url| (key, url.clone()))
}

pub fn match_shortcut(query: &str, config: &AppConfig) -> Option<(String, Vec<String>)> {
    let key = best_fuzzy_match(query, config.shortcuts.keys(), 0.86)?;
    config.shortcuts.get(&key).map(|keys| (key, keys.clone()))
}

pub fn match_script(query: &str, config: &AppConfig) -> Option<(String, PathBuf)> {
    let key = best_fuzzy_match(query, config.scripts.keys(), 0.86)?;
    config
        .scripts
        .get(&key)
        .map(|p| (key, PathBuf::from(p)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalizes_pt_br_and_parses_numbers() {
        assert_eq!(normalize_pt("Ação, Atenção!"), "acao atencao");
        assert_eq!(parse_pt_number("volume quarenta e cinco"), Some(45));
        assert_eq!(parse_pt_number("volume 80"), Some(80));
    }

    #[test]
    fn routes_local_commands_and_questions() {
        let mut cfg = AppConfig::default();
        cfg.scripts
            .insert("otimizar rede".into(), "E:\\projetos\\executar-otimizar-rede.bat".into());
        let idx = StartMenuIndex::default();
        let steam = SteamLibraryIndex::default();

        assert_eq!(
            route_transcript("abrir calculadora", &cfg, &idx, &steam, false),
            Command::OpenApp {
                name: "calculadora".into(),
                target: "calc.exe".into(),
            }
        );
        assert_eq!(
            route_transcript("volume quarenta", &cfg, &idx, &steam, false),
            Command::SetVolume(40)
        );
        assert_eq!(
            route_transcript("digitar Olá, mundo!", &cfg, &idx, &steam, false),
            Command::DictateText("Olá, mundo!".into())
        );
        assert_eq!(
            route_transcript("rodar script otimizar rede", &cfg, &idx, &steam, false),
            Command::RunScript {
                name: "otimizar rede".into(),
                path: PathBuf::from("E:\\projetos\\executar-otimizar-rede.bat"),
            }
        );
        assert_eq!(
            route_transcript("Qual é a capital do Brasil?", &cfg, &idx, &steam, false),
            Command::AskGemini("Qual é a capital do Brasil?".into())
        );
    }

    #[test]
    fn confirmation_routing_respects_pending_state() {
        let cfg = AppConfig::default();
        let idx = StartMenuIndex::default();
        let steam = SteamLibraryIndex::default();

        assert_eq!(
            route_transcript("confirmar", &cfg, &idx, &steam, true),
            Command::ConfirmPending
        );
        assert_eq!(
            route_transcript("cancelar", &cfg, &idx, &steam, true),
            Command::CancelPending
        );
        assert_eq!(
            route_transcript("desligar computador", &cfg, &idx, &steam, false),
            Command::SystemPower(PowerAction::Shutdown)
        );
    }

    #[test]
    fn handles_pt_br_conjugations_chained_articles_politeness_and_steam_games() {
        let cfg = AppConfig::default();
        let mut entries = std::collections::BTreeMap::new();
        entries.insert("steam".into(), PathBuf::from("C:\\Steam\\Steam.lnk"));
        let idx = StartMenuIndex::from_entries(entries);
        let steam = SteamLibraryIndex::from_games(vec![crate::steam::build_steam_game(
            "730".into(),
            "Counter-Strike 2".into(),
        )]);

        for phrase in ["abra a steam", "abrir a steam", "pode abrir a steam"] {
            assert_eq!(
                route_transcript(phrase, &cfg, &idx, &steam, false),
                Command::OpenApp {
                    name: "steam".into(),
                    target: "C:\\Steam\\Steam.lnk".into(),
                },
                "falhou para '{phrase}'"
            );
        }

        for phrase in [
            "abrir cs2",
            "jogar counter strike",
            "abrir o jogo counter strike 2",
        ] {
            assert_eq!(
                route_transcript(phrase, &cfg, &idx, &steam, false),
                Command::OpenSteamGame {
                    name: "Counter-Strike 2".into(),
                    app_id: "730".into(),
                },
                "falhou para '{phrase}'"
            );
        }

        assert_eq!(
            route_transcript("Aabro o bloco de notas.", &cfg, &idx, &steam, false),
            Command::OpenApp {
                name: "bloco de notas".into(),
                target: "notepad.exe".into(),
            }
        );

        assert_eq!(
            route_transcript("abrir o site youtube", &cfg, &idx, &steam, false),
            Command::OpenSite {
                name: "youtube".into(),
                url: "https://www.youtube.com".into(),
            }
        );

        assert_eq!(
            route_transcript("pode abrir o aplicativo calculadora", &cfg, &idx, &steam, false),
            Command::OpenApp {
                name: "calculadora".into(),
                target: "calc.exe".into(),
            }
        );

        assert_eq!(
            route_transcript("abrir navegador", &cfg, &idx, &steam, false),
            Command::OpenApp {
                name: "navegador".into(),
                target: cfg.apps["navegador"].clone(),
            }
        );
        assert!(cfg.apps["navegador"].to_ascii_lowercase().contains("chrome"));

        assert_eq!(
            route_transcript("abrir o site da steam", &cfg, &idx, &steam, false),
            Command::AskGemini("abrir o site da steam".into())
        );

        assert_eq!(
            route_transcript("abrir twitch", &cfg, &idx, &steam, false),
            Command::AskGemini("abrir twitch".into())
        );
    }
}
