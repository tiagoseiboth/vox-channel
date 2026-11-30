use std::path::Path;
use std::process::Command as ProcessCommand;
use std::time::{Duration, Instant};

use thiserror::Error;
use windows::core::PCWSTR;
use windows::Win32::Foundation::{BOOL, HWND, LPARAM, WPARAM};
use windows::Win32::Media::Audio::Endpoints::IAudioEndpointVolume;
use windows::Win32::Media::Audio::{eMultimedia, eRender, IMMDeviceEnumerator, MMDeviceEnumerator};
use windows::Win32::Security::{
    GetTokenInformation, TokenElevation, TOKEN_ELEVATION, TOKEN_QUERY,
};
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CoUninitialize, CLSCTX_ALL, COINIT_MULTITHREADED,
};
use windows::Win32::System::Power::SetSuspendState;
use windows::Win32::System::Shutdown::{
    ExitWindowsEx, EWX_REBOOT, EWX_SHUTDOWN, SHTDN_REASON_FLAG_PLANNED,
    SHTDN_REASON_MAJOR_OTHER,
};
use windows::Win32::System::Threading::{
    GetCurrentProcess, OpenProcess, OpenProcessToken, PROCESS_QUERY_LIMITED_INFORMATION,
};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    SendInput, INPUT, INPUT_0, INPUT_KEYBOARD, KEYBDINPUT, KEYEVENTF_KEYUP, KEYEVENTF_UNICODE,
    VIRTUAL_KEY, VK_CONTROL, VK_ESCAPE, VK_LWIN, VK_MEDIA_NEXT_TRACK, VK_MEDIA_PLAY_PAUSE,
    VK_MEDIA_PREV_TRACK, VK_MEDIA_STOP, VK_MENU, VK_RETURN, VK_SHIFT, VK_TAB,
};
use windows::Win32::UI::Shell::ShellExecuteW;
use windows::Win32::UI::WindowsAndMessaging::{
    EnumWindows, GetForegroundWindow, GetWindowTextLengthW, GetWindowTextW,
    GetWindowThreadProcessId, IsWindowVisible, PostMessageW, ShowWindow, SW_MAXIMIZE,
    SW_MINIMIZE, SW_RESTORE, SW_SHOWNORMAL, WM_CLOSE,
};

use crate::router::{Command, MediaAction, PowerAction, WindowAction};

const CONFIRMATION_TTL: Duration = Duration::from_secs(8);

#[derive(Debug, Error)]
pub enum ExecError {
    #[error("{0}")]
    Message(String),
    #[error("A janela em foco roda como Administrador (UIPI). Inicie o VoxChannel como Administrador para ditar ou enviar atalhos nela.")]
    ElevatedTargetBlocked,
}

#[derive(Debug, Clone)]
pub enum ExecOutcome {
    Executed(String),
    NeedsConfirmation {
        command: Command,
        description: String,
    },
    Cancelled,
}

#[derive(Debug)]
struct PendingConfirmation {
    command: Command,
    expires_at: Instant,
}

/// Gate de confirmação em 2 passos (validade de 8 segundos) para ações destrutivas.
#[derive(Debug, Default)]
pub struct ConfirmationGate {
    pending: Option<PendingConfirmation>,
}

impl ConfirmationGate {
    pub fn request(&mut self, command: Command) -> String {
        let desc = command.confirmation_prompt();
        self.pending = Some(PendingConfirmation {
            command,
            expires_at: Instant::now() + CONFIRMATION_TTL,
        });
        desc
    }

    pub fn is_pending(&mut self) -> bool {
        self.purge_if_expired();
        self.pending.is_some()
    }

    pub fn cancel(&mut self) -> bool {
        self.pending.take().is_some()
    }

    pub fn take_if_valid(&mut self) -> Option<Command> {
        self.purge_if_expired();
        self.pending.take().map(|p| p.command)
    }

    fn purge_if_expired(&mut self) {
        if let Some(p) = &self.pending {
            if Instant::now() >= p.expires_at {
                self.pending = None;
            }
        }
    }

    #[cfg(test)]
    pub fn force_expire_for_test(&mut self) {
        if let Some(p) = &mut self.pending {
            p.expires_at = Instant::now() - Duration::from_secs(1);
        }
    }
}

pub struct Executor {
    pub dry_run_power: bool,
    pub browser: String,
    pub gate: ConfirmationGate,
}

