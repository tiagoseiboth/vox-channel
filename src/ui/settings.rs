use std::sync::mpsc::SyncSender;
use std::sync::{Arc, Mutex, OnceLock};

use windows::core::PCWSTR;
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::Graphics::Gdi::{
    CreateFontW, GetStockObject, COLOR_WINDOW, DEFAULT_CHARSET, DEFAULT_PITCH, FF_SWISS,
    FW_NORMAL, HBRUSH, HFONT, OUT_DEFAULT_PRECIS, CLEARTYPE_QUALITY, CLIP_DEFAULT_PRECIS,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Shell::ShellExecuteW;
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, GetDlgItem, GetWindowLongPtrW,
    GetWindowTextLengthW, GetWindowTextW, RegisterClassW, SendMessageW, SetForegroundWindow,
    SetWindowLongPtrW, SetWindowTextW, ShowWindow, BM_GETCHECK, BM_SETCHECK, BS_AUTOCHECKBOX,
    BS_DEFPUSHBUTTON, BS_PUSHBUTTON, CBS_DROPDOWNLIST, CREATESTRUCTW, ES_AUTOHSCROLL,
    ES_PASSWORD, GWL_USERDATA, SW_SHOWNORMAL, WM_CLOSE, WM_COMMAND, WM_CREATE, WM_DESTROY,
    WM_SETFONT, WNDCLASSW, WS_BORDER, WS_CAPTION, WS_CHILD, WS_SYSMENU, WS_TABSTOP, WS_VISIBLE,
};

use crate::audio::list_input_devices;
use crate::config::{
    config_file_path, is_autostart_enabled, secrets_file_path, set_autostart, AppConfig,
    HotkeyConfig,
};
use crate::hotkey::HotkeyController;
use crate::secrets::{load_api_key, save_api_key};
use crate::ui::UiAction;

const SETTINGS_CLASS: &str = "VoxChannelSettingsClass";

const IDC_HOTKEY_LABEL: i32 = 101;
const IDC_BTN_CAPTURE: i32 = 102;
const IDC_COMBO_MIC: i32 = 103;
const IDC_COMBO_WHISPER: i32 = 104;
const IDC_EDIT_THREADS: i32 = 105;
const IDC_EDIT_IDLE: i32 = 106;
const IDC_EDIT_API_KEY: i32 = 107;
const IDC_COMBO_GEMINI: i32 = 108;
const IDC_COMBO_TTS_VOICE: i32 = 109;
const IDC_CHK_BEEPS: i32 = 110;
const IDC_CHK_TTS: i32 = 111;
const IDC_CHK_COMPETITIVE: i32 = 112;
const IDC_CHK_AUTOSTART: i32 = 113;
const IDC_BTN_OPEN_JSON: i32 = 114;
const IDC_BTN_SAVE: i32 = 115;
const IDC_BTN_CANCEL: i32 = 116;

const CB_ADDSTRING: u32 = 0x0143;
const CB_GETCURSEL: u32 = 0x0147;
const CB_SETCURSEL: u32 = 0x014E;
const CB_GETLBTEXT: u32 = 0x0148;
const CB_GETLBTEXTLEN: u32 = 0x0149;

static ACTIVE_SETTINGS_HWND: OnceLock<Mutex<Option<isize>>> = OnceLock::new();

pub struct SettingsState {
    config: Arc<Mutex<AppConfig>>,
    pending_hotkey: HotkeyConfig,
    hotkey_ctrl: HotkeyController,
    actions_tx: SyncSender<UiAction>,
    font: HFONT,
}

