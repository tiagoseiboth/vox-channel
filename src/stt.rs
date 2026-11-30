use std::net::{TcpListener, TcpStream};
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};

use serde::Deserialize;
use thiserror::Error;
use windows::Win32::Foundation::{CloseHandle, HANDLE};
use windows::Win32::System::JobObjects::{
    AssignProcessToJobObject, CreateJobObjectW, JobObjectExtendedLimitInformation,
    SetInformationJobObject, JOBOBJECT_EXTENDED_LIMIT_INFORMATION,
    JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
};
use windows::Win32::System::Threading::{OpenProcess, PROCESS_ALL_ACCESS};

const CREATE_NO_WINDOW: u32 = 0x0800_0000;
const BELOW_NORMAL_PRIORITY_CLASS: u32 = 0x0000_4000;

#[derive(Debug, Error)]
pub enum SttError {
    #[error("Executável whisper-server.exe não encontrado. Execute scripts/setup-whisper.ps1.")]
    ServerNotFound,
    #[error("Modelo Whisper '{0}' não encontrado. Execute scripts/setup-whisper.ps1.")]
    ModelNotFound(String),
    #[error("Falha ao iniciar whisper-server.exe: {0}")]
    Spawn(String),
    #[error("Timeout aguardando whisper-server.exe ficar pronto.")]
    StartupTimeout,
    #[error("Falha na transcrição local: {0}")]
    Inference(String),
}

#[derive(Debug, Deserialize)]
struct WhisperJsonResp {
    #[serde(default)]
    text: String,
}

struct JobGuard {
    handle: HANDLE,
}

unsafe impl Send for JobGuard {}
unsafe impl Sync for JobGuard {}

impl JobGuard {
    fn new() -> Option<Self> {
        unsafe {
            let handle = CreateJobObjectW(None, None).ok()?;
            let mut info = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
            info.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
            if SetInformationJobObject(
                handle,
                JobObjectExtendedLimitInformation,
                (&info as *const JOBOBJECT_EXTENDED_LIMIT_INFORMATION).cast(),
                std::mem::size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
            )
            .is_err()
            {
                let _ = CloseHandle(handle);
                return None;
            }
            Some(Self { handle })
        }
    }

    fn assign_pid(&self, pid: u32) {
        unsafe {
            if let Ok(proc_h) = OpenProcess(PROCESS_ALL_ACCESS, false, pid) {
                let _ = AssignProcessToJobObject(self.handle, proc_h);
                let _ = CloseHandle(proc_h);
            }
        }
    }
}

impl Drop for JobGuard {
    fn drop(&mut self) {
        unsafe {
            let _ = CloseHandle(self.handle);
        }
    }
}

struct RunningServer {
    child: Child,
    port: u16,
    model_name: String,
    threads: usize,
    _job: Option<JobGuard>,
}

/// Gerencia o ciclo de vida do processo `whisper-server.exe` sob demanda (CPU controlada + idle unload).
pub struct WhisperManager {
    running: Option<RunningServer>,
    last_used: Instant,
    agent: ureq::Agent,
}

impl Default for WhisperManager {
    fn default() -> Self {
        Self::new()
    }
}

impl WhisperManager {
    pub fn new() -> Self {
        Self {
            running: None,
            last_used: Instant::now(),
            agent: ureq::AgentBuilder::new()
                .timeout(Duration::from_secs(20))
                .build(),
        }
    }

    pub fn is_running(&mut self) -> bool {
        if let Some(srv) = &mut self.running {
            if let Ok(None) = srv.child.try_wait() {
                return true;
            }
            self.running = None;
        }
        false
    }