impl Executor {
    pub fn new(dry_run_power: bool) -> Self {
        Self {
            dry_run_power,
            browser: crate::config::default_browser_path(),
            gate: ConfirmationGate::default(),
        }
    }

    pub fn set_browser(&mut self, browser: String) {
        if !browser.trim().is_empty() {
            self.browser = browser;
        }
    }

    pub fn execute(&mut self, cmd: Command) -> Result<ExecOutcome, ExecError> {
        match cmd {
            Command::ConfirmPending => {
                if let Some(confirmed) = self.gate.take_if_valid() {
                    self.execute_confirmed_or_safe(confirmed)
                } else {
                    Ok(ExecOutcome::Cancelled)
                }
            }
            Command::CancelPending => {
                self.gate.cancel();
                Ok(ExecOutcome::Cancelled)
            }
            c if c.is_destructive() => {
                let description = self.gate.request(c.clone());
                Ok(ExecOutcome::NeedsConfirmation {
                    command: c,
                    description,
                })
            }
            safe => self.execute_confirmed_or_safe(safe),
        }
    }

    fn execute_confirmed_or_safe(&self, cmd: Command) -> Result<ExecOutcome, ExecError> {
        match cmd {
            Command::OpenApp { name, target } => {
                shell_open(&target)?;
                Ok(ExecOutcome::Executed(format!("Abrindo {name}.")))
            }
            Command::OpenSite { name, url } => {
                if !is_safe_http_url(&url) {
                    return Err(ExecError::Message(
                        "URL inválida ou insegura (permitido apenas http:// ou https://).".into(),
                    ));
                }
                open_url_in_browser(&url, &self.browser)?;
                Ok(ExecOutcome::Executed(format!("Abrindo site {name}.")))
            }
            Command::OpenSteamGame { name, app_id } => {
                let uri = build_steam_run_uri(&app_id)?;
                shell_open(&uri)?;
                Ok(ExecOutcome::Executed(format!("Abrindo {name} na Steam.")))
            }
            Command::SetVolume(pct) => {
                set_master_volume(pct)?;
                Ok(ExecOutcome::Executed(format!("Volume ajustado para {pct}%.")))
            }
            Command::ChangeVolume(delta) => {
                let new_pct = adjust_master_volume(delta)?;
                Ok(ExecOutcome::Executed(format!("Volume em {new_pct}%.")))
            }
            Command::ToggleMute(target) => {
                let muted = set_or_toggle_mute(target)?;
                let msg = if muted {
                    "Áudio silenciado."
                } else {
                    "Áudio reativado."
                };
                Ok(ExecOutcome::Executed(msg.into()))
            }
            Command::Media(action) => {
                let vk = match action {
                    MediaAction::PlayPause => VK_MEDIA_PLAY_PAUSE,
                    MediaAction::Next => VK_MEDIA_NEXT_TRACK,
                    MediaAction::Previous => VK_MEDIA_PREV_TRACK,
                    MediaAction::Stop => VK_MEDIA_STOP,
                };
                send_vk_tap(vk);
                Ok(ExecOutcome::Executed("Comando de mídia enviado.".into()))
            }
            Command::Window(action) => {
                run_window_action(action.clone())?;
                let label = match action {
                    WindowAction::Minimize => "Janela minimizada.",
                    WindowAction::Maximize => "Janela maximizada.",
                    WindowAction::Restore => "Janela restaurada.",
                    WindowAction::SwitchNext => "Alternando janela.",
                };
                Ok(ExecOutcome::Executed(label.into()))
            }
            Command::DictateText(text) => {
                if is_foreground_elevated_blocked() {
                    return Err(ExecError::ElevatedTargetBlocked);
                }
                send_unicode_text(&text);
                Ok(ExecOutcome::Executed("Texto digitado.".into()))
            }
            Command::SendShortcut { name, keys } => {
                if is_foreground_elevated_blocked() {
                    return Err(ExecError::ElevatedTargetBlocked);
                }
                send_shortcut_keys(&keys)?;
                Ok(ExecOutcome::Executed(format!("Atalho '{name}' enviado.")))
            }
            Command::RunScript { name, path } => {
                run_registered_script(&path)?;
                Ok(ExecOutcome::Executed(format!("Script '{name}' iniciado.")))
            }
            Command::CloseApp { query } => {
                if self.dry_run_power {
                    return Ok(ExecOutcome::Executed(format!(
                        "[dry-run] Fecharia janela correspondente a '{query}'."
                    )));
                }
                let closed = close_matching_window(&query)?;
                Ok(ExecOutcome::Executed(format!(
                    "Sinal de fechamento enviado para '{closed}'."
                )))
            }
            Command::SystemPower(power) => {
                if self.dry_run_power {
                    return Ok(ExecOutcome::Executed(format!(
                        "[dry-run] Executaria: {}.",
                        power.label()
                    )));
                }
                execute_power_action(power)?;
                Ok(ExecOutcome::Executed("Comando de energia enviado.".into()))
            }
            Command::ConfirmPending | Command::CancelPending | Command::AskGemini(_) => {
                Ok(ExecOutcome::Cancelled)
            }
        }
    }
}