pub fn open_settings_window(
    config: Arc<Mutex<AppConfig>>,
    hotkey_ctrl: HotkeyController,
    actions_tx: SyncSender<UiAction>,
) {
    let lock = ACTIVE_SETTINGS_HWND.get_or_init(|| Mutex::new(None));
    if let Ok(g) = lock.lock() {
        if let Some(raw) = *g {
            let hwnd = HWND(raw as *mut _);
            unsafe {
                let _ = ShowWindow(hwnd, SW_SHOWNORMAL);
                let _ = SetForegroundWindow(hwnd);
            }
            return;
        }
    }

    let cls_name: Vec<u16> = SETTINGS_CLASS.encode_utf16().chain(std::iter::once(0)).collect();
    let title: Vec<u16> = "VoxChannel — Configurações\0".encode_utf16().collect();

    let pending_hotkey = config.lock().unwrap().hotkey.clone();
    let font = unsafe { create_settings_font() };
    let state = Box::new(SettingsState {
        config,
        pending_hotkey,
        hotkey_ctrl,
        actions_tx,
        font,
    });

    unsafe {
        let hinst = GetModuleHandleW(None).unwrap_or_default();
        let wc = WNDCLASSW {
            lpfnWndProc: Some(settings_wnd_proc),
            hInstance: hinst.into(),
            hbrBackground: HBRUSH((COLOR_WINDOW.0 + 1) as *mut _),
            lpszClassName: PCWSTR(cls_name.as_ptr()),
            ..Default::default()
        };
        RegisterClassW(&wc);

        let raw = Box::into_raw(state);
        if let Ok(hwnd) = CreateWindowExW(
            Default::default(),
            PCWSTR(cls_name.as_ptr()),
            PCWSTR(title.as_ptr()),
            WS_CAPTION | WS_SYSMENU | WS_VISIBLE,
            240,
            160,
            520,
            535,
            None,
            None,
            hinst,
            Some(raw.cast()),
        ) {
            if let Ok(mut g) = lock.lock() {
                *g = Some(hwnd.0 as isize);
            }
            let _ = ShowWindow(hwnd, SW_SHOWNORMAL);
            let _ = SetForegroundWindow(hwnd);
        }
    }
}

pub fn update_captured_hotkey_if_open(hk: &HotkeyConfig) {
    let Some(lock) = ACTIVE_SETTINGS_HWND.get() else {
        return;
    };
    let Ok(g) = lock.lock() else {
        return;
    };
    let Some(raw) = *g else {
        return;
    };
    let hwnd = HWND(raw as *mut _);
    unsafe {
        let ptr = GetWindowLongPtrW(hwnd, GWL_USERDATA) as *mut SettingsState;
        if !ptr.is_null() {
            (*ptr).pending_hotkey = hk.clone();
        }
        if let Ok(lbl) = GetDlgItem(hwnd, IDC_HOTKEY_LABEL) {
            let w: Vec<u16> = hk.display_label().encode_utf16().chain(std::iter::once(0)).collect();
            let _ = SetWindowTextW(lbl, PCWSTR(w.as_ptr()));
        }
        if let Ok(btn) = GetDlgItem(hwnd, IDC_BTN_CAPTURE) {
            let w: Vec<u16> = "Capturar Atalho\0".encode_utf16().collect();
            let _ = SetWindowTextW(btn, PCWSTR(w.as_ptr()));
        }
    }
}

unsafe fn create_settings_font() -> HFONT {
    let face: Vec<u16> = "Segoe UI\0".encode_utf16().collect();
    CreateFontW(
        16,
        0,
        0,
        0,
        FW_NORMAL.0 as i32,
        0,
        0,
        0,
        DEFAULT_CHARSET.0 as u32,
        OUT_DEFAULT_PRECIS.0 as u32,
        CLIP_DEFAULT_PRECIS.0 as u32,
        CLEARTYPE_QUALITY.0 as u32,
        (DEFAULT_PITCH.0 | FF_SWISS.0) as u32,
        PCWSTR(face.as_ptr()),
    )
}

unsafe fn spawn_ctrl(
    parent: HWND,
    class: &str,
    text: &str,
    style: u32,
    rect: [i32; 4],
    id: i32,
    font: HFONT,
) -> HWND {
    let cls: Vec<u16> = class.encode_utf16().chain(std::iter::once(0)).collect();
    let txt: Vec<u16> = text.encode_utf16().chain(std::iter::once(0)).collect();
    let ctrl = CreateWindowExW(
        Default::default(),
        PCWSTR(cls.as_ptr()),
        PCWSTR(txt.as_ptr()),
        windows::Win32::UI::WindowsAndMessaging::WINDOW_STYLE(WS_CHILD.0 | WS_VISIBLE.0 | style),
        rect[0],
        rect[1],
        rect[2],
        rect[3],
        parent,
        windows::Win32::UI::WindowsAndMessaging::HMENU(id as isize as *mut _),
        GetModuleHandleW(None).unwrap_or_default(),
        None,
    )
    .unwrap_or_default();

    let _ = SendMessageW(ctrl, WM_SETFONT, WPARAM(font.0 as usize), LPARAM(1));
    ctrl
}

