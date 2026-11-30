use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{self, SyncSender};
use std::sync::Arc;
use std::thread;
use std::time::Duration;

use base64::engine::general_purpose::STANDARD as BASE64_STANDARD;
use base64::Engine;
use serde_json::{json, Value};
use windows::core::PCWSTR;
use windows::Win32::Media::Audio::{
    PlaySoundW, SND_ASYNC, SND_FLAGS, SND_MEMORY, SND_NODEFAULT,
};
use windows::Win32::Media::Speech::{ISpVoice, SpVoice, SPF_ASYNC, SPF_PURGEBEFORESPEAK};
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CoUninitialize, CLSCTX_ALL, COINIT_APARTMENTTHREADED,
};

use crate::config::AppConfig;

const DEFAULT_GEMINI_BASE_URL: &str = "https://generativelanguage.googleapis.com";
const FALLBACK_STUDIO_VOICE: &str = "Leda";
pub const WINDOWS_OFFLINE_VOICE_LABEL: &str = "Windows SAPI (Offline)";

pub const PREBUILT_STUDIO_VOICES: &[&str] = &[
    "Zephyr",
    "Puck",
    "Charon",
    "Kore",
    "Fenrir",
    "Leda",
    "Orus",
    "Aoede",
    "Callirrhoe",
    "Autonoe",
    "Enceladus",
    "Iapetus",
    "Umbriel",
    "Algieba",
    "Despina",
    "Erinome",
    "Algenib",
    "Rasalgethi",
    "Laomedeia",
    "Achernar",
    "Alnilam",
    "Schedar",
    "Gacrux",
    "Pulcherrima",
    "Achird",
    "Zubenelgenubi",
    "Vindemiatrix",
    "Sadachbia",
    "Sadaltager",
    "Sulafat",
];

pub const SETTINGS_VOICE_OPTIONS: &[&str] = &[
    "Laura",
    "Lora",
    "Leda",
    "Aoede",
    "Kore",
    "Laomedeia",
    "Zephyr",
    "Sulafat",
    "Despina",
    "Puck",
    "Charon",
    "Fenrir",
    WINDOWS_OFFLINE_VOICE_LABEL,
];

struct SpeakRequest {
    generation: u64,
    text: String,
    provider: String,
    model: String,
    voice: String,
    style: String,
    base_url: String,
    api_key: Option<String>,
}

enum TtsMsg {
    Speak(SpeakRequest),
    Stop,
}

/// Motor de síntese de voz: usa Gemini 3.8 TTS (vozes Laura/Leda/etc.) com fallback offline SAPI.
#[derive(Clone)]
pub struct TtsEngine {
    tx: SyncSender<TtsMsg>,
    generation: Arc<AtomicU64>,
}

impl Default for TtsEngine {
    fn default() -> Self {
        Self::new()
    }
}