pub fn build_steam_run_uri(app_id: &str) -> Result<String, ExecError> {
    let trimmed = app_id.trim();
    if trimmed.is_empty() || !trimmed.chars().all(|c| c.is_ascii_digit()) {
        return Err(ExecError::Message(format!(
            "AppID da Steam inválido: '{app_id}'."
        )));
    }
    Ok(format!("steam://rungameid/{trimmed}"))
}

pub fn is_safe_http_url(url: &str) -> bool {
    let u = url.trim();
    if u.is_empty() || u.len() > 2048 {
        return false;
    }
    let rest = if let Some(r) = u.strip_prefix("https://") {
        r
    } else if let Some(r) = u.strip_prefix("http://") {
        r
    } else {
        return false;
    };

    if u.chars().any(|c| c.is_whitespace() || c.is_control() || matches!(c, '"' | '\'' | '\\')) {
        return false;
    }

    let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
    if authority.is_empty() || authority.contains('@') {
        return false;
    }
    let host = authority.split(':').next().unwrap_or("");
    if host.is_empty()
        || !host
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '.' || c == '-')
    {
        return false;
    }
    host == "localhost" || (host.contains('.') && !host.starts_with('.') && !host.ends_with('.'))
}

fn open_url_in_browser(url: &str, configured_browser: &str) -> Result<(), ExecError> {
    if !configured_browser.trim().is_empty()
        && ProcessCommand::new(configured_browser).arg(url).spawn().is_ok()
    {
        return Ok(());
    }

    let fallback_chrome = crate::config::default_browser_path();
    if fallback_chrome != configured_browser
        && ProcessCommand::new(&fallback_chrome).arg(url).spawn().is_ok()
    {
        return Ok(());
    }

    shell_open(url)
}

fn to_wide_null(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

fn shell_open(target: &str) -> Result<(), ExecError> {
    let op = to_wide_null("open");
    let file = to_wide_null(target);
    let hinst = unsafe {
        ShellExecuteW(
            HWND::default(),
            PCWSTR(op.as_ptr()),
            PCWSTR(file.as_ptr()),
            PCWSTR::null(),
            PCWSTR::null(),
            SW_SHOWNORMAL,
        )
    };
    if (hinst.0 as isize) <= 32 {
        Err(ExecError::Message(format!(
            "Não foi possível abrir '{target}' (código {}).",
            hinst.0 as isize
        )))
    } else {
        Ok(())
    }
}

fn run_registered_script(path: &Path) -> Result<(), ExecError> {
    if !path.exists() {
        return Err(ExecError::Message(format!(
            "Script não encontrado: {}",
            path.display()
        )));
    }
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();

    let res = match ext.as_str() {
        "ps1" => ProcessCommand::new("powershell.exe")
            .args(["-NoProfile", "-ExecutionPolicy", "Bypass", "-File"])
            .arg(path)
            .spawn(),
        "bat" | "cmd" => ProcessCommand::new("cmd.exe").arg("/C").arg(path).spawn(),
        _ => return shell_open(&path.to_string_lossy()),
    };

    res.map(|_| ())
        .map_err(|e| ExecError::Message(format!("Falha ao executar script: {e}")))
}

struct ComGuard;
impl ComGuard {
    fn new() -> Self {
        unsafe {
            let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        }
        Self
    }
}
impl Drop for ComGuard {
    fn drop(&mut self) {
        unsafe {
            CoUninitialize();
        }
    }
}

fn with_endpoint_volume<F, R>(f: F) -> Result<R, ExecError>
where
    F: FnOnce(&IAudioEndpointVolume) -> Result<R, ExecError>,
{
    let _com = ComGuard::new();
    unsafe {
        let enumerator: IMMDeviceEnumerator =
            CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)
                .map_err(|e| ExecError::Message(format!("CoreAudio indisponível: {e}")))?;
        let device = enumerator
            .GetDefaultAudioEndpoint(eRender, eMultimedia)
            .map_err(|e| ExecError::Message(format!("Sem saída de áudio padrão: {e}")))?;
        let volume: IAudioEndpointVolume = device
            .Activate(CLSCTX_ALL, None)
            .map_err(|e| ExecError::Message(format!("Falha ao abrir controle de volume: {e}")))?;
        f(&volume)
    }
}