unsafe fn build_controls(hwnd: HWND, st: &SettingsState) {
    let cfg = st.config.lock().unwrap().clone();
    let f = st.font;

    spawn_ctrl(hwnd, "STATIC", "Atalho Push-to-talk:", 0, [18, 20, 150, 22], 0, f);
    spawn_ctrl(
        hwnd,
        "STATIC",
        &cfg.hotkey.display_label(),
        WS_BORDER.0,
        [175, 18, 170, 24],
        IDC_HOTKEY_LABEL,
        f,
    );
    spawn_ctrl(
        hwnd,
        "BUTTON",
        "Capturar Atalho",
        (BS_PUSHBUTTON as u32) | WS_TABSTOP.0,
        [355, 16, 130, 28],
        IDC_BTN_CAPTURE,
        f,
    );

    spawn_ctrl(hwnd, "STATIC", "Microfone:", 0, [18, 60, 150, 22], 0, f);
    let combo_mic = spawn_ctrl(
        hwnd,
        "COMBOBOX",
        "",
        (CBS_DROPDOWNLIST as u32) | WS_TABSTOP.0,
        [175, 58, 310, 180],
        IDC_COMBO_MIC,
        f,
    );
    combo_add(combo_mic, "(Padrão do Windows)");
    let mut mic_sel = 0usize;
    for (idx, dev) in list_input_devices().into_iter().enumerate() {
        combo_add(combo_mic, &dev);
        if cfg.audio.input_device_id.as_deref() == Some(dev.as_str()) {
            mic_sel = idx + 1;
        }
    }
    let _ = SendMessageW(combo_mic, CB_SETCURSEL, WPARAM(mic_sel), LPARAM(0));

    spawn_ctrl(hwnd, "STATIC", "Modelo Whisper:", 0, [18, 100, 150, 22], 0, f);
    let combo_w = spawn_ctrl(
        hwnd,
        "COMBOBOX",
        "",
        (CBS_DROPDOWNLIST as u32) | WS_TABSTOP.0,
        [175, 98, 310, 120],
        IDC_COMBO_WHISPER,
        f,
    );
    let w_models = ["ggml-base-q5_1.bin", "ggml-small-q5_1.bin"];
    let mut w_sel = 0usize;
    for (i, m) in w_models.iter().enumerate() {
        combo_add(combo_w, m);
        if cfg.whisper.model == *m {
            w_sel = i;
        }
    }
    let _ = SendMessageW(combo_w, CB_SETCURSEL, WPARAM(w_sel), LPARAM(0));

    spawn_ctrl(hwnd, "STATIC", "Threads CPU Whisper:", 0, [18, 140, 150, 22], 0, f);
    spawn_ctrl(
        hwnd,
        "EDIT",
        &cfg.whisper.threads.to_string(),
        WS_BORDER.0 | WS_TABSTOP.0,
        [175, 138, 80, 24],
        IDC_EDIT_THREADS,
        f,
    );

    spawn_ctrl(hwnd, "STATIC", "Idle unload (seg):", 0, [270, 140, 130, 22], 0, f);
    spawn_ctrl(
        hwnd,
        "EDIT",
        &cfg.whisper.idle_unload_secs.to_string(),
        WS_BORDER.0 | WS_TABSTOP.0,
        [405, 138, 80, 24],
        IDC_EDIT_IDLE,
        f,
    );

    spawn_ctrl(hwnd, "STATIC", "Chave API Gemini:", 0, [18, 180, 150, 22], 0, f);
    let existing_key = load_api_key(&secrets_file_path())
        .ok()
        .flatten()
        .unwrap_or_default();
    spawn_ctrl(
        hwnd,
        "EDIT",
        &existing_key,
        WS_BORDER.0 | WS_TABSTOP.0 | (ES_PASSWORD as u32) | (ES_AUTOHSCROLL as u32),
        [175, 178, 310, 24],
        IDC_EDIT_API_KEY,
        f,
    );

    spawn_ctrl(hwnd, "STATIC", "Modelo Gemini:", 0, [18, 220, 150, 22], 0, f);
    let combo_g = spawn_ctrl(
        hwnd,
        "COMBOBOX",
        "",
        (CBS_DROPDOWNLIST as u32) | WS_TABSTOP.0,
        [175, 218, 310, 120],
        IDC_COMBO_GEMINI,
        f,
    );
    let g_models = ["gemini-4-hydrogen", "gemini-3.5-flash-lite", "gemini-4-neon"];
    let mut g_sel = 0usize;
    for (i, m) in g_models.iter().enumerate() {
        combo_add(combo_g, m);
        if cfg.gemini.model == *m {
            g_sel = i;
        }
    }
    let _ = SendMessageW(combo_g, CB_SETCURSEL, WPARAM(g_sel), LPARAM(0));

    spawn_ctrl(hwnd, "STATIC", "Voz TTS (Gemini):", 0, [18, 260, 150, 22], 0, f);
    let combo_voice = spawn_ctrl(
        hwnd,
        "COMBOBOX",
        "",
        (CBS_DROPDOWNLIST as u32) | WS_TABSTOP.0,
        [175, 258, 310, 180],
        IDC_COMBO_TTS_VOICE,
        f,
    );
    let mut v_options: Vec<String> = crate::tts::SETTINGS_VOICE_OPTIONS
        .iter()
        .map(|s| (*s).to_string())
        .collect();
    let current_voice_label = if cfg.tts.provider.eq_ignore_ascii_case("windows") {
        crate::tts::WINDOWS_OFFLINE_VOICE_LABEL.to_string()
    } else {
        cfg.tts.voice.clone()
    };
    if !v_options
        .iter()
        .any(|v| v.eq_ignore_ascii_case(&current_voice_label))
    {
        v_options.insert(0, current_voice_label.clone());
    }
    let mut v_sel = 0usize;
    for (i, opt) in v_options.iter().enumerate() {
        combo_add(combo_voice, opt);
        if opt.eq_ignore_ascii_case(&current_voice_label) {
            v_sel = i;
        }
    }
    let _ = SendMessageW(combo_voice, CB_SETCURSEL, WPARAM(v_sel), LPARAM(0));

    let chk1 = spawn_ctrl(
        hwnd,
        "BUTTON",
        "Tocar beeps de escuta",
        (BS_AUTOCHECKBOX as u32) | WS_TABSTOP.0,
        [18, 302, 240, 24],
        IDC_CHK_BEEPS,
        f,
    );
    set_check(chk1, cfg.feedback.beeps_enabled);

    let chk2 = spawn_ctrl(
        hwnd,
        "BUTTON",
        "Ler respostas em voz alta (TTS)",
        (BS_AUTOCHECKBOX as u32) | WS_TABSTOP.0,
        [265, 302, 230, 24],
        IDC_CHK_TTS,
        f,
    );
    set_check(chk2, cfg.feedback.tts_enabled);

    let chk3 = spawn_ctrl(
        hwnd,
        "BUTTON",
        "Modo Competitivo (só áudio em jogos 180+ Hz)",
        (BS_AUTOCHECKBOX as u32) | WS_TABSTOP.0,
        [18, 334, 460, 24],
        IDC_CHK_COMPETITIVE,
        f,
    );
    set_check(chk3, cfg.feedback.competitive_audio_only_in_games);

    let chk4 = spawn_ctrl(
        hwnd,
        "BUTTON",
        "Iniciar junto com o Windows",
        (BS_AUTOCHECKBOX as u32) | WS_TABSTOP.0,
        [18, 366, 320, 24],
        IDC_CHK_AUTOSTART,
        f,
    );
    set_check(chk4, is_autostart_enabled());

    spawn_ctrl(
        hwnd,
        "BUTTON",
        "Abrir config.json",
        (BS_PUSHBUTTON as u32) | WS_TABSTOP.0,
        [18, 438, 145, 32],
        IDC_BTN_OPEN_JSON,
        f,
    );
    spawn_ctrl(
        hwnd,
        "BUTTON",
        "Salvar",
        (BS_DEFPUSHBUTTON as u32) | WS_TABSTOP.0,
        [280, 438, 98, 32],
        IDC_BTN_SAVE,
        f,
    );
    spawn_ctrl(
        hwnd,
        "BUTTON",
        "Cancelar",
        (BS_PUSHBUTTON as u32) | WS_TABSTOP.0,
        [388, 438, 98, 32],
        IDC_BTN_CANCEL,
        f,
    );
}