impl TtsEngine {
    pub fn new() -> Self {
        let (tx, rx) = mpsc::sync_channel::<TtsMsg>(16);
        let generation = Arc::new(AtomicU64::new(0));
        let gen_worker = generation.clone();

        thread::Builder::new()
            .name("vox-tts".into())
            .spawn(move || unsafe {
                let com_ok = CoInitializeEx(None, COINIT_APARTMENTTHREADED).is_ok();
                let sapi_voice: Option<ISpVoice> = CoCreateInstance(&SpVoice, None, CLSCTX_ALL).ok();
                if sapi_voice.is_none() {
                    crate::logging::warn(
                        "SAPI ISpVoice indisponível neste sistema; fallback offline desativado.",
                    );
                }

                let agent = ureq::AgentBuilder::new()
                    .timeout(Duration::from_secs(12))
                    .build();
                let mut voice_cache: HashMap<String, String> = HashMap::new();
                let mut wav_cache = WavPhraseCache::new(32);
                let mut active_wav: Option<Vec<u8>> = None;

                while let Ok(msg) = rx.recv() {
                    match msg {
                        TtsMsg::Stop => {
                            stop_active_playback(&sapi_voice, &mut active_wav);
                        }
                        TtsMsg::Speak(req) => {
                            if gen_worker.load(Ordering::Acquire) != req.generation {
                                continue;
                            }
                            let clean = sanitize_for_speech(&req.text);
                            if clean.is_empty() {
                                continue;
                            }

                            let use_gemini = req.provider.eq_ignore_ascii_case("gemini")
                                && req.api_key.as_deref().is_some_and(|k| !k.trim().is_empty());

                            if use_gemini {
                                let api_key = req.api_key.as_deref().unwrap_or("");
                                let cache_key =
                                    format!("{}|{}|{}", req.model, req.voice, clean);
                                let wav_result = if let Some(cached) = wav_cache.get(&cache_key) {
                                    Ok(cached)
                                } else {
                                    let resolved_voice = resolve_gemini_voice(
                                        &agent,
                                        &req.base_url,
                                        api_key,
                                        &req.voice,
                                        &mut voice_cache,
                                    );
                                    synthesize_gemini_tts_wav(
                                        &agent,
                                        &req.base_url,
                                        api_key,
                                        &req.model,
                                        &resolved_voice,
                                        &req.style,
                                        &clean,
                                    )
                                };

                                // Descarta áudio se o usuário iniciou outra ação enquanto aguardava a rede
                                if gen_worker.load(Ordering::Acquire) != req.generation {
                                    continue;
                                }

                                match wav_result {
                                    Ok(wav) => {
                                        if clean.chars().count() <= 80 {
                                            wav_cache.insert(cache_key, wav.clone());
                                        }
                                        play_wav_owned(&sapi_voice, &mut active_wav, wav);
                                        continue;
                                    }
                                    Err(e) => {
                                        crate::logging::warn(&format!(
                                            "Gemini TTS indisponível ({e}); usando fallback Windows SAPI."
                                        ));
                                    }
                                }
                            }

                            if gen_worker.load(Ordering::Acquire) == req.generation {
                                stop_active_playback(&sapi_voice, &mut active_wav);
                                speak_sapi(&sapi_voice, &clean);
                            }
                        }
                    }
                }

                stop_active_playback(&sapi_voice, &mut active_wav);
                if com_ok {
                    CoUninitialize();
                }
            })
            .expect("spawn vox-tts thread");

        Self { tx, generation }
    }

    pub fn speak_with_config(&self, text: &str, cfg: &AppConfig, api_key: Option<String>) {
        let gen_id = self.generation.fetch_add(1, Ordering::AcqRel) + 1;
        let base_url = cfg
            .gemini
            .base_url
            .as_deref()
            .map(|s| s.trim_end_matches('/').to_string())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| DEFAULT_GEMINI_BASE_URL.to_string());

        let _ = self.tx.try_send(TtsMsg::Speak(SpeakRequest {
            generation: gen_id,
            text: text.to_string(),
            provider: cfg.tts.provider.clone(),
            model: cfg.tts.model.clone(),
            voice: cfg.tts.voice.clone(),
            style: cfg.tts.style.clone(),
            base_url,
            api_key,
        }));
    }

    pub fn speak(&self, text: &str) {
        let gen_id = self.generation.fetch_add(1, Ordering::AcqRel) + 1;
        let _ = self.tx.try_send(TtsMsg::Speak(SpeakRequest {
            generation: gen_id,
            text: text.to_string(),
            provider: "windows".to_string(),
            model: String::new(),
            voice: String::new(),
            style: String::new(),
            base_url: DEFAULT_GEMINI_BASE_URL.to_string(),
            api_key: None,
        }));
    }

    pub fn stop(&self) {
        self.generation.fetch_add(1, Ordering::AcqRel);
        let _ = self.tx.try_send(TtsMsg::Stop);
    }
}

struct WavPhraseCache {
    cap: usize,
    order: VecDeque<String>,
    map: HashMap<String, Vec<u8>>,
}

impl WavPhraseCache {
    fn new(cap: usize) -> Self {
        Self {
            cap: cap.max(1),
            order: VecDeque::new(),
            map: HashMap::new(),
        }
    }

    fn get(&self, key: &str) -> Option<Vec<u8>> {
        self.map.get(key).cloned()
    }

    fn insert(&mut self, key: String, wav: Vec<u8>) {
        use std::collections::hash_map::Entry;
        match self.map.entry(key) {
            Entry::Occupied(mut e) => {
                e.insert(wav);
            }
            Entry::Vacant(e) => {
                let k = e.key().clone();
                e.insert(wav);
                if self.order.len() >= self.cap {
                    if let Some(old) = self.order.pop_front() {
                        self.map.remove(&old);
                    }
                }
                self.order.push_back(k);
            }
        }
    }
}