fn set_master_volume(pct: u8) -> Result<(), ExecError> {
    let scalar = (pct.min(100) as f32) / 100.0;
    with_endpoint_volume(|vol| unsafe {
        vol.SetMasterVolumeLevelScalar(scalar, std::ptr::null())
            .map_err(|e| ExecError::Message(format!("Falha ao definir volume: {e}")))
    })
}

fn adjust_master_volume(delta: i16) -> Result<u8, ExecError> {
    with_endpoint_volume(|vol| unsafe {
        let cur = vol
            .GetMasterVolumeLevelScalar()
            .map_err(|e| ExecError::Message(format!("Falha ao ler volume: {e}")))?;
        let cur_pct = (cur * 100.0).round() as i16;
        let next_pct = (cur_pct + delta).clamp(0, 100) as u8;
        vol.SetMasterVolumeLevelScalar(next_pct as f32 / 100.0, std::ptr::null())
            .map_err(|e| ExecError::Message(format!("Falha ao ajustar volume: {e}")))?;
        Ok(next_pct)
    })
}

fn set_or_toggle_mute(target: Option<bool>) -> Result<bool, ExecError> {
    with_endpoint_volume(|vol| unsafe {
        let next = match target {
            Some(m) => m,
            None => !vol
                .GetMute()
                .map_err(|e| ExecError::Message(format!("Falha ao ler mudo: {e}")))?
                .as_bool(),
        };
        vol.SetMute(next, std::ptr::null())
            .map_err(|e| ExecError::Message(format!("Falha ao alterar mudo: {e}")))?;
        Ok(next)
    })
}

fn run_window_action(action: WindowAction) -> Result<(), ExecError> {
    if action == WindowAction::SwitchNext {
        return send_shortcut_keys(&["Alt".into(), "Tab".into()]);
    }
    let hwnd = unsafe { GetForegroundWindow() };
    if hwnd.0.is_null() {
        return Err(ExecError::Message("Nenhuma janela ativa encontrada.".into()));
    }
    let cmd = match action {
        WindowAction::Minimize => SW_MINIMIZE,
        WindowAction::Maximize => SW_MAXIMIZE,
        WindowAction::Restore => SW_RESTORE,
        WindowAction::SwitchNext => unreachable!(),
    };
    unsafe {
        let _ = ShowWindow(hwnd, cmd);
    }
    Ok(())
}

fn send_vk_tap(vk: VIRTUAL_KEY) {
    let inputs = [
        key_input(vk, Default::default()),
        key_input(vk, KEYEVENTF_KEYUP),
    ];
    unsafe {
        let _ = SendInput(&inputs, std::mem::size_of::<INPUT>() as i32);
    }
}

fn send_unicode_text(text: &str) {
    let mut inputs = Vec::with_capacity(text.len() * 2);
    for code in text.encode_utf16() {
        inputs.push(INPUT {
            r#type: INPUT_KEYBOARD,
            Anonymous: INPUT_0 {
                ki: KEYBDINPUT {
                    wVk: VIRTUAL_KEY(0),
                    wScan: code,
                    dwFlags: KEYEVENTF_UNICODE,
                    time: 0,
                    dwExtraInfo: 0,
                },
            },
        });
        inputs.push(INPUT {
            r#type: INPUT_KEYBOARD,
            Anonymous: INPUT_0 {
                ki: KEYBDINPUT {
                    wVk: VIRTUAL_KEY(0),
                    wScan: code,
                    dwFlags: KEYEVENTF_UNICODE | KEYEVENTF_KEYUP,
                    time: 0,
                    dwExtraInfo: 0,
                },
            },
        });
    }
    if !inputs.is_empty() {
        unsafe {
            let _ = SendInput(&inputs, std::mem::size_of::<INPUT>() as i32);
        }
    }
}

