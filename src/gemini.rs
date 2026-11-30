use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use thiserror::Error;

use crate::config::{AppConfig, StartMenuIndex};
use crate::router::{
    match_app, match_script, match_shortcut, match_site, Command, MediaAction, PowerAction,
    WindowAction,
};
use crate::steam::SteamLibraryIndex;

const DEFAULT_BASE_URL: &str = "https://generativelanguage.googleapis.com";

#[derive(Debug, Error)]
pub enum GeminiError {
    #[error("Chave da API Gemini não configurada. Abra Configurações na bandeja para adicioná-la.")]
    MissingApiKey,
    #[error("Chave da API Gemini inválida ou sem permissão (HTTP {0}).")]
    Unauthorized(u16),
    #[error("Limite de requisições da API Gemini atingido (HTTP 429). Tente novamente em instantes.")]
    RateLimited,
    #[error("API Gemini temporariamente sobrecarregada (HTTP {0}). Tente novamente em alguns segundos.")]
    ServiceUnavailable(u16),
    #[error("Sem conexão ou timeout ao consultar a API Gemini: {0}")]
    Network(String),
    #[error("Erro na resposta da API Gemini: {0}")]
    Api(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GeminiOutcome {
    ToolCommand(Command),
    Answer(String),
}

#[derive(Debug, Serialize)]
struct CreateInteractionRequest<'a> {
    model: &'a str,
    input: &'a str,
    system_instruction: String,
    store: bool,
    tools: Vec<Value>,
}

#[derive(Debug, Deserialize)]
struct InteractionResponse {
    #[serde(default)]
    steps: Vec<Value>,
}

pub struct GeminiClient {
    agent: ureq::Agent,
    base_url: String,
}

impl GeminiClient {
    pub fn new(timeout_ms: u64, base_url: Option<&str>) -> Self {
        let agent = ureq::AgentBuilder::new()
            .timeout(Duration::from_millis(timeout_ms.max(1000)))
            .build();
        let base = base_url
            .map(|s| s.trim_end_matches('/').to_string())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| DEFAULT_BASE_URL.to_string());
        Self {
            agent,
            base_url: base,
        }
    }

    pub fn ask(
        &self,
        api_key: Option<&str>,
        user_text: &str,
        config: &AppConfig,
        start_menu: &StartMenuIndex,
        steam_library: &SteamLibraryIndex,
    ) -> Result<GeminiOutcome, GeminiError> {
        let key = api_key
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or(GeminiError::MissingApiKey)?;

        let url = format!("{}/v1/interactions", self.base_url);
        let sys_instr = build_system_instruction(config, steam_library);
        let tools = build_safe_tools();

        let fallback_model = if config.gemini.model == "gemini-3.5-flash-lite" {
            "gemini-4-hydrogen"
        } else {
            "gemini-3.5-flash-lite"
        };

        let attempts = [
            (config.gemini.model.as_str(), Duration::from_millis(300)),
            (config.gemini.model.as_str(), Duration::from_millis(0)),
            (fallback_model, Duration::from_millis(0)),
        ];

        let mut last_err = None;
        for (idx, (model, backoff)) in attempts.iter().enumerate() {
            if idx == 2 {
                crate::logging::warn(&format!(
                    "Modelo '{}' indisponível; tentando fallback automático para '{model}'.",
                    config.gemini.model
                ));
            }
            let payload = CreateInteractionRequest {
                model,
                input: user_text,
                system_instruction: sys_instr.clone(),
                store: false,
                tools: tools.clone(),
            };

            let resp = self
                .agent
                .post(&url)
                .set("x-goog-api-key", key)
                .set("Content-Type", "application/json")
                .send_json(
                    serde_json::to_value(&payload).map_err(|e| GeminiError::Api(e.to_string()))?,
                );

            match resp {
                Ok(r) => {
                    let body_value: Value = r
                        .into_json()
                        .map_err(|e| GeminiError::Api(format!("JSON inválido: {e}")))?;
                    return parse_interaction_response(&body_value, config, start_menu, steam_library);
                }
                Err(ureq::Error::Status(code, r)) => {
                    let err_txt = r.into_string().unwrap_or_default();
                    match code {
                        401 | 403 => return Err(GeminiError::Unauthorized(code)),
                        429 => return Err(GeminiError::RateLimited),
                        500 | 502 | 503 | 504 => {
                            crate::logging::warn(&format!(
                                "Gemini HTTP {code} no modelo '{model}' (tentativa {}): {err_txt}",
                                idx + 1
                            ));
                            last_err = Some(GeminiError::ServiceUnavailable(code));
                            if !backoff.is_zero() {
                                std::thread::sleep(*backoff);
                            }
                        }
                        _ => return Err(GeminiError::Api(format!("HTTP {code}: {err_txt}"))),
                    }
                }
                Err(ureq::Error::Transport(t)) => {
                    return Err(GeminiError::Network(t.to_string()));
                }
            }
        }

        Err(last_err.unwrap_or(GeminiError::ServiceUnavailable(503)))
    }
}