unsafe fn combo_add(combo: HWND, text: &str) {
    let wide: Vec<u16> = text.encode_utf16().chain(std::iter::once(0)).collect();
    let _ = SendMessageW(combo, CB_ADDSTRING, WPARAM(0), LPARAM(wide.as_ptr() as isize));
}

unsafe fn combo_selected_text(hwnd: HWND, id: i32) -> Option<String> {
    let combo = GetDlgItem(hwnd, id).ok()?;
    let idx = SendMessageW(combo, CB_GETCURSEL, WPARAM(0), LPARAM(0)).0;
    if idx < 0 {
        return None;
    }
    let len = SendMessageW(combo, CB_GETLBTEXTLEN, WPARAM(idx as usize), LPARAM(0)).0;
    if len <= 0 {
        return None;
    }
    let mut buf = vec![0u16; (len + 1) as usize];
    let _ = SendMessageW(
        combo,
        CB_GETLBTEXT,
        WPARAM(idx as usize),
        LPARAM(buf.as_mut_ptr() as isize),
    );
    Some(String::from_utf16_lossy(&buf[..len as usize]))
}

unsafe fn set_check(btn: HWND, checked: bool) {
    let _ = SendMessageW(
        btn,
        BM_SETCHECK,
        WPARAM(if checked { 1 } else { 0 }),
        LPARAM(0),
    );
}