fn send_shortcut_keys(keys: &[String]) -> Result<(), ExecError> {
    let mut vks = Vec::with_capacity(keys.len());
    for k in keys {
        vks.push(parse_shortcut_key(k)?);
    }
    let mut inputs = Vec::with_capacity(vks.len() * 2);
    for &vk in &vks {
        inputs.push(key_input(vk, Default::default()));
    }
    for &vk in vks.iter().rev() {
        inputs.push(key_input(vk, KEYEVENTF_KEYUP));
    }
    unsafe {
        let _ = SendInput(&inputs, std::mem::size_of::<INPUT>() as i32);
    }
    Ok(())
}

fn parse_shortcut_key(name: &str) -> Result<VIRTUAL_KEY, ExecError> {
    let up = name.trim().to_ascii_uppercase();
    let vk = match up.as_str() {
        "CTRL" | "CONTROL" | "LCTRL" => VK_CONTROL,
        "ALT" | "LALT" => VK_MENU,
        "SHIFT" | "LSHIFT" => VK_SHIFT,
        "WIN" | "LWIN" => VK_LWIN,
        "TAB" => VK_TAB,
        "ENTER" | "RETURN" => VK_RETURN,
        "ESC" | "ESCAPE" => VK_ESCAPE,
        "SPACE" | "ESPACO" => VIRTUAL_KEY(0x20),
        s if s.len() == 1 => {
            let ch = s.as_bytes()[0];
            if ch.is_ascii_alphanumeric() {
                VIRTUAL_KEY(ch as u16)
            } else {
                return Err(ExecError::Message(format!("Tecla de atalho desconhecida: {name}")));
            }
        }
        s if s.starts_with('F') => {
            let num: u16 = s[1..]
                .parse()
                .map_err(|_| ExecError::Message(format!("Tecla desconhecida: {name}")))?;
            if (1..=24).contains(&num) {
                VIRTUAL_KEY(0x6F + num)
            } else {
                return Err(ExecError::Message(format!("Tecla F inválida: {name}")));
            }
        }
        _ => {
            return Err(ExecError::Message(format!(
                "Tecla de atalho desconhecida: {name}"
            )))
        }
    };
    Ok(vk)
}

fn key_input(vk: VIRTUAL_KEY, flags: windows::Win32::UI::Input::KeyboardAndMouse::KEYBD_EVENT_FLAGS) -> INPUT {
    INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 {
            ki: KEYBDINPUT {
                wVk: vk,
                wScan: 0,
                dwFlags: flags,
                time: 0,
                dwExtraInfo: 0,
            },
        },
    }
}

fn is_process_elevated(handle: windows::Win32::Foundation::HANDLE) -> Option<bool> {
    let mut token = windows::Win32::Foundation::HANDLE::default();
    unsafe {
        if OpenProcessToken(handle, TOKEN_QUERY, &mut token).is_err() {
            return None;
        }
        let mut elev = TOKEN_ELEVATION::default();
        let mut ret_len = 0u32;
        let ok = GetTokenInformation(
            token,
            TokenElevation,
            Some((&mut elev as *mut TOKEN_ELEVATION).cast()),
            std::mem::size_of::<TOKEN_ELEVATION>() as u32,
            &mut ret_len,
        )
        .is_ok();
        let _ = windows::Win32::Foundation::CloseHandle(token);
        if ok {
            Some(elev.TokenIsElevated != 0)
        } else {
            None
        }
    }
}

pub fn is_foreground_elevated_blocked() -> bool {
    unsafe {
        let self_elevated = is_process_elevated(GetCurrentProcess()).unwrap_or(false);
        if self_elevated {
            return false;
        }
        let hwnd = GetForegroundWindow();
        if hwnd.0.is_null() {
            return false;
        }
        let mut pid = 0u32;
        GetWindowThreadProcessId(hwnd, Some(&mut pid));
        if pid == 0 {
            return false;
        }
        match OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) {
            Ok(proc_h) => {
                let fg_elev = is_process_elevated(proc_h).unwrap_or(false);
                let _ = windows::Win32::Foundation::CloseHandle(proc_h);
                fg_elev
            }
            // Se até consulta limitada deu Access Denied enquanto não estamos elevados, é processo protegido/elevado
            Err(_) => true,
        }
    }
}

struct WindowMatchSearch {
    query: String,
    found: Option<(HWND, String)>,
}