fn build_system_instruction(config: &AppConfig, steam_library: &SteamLibraryIndex) -> String {
    let apps: Vec<&str> = config.apps.keys().map(String::as_str).collect();
    let sites: Vec<&str> = config.sites.keys().map(String::as_str).collect();
    let scripts: Vec<&str> = config.scripts.keys().map(String::as_str).collect();
    let shortcuts: Vec<&str> = config.shortcuts.keys().map(String::as_str).collect();
    let steam_games: Vec<String> = steam_library
        .games()
        .iter()
        .take(30)
        .map(|g| format!("{} ({})", g.name, g.app_id))
        .collect();

    format!(
        "Você é o assistente de voz VoxChannel no Windows 11. \
         Responda sempre em português do Brasil, de forma direta e concisa (ideal para leitura rápida em overlay). \
         Só chame funções se o usuário pedir claramente uma ação no computador. \
         Quando o usuário pedir para abrir qualquer site ou página web que NÃO esteja na lista de Sites abaixo \
         (ex.: Twitch, GitHub, Reddit, Gmail, Mercado Livre, Steam web, etc.), chame a função `open_site` \
         passando `name` e a `url` oficial completa iniciando com `https://`. \
         Quando o usuário pedir para abrir ou jogar algum jogo da Steam (mesmo por apelido), chame `open_steam_game`. \
         Nunca invente caminhos de scripts fora do catálogo. \
         Apps cadastrados: [{}]. Sites cadastrados: [{}]. Jogos da Steam instalados: [{}]. Atalhos: [{}]. Scripts pré-cadastrados: [{}].",
        apps.join(", "),
        sites.join(", "),
        steam_games.join(", "),
        shortcuts.join(", "),
        scripts.join(", ")
    )
}