unsafe fn stop_active_playback(sapi_voice: &Option<ISpVoice>, active_wav: &mut Option<Vec<u8>>) {
    let _ = PlaySoundW(PCWSTR::null(), None, SND_FLAGS(0));
    *active_wav = None;
    if let Some(v) = sapi_voice {
        let empty = [0u16];
        let _ = v.Speak(
            PCWSTR(empty.as_ptr()),
            (SPF_ASYNC.0 | SPF_PURGEBEFORESPEAK.0) as u32,
            None,
        );
    }
}

unsafe fn play_wav_owned(
    sapi_voice: &Option<ISpVoice>,
    active_wav: &mut Option<Vec<u8>>,
    wav: Vec<u8>,
) {
    stop_active_playback(sapi_voice, active_wav);
    if wav.len() < 44 {
        return;
    }
    *active_wav = Some(wav);
    if let Some(buf) = active_wav.as_ref() {
        let _ = PlaySoundW(
            PCWSTR(buf.as_ptr() as *const u16),
            None,
            SND_MEMORY | SND_ASYNC | SND_NODEFAULT,
        );
    }
}

unsafe fn speak_sapi(sapi_voice: &Option<ISpVoice>, clean: &str) {
    let Some(v) = sapi_voice else {
        return;
    };
    let wide: Vec<u16> = clean.encode_utf16().chain(std::iter::once(0)).collect();
    let _ = v.Speak(
        PCWSTR(wide.as_ptr()),
        (SPF_ASYNC.0 | SPF_PURGEBEFORESPEAK.0) as u32,
        None,
    );
}

pub fn sanitize_for_speech(text: &str) -> String {
    text.replace(['*', '#', '`'], " ").trim().to_string()
}

pub fn resolve_gemini_voice(
    agent: &ureq::Agent,
    base_url: &str,
    api_key: &str,
    requested: &str,
    cache: &mut HashMap<String, String>,
) -> String {
    let trimmed = requested.trim();
    if trimmed.is_empty() {
        return FALLBACK_STUDIO_VOICE.to_string();
    }

    if let Some(canonical) = PREBUILT_STUDIO_VOICES
        .iter()
        .find(|v| v.eq_ignore_ascii_case(trimmed))
    {
        return (*canonical).to_string();
    }

    if trimmed.starts_with("voice_") || trimmed.starts_with("voicekey_") {
        return trimmed.to_string();
    }

    let cache_key = trimmed.to_ascii_lowercase();
    if let Some(hit) = cache.get(&cache_key) {
        return hit.clone();
    }

    let mut search_terms = vec![trimmed.to_string()];
    if cache_key == "laura" {
        search_terms.push("Lora".to_string());
    }

    for term in search_terms {
        if let Some(found) = query_voice_library(agent, base_url, api_key, &term) {
            crate::logging::info(&format!(
                "Voz Gemini '{trimmed}' resolvida na biblioteca para '{found}'."
            ));
            cache.insert(cache_key, found.clone());
            return found;
        }
    }

    crate::logging::warn(&format!(
        "Voz '{trimmed}' não localizada na biblioteca Gemini; usando voz pré-definida '{FALLBACK_STUDIO_VOICE}'."
    ));
    let fb = FALLBACK_STUDIO_VOICE.to_string();
    cache.insert(cache_key, fb.clone());
    fb
}

fn query_voice_library(
    agent: &ureq::Agent,
    base_url: &str,
    api_key: &str,
    search_term: &str,
) -> Option<String> {
    let encoded: String = search_term
        .bytes()
        .map(|b| {
            if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.') {
                (b as char).to_string()
            } else {
                format!("%{b:02X}")
            }
        })
        .collect();
    let url = format!(
        "{}/v1beta/voices?search={encoded}&type=prebuilt&page_size=25",
        base_url.trim_end_matches('/')
    );

    let resp = agent
        .get(&url)
        .set("x-goog-api-key", api_key.trim())
        .call()
        .ok()?;
    let body: Value = resp.into_json().ok()?;
    let voices = body.get("voices").and_then(Value::as_array)?;
    if voices.is_empty() {
        return None;
    }

    let target = search_term.to_ascii_lowercase();
    // 1. Nome exato em pt-*
    if let Some(id) = voices.iter().find_map(|v| {
        let name = v.get("display_name").and_then(Value::as_str).unwrap_or("");
        let lang = v
            .get("language_code")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_ascii_lowercase();
        if name.eq_ignore_ascii_case(&target) && lang.starts_with("pt") {
            v.get("id").and_then(Value::as_str).map(str::to_string)
        } else {
            None
        }
    }) {
        return Some(id);
    }

    // 2. Nome exato em qualquer idioma
    if let Some(id) = voices.iter().find_map(|v| {
        let name = v.get("display_name").and_then(Value::as_str).unwrap_or("");
        if name.eq_ignore_ascii_case(&target) {
            v.get("id").and_then(Value::as_str).map(str::to_string)
        } else {
            None
        }
    }) {
        return Some(id);
    }

    // 3. Primeira correspondência da busca
    voices
        .iter()
        .find_map(|v| v.get("id").and_then(Value::as_str).map(str::to_string))
}