    /// Inicia o `whisper-server.exe` antecipadamente em paralelo enquanto o usuário segura o atalho.
    pub fn prewarm(&mut self, model_name: &str, threads: usize) -> Result<(), SttError> {
        let threads = threads.clamp(1, 12);
        if let Some(srv) = &mut self.running {
            let still_alive = matches!(srv.child.try_wait(), Ok(None));
            if still_alive && srv.model_name == model_name && srv.threads == threads {
                self.last_used = Instant::now();
                return Ok(());
            }
            self.shutdown();
        }

        let server_exe = locate_whisper_server().ok_or(SttError::ServerNotFound)?;
        let model_path = locate_model(model_name)
            .ok_or_else(|| SttError::ModelNotFound(model_name.to_string()))?;

        let port = pick_free_port().map_err(|e| SttError::Spawn(e.to_string()))?;
        let job = JobGuard::new();

        let child = Command::new(&server_exe)
            .arg("-m")
            .arg(&model_path)
            .arg("-t")
            .arg(threads.to_string())
            .arg("-l")
            .arg("pt")
            .arg("-ng")
            .arg("-sns")
            .arg("-nt")
            .arg("--host")
            .arg("127.0.0.1")
            .arg("--port")
            .arg(port.to_string())
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .creation_flags(CREATE_NO_WINDOW | BELOW_NORMAL_PRIORITY_CLASS)
            .spawn()
            .map_err(|e| SttError::Spawn(e.to_string()))?;

        if let Some(j) = &job {
            j.assign_pid(child.id());
        }

        crate::logging::info(&format!(
            "whisper-server iniciado (PID {}, porta {}, modelo {}, {} threads CPU).",
            child.id(),
            port,
            model_name,
            threads
        ));

        self.running = Some(RunningServer {
            child,
            port,
            model_name: model_name.to_string(),
            threads,
            _job: job,
        });
        self.last_used = Instant::now();
        Ok(())
    }

    pub fn transcribe(
        &mut self,
        wav_bytes: &[u8],
        model_name: &str,
        threads: usize,
        prompt: &str,
    ) -> Result<String, SttError> {
        self.prewarm(model_name, threads)?;
        let port = self.running.as_ref().map(|s| s.port).ok_or(SttError::StartupTimeout)?;
        self.wait_ready(port, Duration::from_secs(12))?;

        let boundary = "----VoxChannelWhisperBoundary7f3a";
        let body = build_multipart_inference_body(boundary, wav_bytes, prompt);
        let url = format!("http://127.0.0.1:{port}/inference");
        let ctype = format!("multipart/form-data; boundary={boundary}");

        let resp = self
            .agent
            .post(&url)
            .set("Content-Type", &ctype)
            .send_bytes(&body)
            .map_err(|e| SttError::Inference(e.to_string()))?;

        let parsed: WhisperJsonResp = resp
            .into_json()
            .map_err(|e| SttError::Inference(format!("JSON inválido: {e}")))?;

        self.last_used = Instant::now();
        Ok(clean_whisper_transcript(&parsed.text))
    }

    pub fn unload_if_idle(&mut self, idle_unload_secs: u64) -> bool {
        if idle_unload_secs == 0 || self.running.is_none() {
            return false;
        }
        if self.last_used.elapsed() >= Duration::from_secs(idle_unload_secs) {
            self.shutdown();
            return true;
        }
        false
    }

    pub fn shutdown(&mut self) {
        if let Some(mut srv) = self.running.take() {
            let pid = srv.child.id();
            let _ = srv.child.kill();
            let _ = srv.child.wait();
            crate::logging::info(&format!(
                "whisper-server (PID {pid}) encerrado e RAM devolvida ao sistema."
            ));
        }
    }

    fn wait_ready(&mut self, port: u16, timeout: Duration) -> Result<(), SttError> {
        let deadline = Instant::now() + timeout;
        let addr = format!("127.0.0.1:{port}");
        while Instant::now() < deadline {
            if let Some(srv) = &mut self.running {
                if let Ok(Some(status)) = srv.child.try_wait() {
                    self.running = None;
                    return Err(SttError::Spawn(format!(
                        "whisper-server encerrou inesperadamente ({status})."
                    )));
                }
            }
            if TcpStream::connect_timeout(&addr.parse().unwrap(), Duration::from_millis(80)).is_ok()
            {
                return Ok(());
            }
            thread::sleep(Duration::from_millis(35));
        }
        Err(SttError::StartupTimeout)
    }
}

impl Drop for WhisperManager {
    fn drop(&mut self) {
        self.shutdown();
    }
}

pub fn build_multipart_inference_body(boundary: &str, wav_bytes: &[u8], prompt: &str) -> Vec<u8> {
    let mut body = Vec::with_capacity(wav_bytes.len() + 768);
    let append_field = |buf: &mut Vec<u8>, name: &str, value: &str| {
        buf.extend_from_slice(format!("--{boundary}\r\n").as_bytes());
        buf.extend_from_slice(
            format!("Content-Disposition: form-data; name=\"{name}\"\r\n\r\n{value}\r\n").as_bytes(),
        );
    };

    append_field(&mut body, "language", "pt");
    append_field(&mut body, "response_format", "json");
    append_field(&mut body, "temperature", "0.0");
    if !prompt.trim().is_empty() {
        append_field(&mut body, "prompt", prompt.trim());
    }

    body.extend_from_slice(format!("--{boundary}\r\n").as_bytes());
    body.extend_from_slice(
        b"Content-Disposition: form-data; name=\"file\"; filename=\"audio.wav\"\r\nContent-Type: audio/wav\r\n\r\n",
    );
    body.extend_from_slice(wav_bytes);
    body.extend_from_slice(format!("\r\n--{boundary}--\r\n").as_bytes());
    body
}