fn build_safe_tools() -> Vec<Value> {
    vec![
        json!({
            "type": "function",
            "name": "open_app",
            "description": "Abre um aplicativo cadastrado ou do Menu Iniciar.",
            "parameters": {
                "type": "object",
                "properties": {
                    "name": { "type": "string", "description": "Nome do aplicativo" }
                },
                "required": ["name"]
            }
        }),
        json!({
            "type": "function",
            "name": "open_site",
            "description": "Abre um site cadastrado no catálogo ou qualquer site/URL oficial da web no navegador Google Chrome.",
            "parameters": {
                "type": "object",
                "properties": {
                    "name": { "type": "string", "description": "Nome ou apelido do site" },
                    "url": { "type": "string", "description": "URL oficial completa (https://...) quando o site não estiver cadastrado no JSON" }
                },
                "required": ["name"]
            }
        }),
        json!({
            "type": "function",
            "name": "open_steam_game",
            "description": "Abre um jogo instalado na biblioteca Steam do usuário via protocolo steam://rungameid/.",
            "parameters": {
                "type": "object",
                "properties": {
                    "name": { "type": "string", "description": "Nome ou apelido do jogo instalado na Steam" },
                    "app_id": { "type": "string", "description": "AppID numérico do jogo na Steam, se conhecido" }
                }
            }
        }),
        json!({
            "type": "function",
            "name": "set_volume",
            "description": "Define o volume mestre do Windows (0 a 100) ou muta/desmuta.",
            "parameters": {
                "type": "object",
                "properties": {
                    "level": { "type": "integer", "description": "Percentual de 0 a 100" },
                    "mute": { "type": "boolean", "description": "true para mutar, false para desmutar" }
                }
            }
        }),
        json!({
            "type": "function",
            "name": "media_control",
            "description": "Controla reprodução de mídia.",
            "parameters": {
                "type": "object",
                "properties": {
                    "action": { "type": "string", "enum": ["play_pause", "next", "previous", "stop"] }
                },
                "required": ["action"]
            }
        }),
        json!({
            "type": "function",
            "name": "window_control",
            "description": "Controla a janela ativa.",
            "parameters": {
                "type": "object",
                "properties": {
                    "action": { "type": "string", "enum": ["minimize", "maximize", "restore", "switch_next"] }
                },
                "required": ["action"]
            }
        }),
        json!({
            "type": "function",
            "name": "send_shortcut",
            "description": "Dispara um atalho pré-cadastrado na janela ativa.",
            "parameters": {
                "type": "object",
                "properties": {
                    "name": { "type": "string", "description": "Nome do atalho cadastrado" }
                },
                "required": ["name"]
            }
        }),
        json!({
            "type": "function",
            "name": "run_script",
            "description": "Executa um script pré-cadastrado pelo apelido exato no catálogo.",
            "parameters": {
                "type": "object",
                "properties": {
                    "name": { "type": "string", "description": "Apelido do script no catálogo" }
                },
                "required": ["name"]
            }
        }),
        json!({
            "type": "function",
            "name": "close_app",
            "description": "Solicita o fechamento de um aplicativo (sempre exigirá confirmação do usuário).",
            "parameters": {
                "type": "object",
                "properties": {
                    "name": { "type": "string", "description": "Nome do aplicativo/janela" }
                },
                "required": ["name"]
            }
        }),
        json!({
            "type": "function",
            "name": "system_power",
            "description": "Solicita desligar, reiniciar ou suspender (sempre exigirá confirmação).",
            "parameters": {
                "type": "object",
                "properties": {
                    "action": { "type": "string", "enum": ["shutdown", "restart", "suspend"] }
                },
                "required": ["action"]
            }
        }),
    ]
}

pub fn parse_interaction_response(
    raw: &Value,
    config: &AppConfig,
    start_menu: &StartMenuIndex,
    steam_library: &SteamLibraryIndex,
) -> Result<GeminiOutcome, GeminiError> {
    let parsed: InteractionResponse =
        serde_json::from_value(raw.clone()).map_err(|e| GeminiError::Api(e.to_string()))?;

    // Verifica primeiro se o modelo retornou uma chamada de função do catálogo seguro
    for step in &parsed.steps {
        if step.get("type").and_then(Value::as_str) == Some("function_call") {
            let name = step.get("name").and_then(Value::as_str).unwrap_or("");
            let args = step.get("arguments").unwrap_or(&Value::Null);
            let cmd = validate_function_call(name, args, config, start_menu, steam_library)?;
            return Ok(GeminiOutcome::ToolCommand(cmd));
        }
    }

    // Caso contrário, extrai o texto do último step `model_output`
    let mut answer_parts = Vec::new();
    for step in parsed.steps.iter().rev() {
        if step.get("type").and_then(Value::as_str) == Some("model_output") {
            if let Some(contents) = step.get("content").and_then(Value::as_array) {
                for item in contents {
                    if item.get("type").and_then(Value::as_str) == Some("text") {
                        if let Some(txt) = item.get("text").and_then(Value::as_str) {
                            let trimmed = txt.trim();
                            if !trimmed.is_empty() {
                                answer_parts.push(trimmed.to_string());
                            }
                        }
                    }
                }
            }
            if !answer_parts.is_empty() {
                break;
            }
        }
    }

    if answer_parts.is_empty() {
        Err(GeminiError::Api(
            "Resposta do Gemini sem texto ou comando reconhecido.".into(),
        ))
    } else {
        Ok(GeminiOutcome::Answer(answer_parts.join("\n")))
    }
}