unsafe fn is_checked(hwnd: HWND, id: i32) -> bool {
    let Ok(btn) = GetDlgItem(hwnd, id) else {
        return false;
    };
    SendMessageW(btn, BM_GETCHECK, WPARAM(0), LPARAM(0)).0 == 1
}

unsafe fn read_edit_text(hwnd: HWND, id: i32) -> String {
    let Ok(ctrl) = GetDlgItem(hwnd, id) else {
        return String::new();
    };
    let len = GetWindowTextLengthW(ctrl);
    if len <= 0 {
        return String::new();
    }
    let mut buf = vec![0u16; (len + 1) as usize];
    let n = GetWindowTextW(ctrl, &mut buf);
    String::from_utf16_lossy(&buf[..n.max(0) as usize])
}

unsafe extern "system" fn settings_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    if msg == WM_CREATE {
        let cs = &*(lparam.0 as *const CREATESTRUCTW);
        let ptr = cs.lpCreateParams as *mut SettingsState;
        SetWindowLongPtrW(hwnd, GWL_USERDATA, ptr as isize);
        build_controls(hwnd, &*ptr);
        return LRESULT(0);
    }

    let ptr = GetWindowLongPtrW(hwnd, GWL_USERDATA) as *mut SettingsState;
    if ptr.is_null() {
        return DefWindowProcW(hwnd, msg, wparam, lparam);
    }

    match msg {
        WM_COMMAND => {
            let id = (wparam.0 & 0xFFFF) as i32;
            let st = &mut *ptr;
            match id {
                IDC_BTN_CAPTURE => {
                    st.hotkey_ctrl.set_capturing(true);
                    if let Ok(btn) = GetDlgItem(hwnd, IDC_BTN_CAPTURE) {
                        let w: Vec<u16> = "Pressione o combo...\0".encode_utf16().collect();
                        let _ = SetWindowTextW(btn, PCWSTR(w.as_ptr()));
                    }
                }
                IDC_BTN_OPEN_JSON => {
                    let path = config_file_path();
                    let op: Vec<u16> = "open\0".encode_utf16().collect();
                    let file: Vec<u16> = path
                        .to_string_lossy()
                        .encode_utf16()
                        .chain(std::iter::once(0))
                        .collect();
                    let _ = ShellExecuteW(
                        hwnd,
                        PCWSTR(op.as_ptr()),
                        PCWSTR(file.as_ptr()),
                        PCWSTR::null(),
                        PCWSTR::null(),
                        SW_SHOWNORMAL,
                    );
                }
                IDC_BTN_SAVE => {
                    {
                        let mut cfg = st.config.lock().unwrap();
                        cfg.hotkey = st.pending_hotkey.clone();
                        cfg.audio.input_device_id = combo_selected_text(hwnd, IDC_COMBO_MIC)
                            .filter(|s| s != "(Padrão do Windows)");
                        if let Some(wm) = combo_selected_text(hwnd, IDC_COMBO_WHISPER) {
                            cfg.whisper.model = wm;
                        }
                        if let Ok(t) = read_edit_text(hwnd, IDC_EDIT_THREADS).trim().parse::<usize>() {
                            cfg.whisper.threads = t.clamp(1, 12);
                        }
                        if let Ok(idle) = read_edit_text(hwnd, IDC_EDIT_IDLE).trim().parse::<u64>() {
                            cfg.whisper.idle_unload_secs = idle;
                        }
                        if let Some(gm) = combo_selected_text(hwnd, IDC_COMBO_GEMINI) {
                            cfg.gemini.model = gm;
                        }
                        if let Some(voice) = combo_selected_text(hwnd, IDC_COMBO_TTS_VOICE) {
                            if voice == crate::tts::WINDOWS_OFFLINE_VOICE_LABEL {
                                cfg.tts.provider = "windows".to_string();
                            } else {
                                cfg.tts.provider = "gemini".to_string();
                                cfg.tts.voice = voice;
                            }
                        }
                        cfg.feedback.beeps_enabled = is_checked(hwnd, IDC_CHK_BEEPS);
                        cfg.feedback.tts_enabled = is_checked(hwnd, IDC_CHK_TTS);
                        cfg.feedback.competitive_audio_only_in_games =
                            is_checked(hwnd, IDC_CHK_COMPETITIVE);

                        let _ = cfg.save(&config_file_path());
                        st.hotkey_ctrl.update_config(cfg.hotkey.clone());
                    }

                    let api_key = read_edit_text(hwnd, IDC_EDIT_API_KEY);
                    if let Err(e) = save_api_key(&secrets_file_path(), &api_key) {
                        crate::logging::error(&format!("Falha ao salvar chave DPAPI: {e}"));
                    }
                    let want_autostart = is_checked(hwnd, IDC_CHK_AUTOSTART);
                    if want_autostart != is_autostart_enabled() {
                        let _ = set_autostart(want_autostart);
                    }

                    let _ = st.actions_tx.try_send(UiAction::ReloadConfig);
                    let _ = DestroyWindow(hwnd);
                }
                IDC_BTN_CANCEL => {
                    st.hotkey_ctrl.set_capturing(false);
                    let _ = DestroyWindow(hwnd);
                }
                _ => {}
            }
            LRESULT(0)
        }
        WM_CLOSE => {
            (*ptr).hotkey_ctrl.set_capturing(false);
            let _ = DestroyWindow(hwnd);
            LRESULT(0)
        }
        WM_DESTROY => {
            if let Some(lock) = ACTIVE_SETTINGS_HWND.get() {
                if let Ok(mut g) = lock.lock() {
                    *g = None;
                }
            }
            let boxed = Box::from_raw(ptr);
            let _ = windows::Win32::Graphics::Gdi::DeleteObject(boxed.font);
            SetWindowLongPtrW(hwnd, GWL_USERDATA, 0);
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}

#[allow(dead_code)]
fn _unused_stock() {
    unsafe {
        let _ = GetStockObject(Default::default());
    }
}