/// Monta prompt curto de vocabulário para melhorar o reconhecimento de nomes de apps/comandos em pt-BR.
pub fn build_whisper_prompt(
    config: &crate::config::AppConfig,
    start_menu: &crate::config::StartMenuIndex,
    steam_library: &crate::steam::SteamLibraryIndex,
) -> String {
    let mut vocab: Vec<String> = vec![
        "Steam".into(),
        "Discord".into(),
        "YouTube".into(),
        "Chrome".into(),
        "bloco de notas".into(),
        "calculadora".into(),
    ];
    for game in steam_library.games().iter().take(6) {
        if !vocab.iter().any(|v| v.eq_ignore_ascii_case(&game.name)) {
            vocab.push(game.name.clone());
        }
    }
    for name in config.apps.keys().chain(config.sites.keys()).chain(config.scripts.keys()) {
        if !vocab.iter().any(|v| v.eq_ignore_ascii_case(name)) {
            vocab.push(name.clone());
        }
        if vocab.len() >= 18 {
            break;
        }
    }
    for common in ["spotify", "riot client", "epic games launcher", "edge"] {
        if start_menu.get(common).is_some() && !vocab.iter().any(|v| v.eq_ignore_ascii_case(common))
        {
            vocab.push(common.to_string());
        }
    }
    format!(
        "Comandos de voz em português: abrir {}, jogar, aumentar volume, baixar volume, mutar, pausar música, digitar, fechar.",
        vocab.join(", ")
    )
}

pub fn clean_whisper_transcript(raw: &str) -> String {
    let mut s = raw.trim().to_string();
    for marker in [
        "[BLANK_AUDIO]",
        "[SILÊNCIO]",
        "[SILENCIO]",
        "[MÚSICA]",
        "[MUSICA]",
        "(música)",
        "(musica)",
        "(risos)",
        "[Música]",
    ] {
        s = s.replace(marker, "");
    }
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn pick_free_port() -> std::io::Result<u16> {
    let listener = TcpListener::bind("127.0.0.1:0")?;
    Ok(listener.local_addr()?.port())
}

pub fn locate_whisper_server() -> Option<PathBuf> {
    candidate_roots()
        .into_iter()
        .map(|root| root.join("runtime").join("whisper").join("whisper-server.exe"))
        .find(|p| p.is_file())
}

pub fn locate_model(model_name: &str) -> Option<PathBuf> {
    let direct = Path::new(model_name);
    if direct.is_file() {
        return Some(direct.to_path_buf());
    }
    candidate_roots()
        .into_iter()
        .map(|root| root.join("models").join(model_name))
        .find(|p| p.is_file())
}

fn candidate_roots() -> Vec<PathBuf> {
    let mut roots = Vec::new();
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            roots.push(dir.to_path_buf());
            // Permite rodar direto de target\debug ou target\release
            if let Some(parent) = dir.parent().and_then(|p| p.parent()) {
                roots.push(parent.to_path_buf());
            }
        }
    }
    if let Ok(cwd) = std::env::current_dir() {
        roots.push(cwd);
    }
    roots.push(crate::config::data_dir());
    roots
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cleans_whisper_blank_markers() {
        assert_eq!(
            clean_whisper_transcript("  [BLANK_AUDIO]  abrir   calculadora (música) "),
            "abrir calculadora"
        );
        assert_eq!(clean_whisper_transcript("[SILÊNCIO]"), "");
    }

    #[test]
    fn builds_valid_multipart_payload() {
        let body = build_multipart_inference_body("BOUND", b"RIFFDATA", "abrir Steam");
        let text = String::from_utf8_lossy(&body);
        assert!(text.contains("--BOUND\r\n"));
        assert!(text.contains("name=\"language\"\r\n\r\npt"));
        assert!(text.contains("name=\"response_format\"\r\n\r\njson"));
        assert!(text.contains("name=\"prompt\"\r\n\r\nabrir Steam"));
        assert!(text.contains("filename=\"audio.wav\""));
        assert!(text.contains("RIFFDATA"));
        assert!(text.ends_with("--BOUND--\r\n"));
    }
}