unsafe extern "system" fn enum_win_cb(hwnd: HWND, lparam: LPARAM) -> BOOL {
    if !IsWindowVisible(hwnd).as_bool() {
        return BOOL(1);
    }
    let len = GetWindowTextLengthW(hwnd);
    if len <= 0 {
        return BOOL(1);
    }
    let mut buf = vec![0u16; (len + 1) as usize];
    let read = GetWindowTextW(hwnd, &mut buf);
    if read <= 0 {
        return BOOL(1);
    }
    let title = String::from_utf16_lossy(&buf[..read as usize]);
    let state = &mut *(lparam.0 as *mut WindowMatchSearch);
    if title.to_ascii_lowercase().contains(&state.query) {
        state.found = Some((hwnd, title));
        return BOOL(0);
    }
    BOOL(1)
}

fn close_matching_window(query: &str) -> Result<String, ExecError> {
    let mut search = WindowMatchSearch {
        query: query.to_ascii_lowercase(),
        found: None,
    };
    unsafe {
        let _ = EnumWindows(Some(enum_win_cb), LPARAM((&mut search as *mut WindowMatchSearch) as isize));
    }
    if let Some((hwnd, title)) = search.found {
        unsafe {
            let _ = PostMessageW(hwnd, WM_CLOSE, WPARAM(0), LPARAM(0));
        }
        Ok(title)
    } else {
        Err(ExecError::Message(format!(
            "Nenhuma janela visível encontrada para '{query}'."
        )))
    }
}

fn execute_power_action(power: PowerAction) -> Result<(), ExecError> {
    unsafe {
        match power {
            PowerAction::Shutdown => ExitWindowsEx(
                EWX_SHUTDOWN,
                SHTDN_REASON_MAJOR_OTHER | SHTDN_REASON_FLAG_PLANNED,
            )
            .map_err(|e| ExecError::Message(format!("Falha ao desligar: {e}"))),
            PowerAction::Restart => ExitWindowsEx(
                EWX_REBOOT,
                SHTDN_REASON_MAJOR_OTHER | SHTDN_REASON_FLAG_PLANNED,
            )
            .map_err(|e| ExecError::Message(format!("Falha ao reiniciar: {e}"))),
            PowerAction::Suspend => {
                if SetSuspendState(false, false, false).into() {
                    Ok(())
                } else {
                    Err(ExecError::Message("Falha ao suspender o sistema.".into()))
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn confirmation_gate_expires_and_respects_confirm_or_cancel() {
        let mut exec = Executor::new(true);

        // Solicita ação destrutiva -> exige confirmação
        let out = exec
            .execute(Command::SystemPower(PowerAction::Shutdown))
            .unwrap();
        assert!(matches!(out, ExecOutcome::NeedsConfirmation { .. }));
        assert!(exec.gate.is_pending());

        // Expirado -> cancelar
        exec.gate.force_expire_for_test();
        assert!(!exec.gate.is_pending());
        let expired = exec.execute(Command::ConfirmPending).unwrap();
        assert!(matches!(expired, ExecOutcome::Cancelled));

        // Novo pedido -> confirmado dentro do prazo (dry-run)
        exec.execute(Command::SystemPower(PowerAction::Restart))
            .unwrap();
        let confirmed = exec.execute(Command::ConfirmPending).unwrap();
        match confirmed {
            ExecOutcome::Executed(msg) => assert!(msg.contains("dry-run")),
            _ => panic!("esperava Executed em dry-run"),
        }
    }

    #[test]
    fn validates_safe_http_urls_and_blocks_injections() {
        assert!(is_safe_http_url("https://www.twitch.tv"));
        assert!(is_safe_http_url("https://github.com/rust-lang/rust?tab=readme"));
        assert!(is_safe_http_url("http://localhost:8080/dashboard"));

        assert!(!is_safe_http_url("file:///C:/Windows/win.ini"));
        assert!(!is_safe_http_url("javascript:alert(1)"));
        assert!(!is_safe_http_url("https://evil.com\" --remote-debugging-port=9222"));
        assert!(!is_safe_http_url("https://foo bar.com"));
        assert!(!is_safe_http_url("https://user@evil.com"));
    }

    #[test]
    fn builds_safe_steam_run_uri_and_rejects_invalid_app_id() {
        assert_eq!(
            build_steam_run_uri("730").unwrap(),
            "steam://rungameid/730"
        );
        assert!(build_steam_run_uri("").is_err());
        assert!(build_steam_run_uri("abc").is_err());
        assert!(build_steam_run_uri("730 && calc").is_err());
    }
}