fn validate_function_call(
    name: &str,
    args: &Value,
    config: &AppConfig,
    start_menu: &StartMenuIndex,
    steam_library: &SteamLibraryIndex,
) -> Result<Command, GeminiError> {
    match name {
        "open_app" => {
            let q = args.get("name").and_then(Value::as_str).unwrap_or("");
            let (app_name, target) = match_app(q, config, start_menu).ok_or_else(|| {
                GeminiError::Api(format!("Aplicativo '{q}' não encontrado no catálogo."))
            })?;
            Ok(Command::OpenApp {
                name: app_name,
                target,
            })
        }
        "open_steam_game" => {
            let q_id = args
                .get("app_id")
                .and_then(Value::as_str)
                .map(str::trim)
                .unwrap_or("");
            let q_name = args
                .get("name")
                .and_then(Value::as_str)
                .map(str::trim)
                .unwrap_or("");

            if !q_id.is_empty() {
                if !q_id.chars().all(|c| c.is_ascii_digit()) {
                    return Err(GeminiError::Api(format!(
                        "AppID da Steam inválido: '{q_id}'."
                    )));
                }
                if let Some(game) = steam_library.find_by_app_id(q_id) {
                    return Ok(Command::OpenSteamGame {
                        name: game.name.clone(),
                        app_id: game.app_id.clone(),
                    });
                }
            }

            if !q_name.is_empty() {
                if let Some(game) = steam_library.find_game(q_name) {
                    return Ok(Command::OpenSteamGame {
                        name: game.name.clone(),
                        app_id: game.app_id.clone(),
                    });
                }
            }

            if !q_id.is_empty() && !q_name.is_empty() {
                return Ok(Command::OpenSteamGame {
                    name: q_name.to_string(),
                    app_id: q_id.to_string(),
                });
            }

            Err(GeminiError::Api(format!(
                "Jogo da Steam '{q_name}' não encontrado na biblioteca."
            )))
        }
        "open_site" => {
            let q = args.get("name").and_then(Value::as_str).unwrap_or("").trim();
            if let Some((site_name, url)) = match_site(q, config) {
                return Ok(Command::OpenSite {
                    name: site_name,
                    url,
                });
            }
            let raw_url = args
                .get("url")
                .and_then(Value::as_str)
                .map(str::trim)
                .unwrap_or("");
            if crate::executor::is_safe_http_url(raw_url) {
                let display_name = if q.is_empty() { raw_url } else { q };
                return Ok(Command::OpenSite {
                    name: display_name.to_string(),
                    url: raw_url.to_string(),
                });
            }
            Err(GeminiError::Api(format!(
                "Site '{q}' não cadastrado e URL inválida ou ausente."
            )))
        }
        "set_volume" => {
            if let Some(mute) = args.get("mute").and_then(Value::as_bool) {
                return Ok(Command::ToggleMute(Some(mute)));
            }
            let level = args
                .get("level")
                .and_then(Value::as_i64)
                .ok_or_else(|| GeminiError::Api("Parâmetro de volume ausente.".into()))?;
            Ok(Command::SetVolume(level.clamp(0, 100) as u8))
        }
        "media_control" => {
            let action = match args.get("action").and_then(Value::as_str) {
                Some("play_pause") => MediaAction::PlayPause,
                Some("next") => MediaAction::Next,
                Some("previous") => MediaAction::Previous,
                Some("stop") => MediaAction::Stop,
                other => {
                    return Err(GeminiError::Api(format!(
                        "Ação de mídia inválida: {other:?}"
                    )))
                }
            };
            Ok(Command::Media(action))
        }
        "window_control" => {
            let action = match args.get("action").and_then(Value::as_str) {
                Some("minimize") => WindowAction::Minimize,
                Some("maximize") => WindowAction::Maximize,
                Some("restore") => WindowAction::Restore,
                Some("switch_next") => WindowAction::SwitchNext,
                other => {
                    return Err(GeminiError::Api(format!(
                        "Ação de janela inválida: {other:?}"
                    )))
                }
            };
            Ok(Command::Window(action))
        }
        "send_shortcut" => {
            let q = args.get("name").and_then(Value::as_str).unwrap_or("");
            let (sc_name, keys) = match_shortcut(q, config).ok_or_else(|| {
                GeminiError::Api(format!("Atalho '{q}' não cadastrado."))
            })?;
            Ok(Command::SendShortcut {
                name: sc_name,
                keys,
            })
        }
        "run_script" => {
            let q = args.get("name").and_then(Value::as_str).unwrap_or("");
            let (sc_name, path) = match_script(q, config).ok_or_else(|| {
                GeminiError::Api(format!(
                    "Script '{q}' recusado por segurança (não está pré-cadastrado)."
                ))
            })?;
            Ok(Command::RunScript {
                name: sc_name,
                path,
            })
        }
        "close_app" => {
            let q = args.get("name").and_then(Value::as_str).unwrap_or("").trim();
            if q.is_empty() {
                return Err(GeminiError::Api("Nome do app a fechar vazio.".into()));
            }
            Ok(Command::CloseApp {
                query: q.to_string(),
            })
        }
        "system_power" => {
            let p = match args.get("action").and_then(Value::as_str) {
                Some("shutdown") => PowerAction::Shutdown,
                Some("restart") => PowerAction::Restart,
                Some("suspend") => PowerAction::Suspend,
                other => {
                    return Err(GeminiError::Api(format!(
                        "Ação de energia inválida: {other:?}"
                    )))
                }
            };
            Ok(Command::SystemPower(p))
        }
        other => Err(GeminiError::Api(format!(
            "Função não permitida pelo catálogo seguro: {other}"
        ))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read, Write};
    use std::net::{Shutdown, TcpListener};
    use std::thread;

    fn spawn_mock_server(status: &str, response_body: String) -> (String, thread::JoinHandle<String>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let status = status.to_string();
        let handle = thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut req_buf = Vec::new();
            let mut tmp = [0u8; 2048];
            let mut header_end = None;
            let mut content_len = 0usize;

            loop {
                let n = stream.read(&mut tmp).unwrap_or(0);
                if n == 0 {
                    break;
                }
                req_buf.extend_from_slice(&tmp[..n]);
                if header_end.is_none() {
                    if let Some(pos) = req_buf.windows(4).position(|w| w == b"\r\n\r\n") {
                        let hend = pos + 4;
                        header_end = Some(hend);
                        let hdr_str = String::from_utf8_lossy(&req_buf[..hend]);
                        for line in hdr_str.lines() {
                            if let Some((k, v)) = line.split_once(':') {
                                if k.trim().eq_ignore_ascii_case("content-length") {
                                    content_len = v.trim().parse().unwrap_or(0);
                                }
                            }
                        }
                    }
                }
                if let Some(hend) = header_end {
                    if req_buf.len() >= hend + content_len {
                        break;
                    }
                }
            }

            let req_text = String::from_utf8_lossy(&req_buf).to_string();
            let reply = format!(
                "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                response_body.len(),
                response_body
            );
            let _ = stream.write_all(reply.as_bytes());
            let _ = stream.flush();
            let _ = stream.shutdown(Shutdown::Write);
            req_text
        });
        (format!("http://{addr}"), handle)
    }

    #[test]
    fn gemini_v1_request_format_and_model_output_parsing() {
        let mock_json = json!({
            "id": "int_123",
            "status": "completed",
            "steps": [
                {
                    "type": "model_output",
                    "content": [
                        { "type": "text", "text": "Brasília é a capital do Brasil." }
                    ]
                }
            ]
        })
        .to_string();

        let (url, handle) = spawn_mock_server("200 OK", mock_json);
        let client = GeminiClient::new(3000, Some(&url));
        let cfg = AppConfig::default();
        let idx = StartMenuIndex::default();
        let steam = SteamLibraryIndex::default();

        let outcome = client
            .ask(
                Some("test-api-key"),
                "Qual a capital do Brasil?",
                &cfg,
                &idx,
                &steam,
            )
            .expect("gemini ask");

        let raw_req = handle.join().unwrap();
        let lower_req = raw_req.to_ascii_lowercase();
        assert!(raw_req.starts_with("POST /v1/interactions HTTP/1.1"));
        assert!(lower_req.contains("x-goog-api-key: test-api-key"));
        assert!(raw_req.contains("\"store\":false"));
        assert!(raw_req.contains("\"model\":\"gemini-4-hydrogen\""));

        assert_eq!(
            outcome,
            GeminiOutcome::Answer("Brasília é a capital do Brasil.".into())
        );
    }

    #[test]
    fn gemini_rejects_unregistered_script_function_call() {
        let mock_json = json!({
            "id": "int_456",
            "status": "completed",
            "steps": [
                {
                    "type": "function_call",
                    "id": "call_1",
                    "name": "run_script",
                    "arguments": { "name": "formatar disco" }
                }
            ]
        })
        .to_string();

        let (url, _handle) = spawn_mock_server("200 OK", mock_json);
        let client = GeminiClient::new(3000, Some(&url));
        let cfg = AppConfig::default();
        let idx = StartMenuIndex::default();
        let steam = SteamLibraryIndex::default();

        let err = client
            .ask(Some("test-key"), "rode algo perigoso", &cfg, &idx, &steam)
            .unwrap_err();
        assert!(err.to_string().contains("não está pré-cadastrado"));
    }

    #[test]
    fn gemini_handles_429_and_missing_key() {
        let cfg = AppConfig::default();
        let idx = StartMenuIndex::default();
        let steam = SteamLibraryIndex::default();
        let client = GeminiClient::new(2000, Some("http://127.0.0.1:9"));

        assert!(matches!(
            client.ask(None, "oi", &cfg, &idx, &steam),
            Err(GeminiError::MissingApiKey)
        ));

        let (url, _h) = spawn_mock_server("429 Too Many Requests", "{\"error\":\"rate\"}".into());
        let client2 = GeminiClient::new(2000, Some(&url));
        assert!(matches!(
            client2.ask(Some("k"), "oi", &cfg, &idx, &steam),
            Err(GeminiError::RateLimited)
        ));
    }

    #[test]
    fn gemini_retries_503_and_falls_back_to_flash_lite() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let ok_body = json!({
            "id": "int_fb",
            "status": "completed",
            "steps": [{
                "type": "model_output",
                "content": [{ "type": "text", "text": "Fallback OK" }]
            }]
        })
        .to_string();

        let handle = thread::spawn(move || {
            let mut models_seen = Vec::new();
            for i in 0..3 {
                let (mut stream, _) = listener.accept().unwrap();
                let mut req_buf = Vec::new();
                let mut tmp = [0u8; 2048];
                let mut header_end = None;
                let mut content_len = 0usize;
                loop {
                    let n = stream.read(&mut tmp).unwrap_or(0);
                    if n == 0 {
                        break;
                    }
                    req_buf.extend_from_slice(&tmp[..n]);
                    if header_end.is_none() {
                        if let Some(pos) = req_buf.windows(4).position(|w| w == b"\r\n\r\n") {
                            let hend = pos + 4;
                            header_end = Some(hend);
                            let hdr_str = String::from_utf8_lossy(&req_buf[..hend]);
                            for line in hdr_str.lines() {
                                if let Some((k, v)) = line.split_once(':') {
                                    if k.trim().eq_ignore_ascii_case("content-length") {
                                        content_len = v.trim().parse().unwrap_or(0);
                                    }
                                }
                            }
                        }
                    }
                    if let Some(hend) = header_end {
                        if req_buf.len() >= hend + content_len {
                            break;
                        }
                    }
                }
                let req_text = String::from_utf8_lossy(&req_buf).to_string();
                models_seen.push(req_text);

                let (status, body) = if i < 2 {
                    ("503 Service Unavailable", "{\"error\":\"overloaded\"}".to_string())
                } else {
                    ("200 OK", ok_body.clone())
                };
                let reply = format!(
                    "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    body.len(),
                    body
                );
                let _ = stream.write_all(reply.as_bytes());
                let _ = stream.flush();
                let _ = stream.shutdown(Shutdown::Write);
            }
            models_seen
        });

        let client = GeminiClient::new(3000, Some(&format!("http://{addr}")));
        let cfg = AppConfig::default();
        let idx = StartMenuIndex::default();
        let steam = SteamLibraryIndex::default();

        let out = client
            .ask(Some("test-key"), "teste 503", &cfg, &idx, &steam)
            .unwrap();
        assert_eq!(out, GeminiOutcome::Answer("Fallback OK".into()));

        let reqs = handle.join().unwrap();
        assert_eq!(reqs.len(), 3);
        assert!(reqs[0].contains("\"model\":\"gemini-4-hydrogen\""));
        assert!(reqs[1].contains("\"model\":\"gemini-4-hydrogen\""));
        assert!(reqs[2].contains("\"model\":\"gemini-3.5-flash-lite\""));
    }

    #[test]
    fn gemini_opens_unregistered_site_with_safe_url_and_blocks_unsafe_url() {
        let ok_json = json!({
            "id": "int_site_1",
            "status": "completed",
            "steps": [{
                "type": "function_call",
                "id": "call_site_1",
                "name": "open_site",
                "arguments": { "name": "Twitch", "url": "https://www.twitch.tv" }
            }]
        })
        .to_string();

        let (url, _h) = spawn_mock_server("200 OK", ok_json);
        let client = GeminiClient::new(3000, Some(&url));
        let cfg = AppConfig::default();
        let idx = StartMenuIndex::default();
        let steam = SteamLibraryIndex::default();

        let outcome = client
            .ask(Some("test-key"), "abrir twitch", &cfg, &idx, &steam)
            .unwrap();
        assert_eq!(
            outcome,
            GeminiOutcome::ToolCommand(Command::OpenSite {
                name: "Twitch".into(),
                url: "https://www.twitch.tv".into(),
            })
        );

        let bad_json = json!({
            "id": "int_site_2",
            "status": "completed",
            "steps": [{
                "type": "function_call",
                "id": "call_site_2",
                "name": "open_site",
                "arguments": { "name": "Local", "url": "file:///C:/Windows/win.ini" }
            }]
        })
        .to_string();

        let (url2, _h2) = spawn_mock_server("200 OK", bad_json);
        let client2 = GeminiClient::new(3000, Some(&url2));
        let err = client2
            .ask(Some("test-key"), "abrir arquivo local", &cfg, &idx, &steam)
            .unwrap_err();
        assert!(err.to_string().contains("URL inválida"));
    }

    #[test]
    fn gemini_opens_steam_game_and_rejects_invalid_app_id() {
        let steam = SteamLibraryIndex::from_games(vec![crate::steam::build_steam_game(
            "730".into(),
            "Counter-Strike 2".into(),
        )]);
        let cfg = AppConfig::default();
        let idx = StartMenuIndex::default();

        let ok_json = json!({
            "id": "int_steam_1",
            "status": "completed",
            "steps": [{
                "type": "function_call",
                "id": "call_steam_1",
                "name": "open_steam_game",
                "arguments": { "name": "cs2" }
            }]
        })
        .to_string();
        let (url, _h) = spawn_mock_server("200 OK", ok_json);
        let client = GeminiClient::new(3000, Some(&url));
        let outcome = client
            .ask(Some("test-key"), "quero jogar aquele jogo de tiro cs", &cfg, &idx, &steam)
            .unwrap();
        assert_eq!(
            outcome,
            GeminiOutcome::ToolCommand(Command::OpenSteamGame {
                name: "Counter-Strike 2".into(),
                app_id: "730".into(),
            })
        );

        let bad_json = json!({
            "id": "int_steam_2",
            "status": "completed",
            "steps": [{
                "type": "function_call",
                "id": "call_steam_2",
                "name": "open_steam_game",
                "arguments": { "name": "Fake", "app_id": "730 && calc.exe" }
            }]
        })
        .to_string();
        let (url2, _h2) = spawn_mock_server("200 OK", bad_json);
        let client2 = GeminiClient::new(3000, Some(&url2));
        let err = client2
            .ask(Some("test-key"), "abrir jogo", &cfg, &idx, &steam)
            .unwrap_err();
        assert!(err.to_string().contains("AppID da Steam inválido"));
    }
}