pub fn synthesize_gemini_tts_wav(
    agent: &ureq::Agent,
    base_url: &str,
    api_key: &str,
    model: &str,
    voice: &str,
    style: &str,
    text: &str,
) -> Result<Vec<u8>, String> {
    let url = format!("{}/v1beta/interactions", base_url.trim_end_matches('/'));
    let primary_model = if model.trim().is_empty() {
        "gemini-3.8-flash-lite-tts"
    } else {
        model.trim()
    };
    let fallback_model = if primary_model == "gemini-3.8-flash-tts" {
        "gemini-3.8-flash-lite-tts"
    } else {
        "gemini-3.8-flash-tts"
    };

    let attempts = [primary_model, fallback_model];
    let mut last_err = String::from("Falha desconhecida no Gemini TTS");

    for (idx, mdl) in attempts.iter().enumerate() {
        let mut annotation = json!({ "type": "speech_metadata" });
        if !style.trim().is_empty() {
            annotation["style"] = Value::String(style.trim().to_string());
        }

        let payload = json!({
            "model": mdl,
            "store": false,
            "input": [{
                "type": "user_input",
                "content": [{
                    "type": "text",
                    "text": text,
                    "annotations": [annotation]
                }]
            }],
            "response_format": { "type": "audio" },
            "generation_config": {
                "speech_config": [{ "voice": voice }]
            }
        });

        let resp = agent
            .post(&url)
            .set("x-goog-api-key", api_key.trim())
            .set("Content-Type", "application/json")
            .send_json(payload);

        match resp {
            Ok(r) => {
                let body: Value = r.into_json().map_err(|e| format!("JSON TTS inválido: {e}"))?;
                return extract_audio_wav_from_interaction(&body);
            }
            Err(ureq::Error::Status(code, r)) => {
                let err_txt = r.into_string().unwrap_or_default();
                last_err = format!("HTTP {code}: {err_txt}");
                if matches!(code, 500 | 502 | 503 | 504) && idx == 0 {
                    crate::logging::warn(&format!(
                        "Gemini TTS HTTP {code} em '{mdl}'; tentando '{fallback_model}'."
                    ));
                    continue;
                }
                return Err(last_err);
            }
            Err(ureq::Error::Transport(t)) => {
                return Err(format!("Rede TTS: {t}"));
            }
        }
    }

    Err(last_err)
}

fn extract_audio_wav_from_interaction(body: &Value) -> Result<Vec<u8>, String> {
    let steps = body
        .get("steps")
        .and_then(Value::as_array)
        .ok_or_else(|| "Resposta Gemini TTS sem 'steps'.".to_string())?;

    for step in steps.iter().rev() {
        if step.get("type").and_then(Value::as_str) == Some("model_output") {
            if let Some(contents) = step.get("content").and_then(Value::as_array) {
                for item in contents.iter().rev() {
                    if item.get("type").and_then(Value::as_str) == Some("audio") {
                        if let Some(b64) = item.get("data").and_then(Value::as_str) {
                            return BASE64_STANDARD
                                .decode(b64.trim())
                                .map_err(|e| format!("Base64 de áudio TTS inválido: {e}"));
                        }
                    }
                }
            }
        }
    }

    Err("Resposta Gemini TTS sem bloco de áudio.".to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read, Write};
    use std::net::{Shutdown, TcpListener};

    fn read_http_req(stream: &mut std::net::TcpStream) -> String {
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
        String::from_utf8_lossy(&req_buf).to_string()
    }

    fn write_http_resp(stream: &mut std::net::TcpStream, status: &str, body: &str) {
        let reply = format!(
            "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        );
        let _ = stream.write_all(reply.as_bytes());
        let _ = stream.flush();
        let _ = stream.shutdown(Shutdown::Write);
    }

    #[test]
    fn resolves_laura_voice_and_synthesizes_wav() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let fake_wav = b"RIFF\x24\x00\x00\x00WAVEfmt ";
        let b64 = BASE64_STANDARD.encode(fake_wav);

        let handle = thread::spawn(move || {
            let mut reqs = Vec::new();
            for i in 0..2 {
                let (mut stream, _) = listener.accept().unwrap();
                let req = read_http_req(&mut stream);
                reqs.push(req);
                if i == 0 {
                    let voices = json!({
                        "voices": [{
                            "id": "voice_laura_ptbr",
                            "display_name": "Laura",
                            "language_code": "pt-BR",
                            "type": "prebuilt"
                        }]
                    })
                    .to_string();
                    write_http_resp(&mut stream, "200 OK", &voices);
                } else {
                    let tts_resp = json!({
                        "id": "tts_1",
                        "status": "completed",
                        "steps": [{
                            "type": "model_output",
                            "content": [{
                                "type": "audio",
                                "mime_type": "audio/wav",
                                "data": b64
                            }]
                        }]
                    })
                    .to_string();
                    write_http_resp(&mut stream, "200 OK", &tts_resp);
                }
            }
            reqs
        });

        let agent = ureq::AgentBuilder::new()
            .timeout(Duration::from_secs(3))
            .build();
        let base_url = format!("http://{addr}");
        let mut cache = HashMap::new();

        let voice_id = resolve_gemini_voice(&agent, &base_url, "test-key", "Laura", &mut cache);
        assert_eq!(voice_id, "voice_laura_ptbr");

        let wav = synthesize_gemini_tts_wav(
            &agent,
            &base_url,
            "test-key",
            "gemini-3.8-flash-lite-tts",
            &voice_id,
            "natural",
            "Abrindo Steam.",
        )
        .unwrap();
        assert_eq!(wav, fake_wav);

        let reqs = handle.join().unwrap();
        assert!(reqs[0].starts_with("GET /v1beta/voices?search=Laura"));
        assert!(reqs[1].starts_with("POST /v1beta/interactions"));
        assert!(reqs[1].contains("\"voice\":\"voice_laura_ptbr\""));
        assert!(reqs[1].contains("\"store\":false"));
    }

    #[test]
    fn falls_back_to_leda_when_voice_not_in_library() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();

        let handle = thread::spawn(move || {
            for _ in 0..2 {
                let (mut stream, _) = listener.accept().unwrap();
                let _ = read_http_req(&mut stream);
                write_http_resp(&mut stream, "200 OK", "{\"voices\":[]}");
            }
        });

        let agent = ureq::AgentBuilder::new()
            .timeout(Duration::from_secs(3))
            .build();
        let mut cache = HashMap::new();
        let resolved =
            resolve_gemini_voice(&agent, &format!("http://{addr}"), "k", "Laura", &mut cache);
        assert_eq!(resolved, "Leda");
        handle.join().unwrap();
    }

    #[test]
    fn tts_falls_back_to_flash_tts_on_503() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let b64 = BASE64_STANDARD.encode(b"RIFFWAVE");

        let handle = thread::spawn(move || {
            let mut models = Vec::new();
            for i in 0..2 {
                let (mut stream, _) = listener.accept().unwrap();
                let req = read_http_req(&mut stream);
                models.push(req);
                if i == 0 {
                    write_http_resp(&mut stream, "503 Service Unavailable", "{\"error\":\"busy\"}");
                } else {
                    let ok = json!({
                        "steps": [{
                            "type": "model_output",
                            "content": [{ "type": "audio", "data": b64 }]
                        }]
                    })
                    .to_string();
                    write_http_resp(&mut stream, "200 OK", &ok);
                }
            }
            models
        });

        let agent = ureq::AgentBuilder::new()
            .timeout(Duration::from_secs(3))
            .build();
        let wav = synthesize_gemini_tts_wav(
            &agent,
            &format!("http://{addr}"),
            "k",
            "gemini-3.8-flash-lite-tts",
            "Leda",
            "",
            "Olá",
        )
        .unwrap();
        assert_eq!(wav, b"RIFFWAVE");

        let reqs = handle.join().unwrap();
        assert!(reqs[0].contains("\"model\":\"gemini-3.8-flash-lite-tts\""));
        assert!(reqs[1].contains("\"model\":\"gemini-3.8-flash-tts\""));
    }
}
