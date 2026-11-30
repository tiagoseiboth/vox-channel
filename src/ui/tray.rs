use std::sync::mpsc::SyncSender;
use std::sync::{Arc, Mutex};

use windows::core::PCWSTR;
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, WPARAM};
use windows::Win32::Graphics::Gdi::{CreateBitmap, DeleteObject};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::RemoteDesktop::{
    WTSRegisterSessionNotification, WTSUnRegisterSessionNotification, NOTIFY_FOR_THIS_SESSION,
};
use windows::Win32::UI::Shell::{
    ShellExecuteW, Shell_NotifyIconW, NIF_ICON, NIF_MESSAGE, NIF_TIP, NIM_ADD, NIM_DELETE,
    NIM_MODIFY, NOTIFYICONDATAW,
};
use windows::Win32::UI::WindowsAndMessaging::{
    AppendMenuW, CreateIconIndirect, CreatePopupMenu, CreateWindowExW, DefWindowProcW,
    DestroyIcon, DestroyMenu, GetCursorPos, GetWindowLongPtrW, PostMessageW, PostQuitMessage,
    RegisterClassW, SetForegroundWindow, SetWindowLongPtrW, TrackPopupMenu, CREATESTRUCTW,
    GWL_USERDATA, HICON, ICONINFO, MF_CHECKED, MF_SEPARATOR, MF_STRING, MF_UNCHECKED,
    SW_SHOWNORMAL, TPM_BOTTOMALIGN, TPM_LEFTALIGN, WM_COMMAND, WM_CREATE, WM_DESTROY,
    WM_RBUTTONUP, WM_WTSSESSION_CHANGE, WNDCLASSW, WTS_SESSION_LOCK, WTS_SESSION_UNLOCK,
};

use crate::config::{config_file_path, is_autostart_enabled, set_autostart};
use crate::hotkey::HotkeyController;
use crate::ui::{UiAction, WM_APP_OPEN_SETTINGS, WM_APP_TRAY_CALLBACK, WM_APP_TRAY_STATE};

const TRAY_CLASS: &str = "VoxChannelTrayMsgClass";

const IDM_SETTINGS: usize = 1001;
const IDM_TOGGLE_TTS: usize = 1002;
const IDM_TOGGLE_COMPETITIVE: usize = 1003;
const IDM_COPY_LAST: usize = 1004;
const IDM_OPEN_CONFIG: usize = 1005;
const IDM_RELOAD_CONFIG: usize = 1006;
const IDM_TOGGLE_AUTOSTART: usize = 1007;
const IDM_QUIT: usize = 1008;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TrayVisualState {
    Idle,
    Listening,
    Error,
}

#[derive(Debug, Clone)]
pub struct TrayStatusSnapshot {
    pub visual: TrayVisualState,
    pub tts_enabled: bool,
    pub competitive_mode: bool,
    pub hotkey_label: String,
    pub has_last_answer: bool,
}

struct TrayInner {
    status: TrayStatusSnapshot,
    actions_tx: SyncSender<UiAction>,
    hotkey_ctrl: HotkeyController,
    on_open_settings: Box<dyn Fn(HWND) + Send>,
    icon_idle: isize,
    icon_listening: isize,
    icon_error: isize,
}

#[derive(Clone)]
pub struct TrayHandle {
    hwnd: isize,
    inner: Arc<Mutex<TrayInner>>,
}

impl TrayHandle {
    pub fn hwnd(&self) -> HWND {
        HWND(self.hwnd as *mut _)
    }

    pub fn update_status(&self, status: TrayStatusSnapshot) {
        if let Ok(mut g) = self.inner.lock() {
            g.status = status;
        }
        unsafe {
            let _ = PostMessageW(
                HWND(self.hwnd as *mut _),
                WM_APP_TRAY_STATE,
                WPARAM(0),
                LPARAM(0),
            );
        }
    }
}

pub fn create_tray_window(
    initial_status: TrayStatusSnapshot,
    actions_tx: SyncSender<UiAction>,
    hotkey_ctrl: HotkeyController,
    on_open_settings: Box<dyn Fn(HWND) + Send>,
) -> TrayHandle {
    let icon_idle = create_circle_icon(0xFF_3B_82_F6); // Azul
    let icon_listening = create_circle_icon(0xFF_22_C5_5E); // Verde
    let icon_error = create_circle_icon(0xFF_EF_44_44); // Vermelho

    let inner = Arc::new(Mutex::new(TrayInner {
        status: initial_status,
        actions_tx,
        hotkey_ctrl,
        on_open_settings,
        icon_idle: icon_idle.0 as isize,
        icon_listening: icon_listening.0 as isize,
        icon_error: icon_error.0 as isize,
    }));

    let cls_name: Vec<u16> = TRAY_CLASS.encode_utf16().chain(std::iter::once(0)).collect();
    let title: Vec<u16> = "VoxChannelTray\0".encode_utf16().collect();

    unsafe {
        let hinst = GetModuleHandleW(None).unwrap_or_default();
        let wc = WNDCLASSW {
            lpfnWndProc: Some(tray_wnd_proc),
            hInstance: hinst.into(),
            lpszClassName: PCWSTR(cls_name.as_ptr()),
            ..Default::default()
        };
        RegisterClassW(&wc);

        let raw_ptr = Arc::into_raw(inner.clone()) as isize;
        let hwnd = CreateWindowExW(
            Default::default(),
            PCWSTR(cls_name.as_ptr()),
            PCWSTR(title.as_ptr()),
            Default::default(),
            0,
            0,
            0,
            0,
            None,
            None,
            hinst,
            Some(raw_ptr as *const _),
        )
        .unwrap_or_default();

        let _ = WTSRegisterSessionNotification(hwnd, NOTIFY_FOR_THIS_SESSION);
        add_or_modify_tray_icon(hwnd, &inner, true);

        TrayHandle {
            hwnd: hwnd.0 as isize,
            inner,
        }
    }
}

unsafe fn add_or_modify_tray_icon(hwnd: HWND, inner: &Arc<Mutex<TrayInner>>, is_add: bool) {
    let g = inner.lock().unwrap();
    let icon_raw = match g.status.visual {
        TrayVisualState::Idle => g.icon_idle,
        TrayVisualState::Listening => g.icon_listening,
        TrayVisualState::Error => g.icon_error,
    };
    let icon = HICON(icon_raw as *mut _);
    let tip_text = format!(
        "VoxChannel ({}) - {}",
        g.status.hotkey_label,
        if g.status.competitive_mode {
            "Modo Competitivo"
        } else {
            "Pronto"
        }
    );
    let mut nid = NOTIFYICONDATAW {
        cbSize: std::mem::size_of::<NOTIFYICONDATAW>() as u32,
        hWnd: hwnd,
        uID: 1,
        uFlags: NIF_MESSAGE | NIF_ICON | NIF_TIP,
        uCallbackMessage: WM_APP_TRAY_CALLBACK,
        hIcon: icon,
        ..Default::default()
    };
    let wide_tip: Vec<u16> = tip_text.encode_utf16().collect();
    let copy_len = wide_tip.len().min(nid.szTip.len() - 1);
    nid.szTip[..copy_len].copy_from_slice(&wide_tip[..copy_len]);
    nid.szTip[copy_len] = 0;

    let _ = Shell_NotifyIconW(if is_add { NIM_ADD } else { NIM_MODIFY }, &nid);
}

unsafe fn remove_tray_icon(hwnd: HWND) {
    let nid = NOTIFYICONDATAW {
        cbSize: std::mem::size_of::<NOTIFYICONDATAW>() as u32,
        hWnd: hwnd,
        uID: 1,
        ..Default::default()
    };
    let _ = Shell_NotifyIconW(NIM_DELETE, &nid);
}

unsafe fn show_context_menu(hwnd: HWND, inner: &Arc<Mutex<TrayInner>>) {
    let status = { inner.lock().unwrap().status.clone() };
    let Ok(menu) = CreatePopupMenu() else {
        return;
    };

    let append = |id: usize, text: &str, checked: Option<bool>| {
        let wide: Vec<u16> = text.encode_utf16().chain(std::iter::once(0)).collect();
        let mut flags = MF_STRING;
        if let Some(c) = checked {
            flags |= if c { MF_CHECKED } else { MF_UNCHECKED };
        }
        let _ = AppendMenuW(menu, flags, id, PCWSTR(wide.as_ptr()));
    };

    append(
        IDM_TOGGLE_TTS,
        "Leitura por voz (TTS)",
        Some(status.tts_enabled),
    );
    append(
        IDM_TOGGLE_COMPETITIVE,
        "Modo Competitivo (só áudio em jogos)",
        Some(status.competitive_mode),
    );
    let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());
    append(IDM_SETTINGS, "Configurações...", None);
    if status.has_last_answer {
        append(IDM_COPY_LAST, "Copiar última resposta", None);
    }
    append(IDM_OPEN_CONFIG, "Abrir config.json", None);
    append(IDM_RELOAD_CONFIG, "Recarregar catálogo", None);
    append(
        IDM_TOGGLE_AUTOSTART,
        "Iniciar com o Windows",
        Some(is_autostart_enabled()),
    );
    let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());
    append(IDM_QUIT, "Sair", None);

    let mut pt = POINT::default();
    let _ = GetCursorPos(&mut pt);
    let _ = SetForegroundWindow(hwnd);
    let _ = TrackPopupMenu(
        menu,
        TPM_LEFTALIGN | TPM_BOTTOMALIGN,
        pt.x,
        pt.y,
        0,
        hwnd,
        None,
    );
    let _ = DestroyMenu(menu);
}

unsafe extern "system" fn tray_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    if msg == WM_CREATE {
        let cs = &*(lparam.0 as *const CREATESTRUCTW);
        SetWindowLongPtrW(hwnd, GWL_USERDATA, cs.lpCreateParams as isize);
        return LRESULT(0);
    }

    let ptr = GetWindowLongPtrW(hwnd, GWL_USERDATA) as *const Mutex<TrayInner>;
    if ptr.is_null() {
        return DefWindowProcW(hwnd, msg, wparam, lparam);
    }
    let inner = Arc::from_raw(ptr);
    let inner_clone = inner.clone();
    let _ = Arc::into_raw(inner);

    match msg {
        WM_APP_TRAY_STATE => {
            add_or_modify_tray_icon(hwnd, &inner_clone, false);
            LRESULT(0)
        }
        WM_APP_TRAY_CALLBACK => {
            let mouse_msg = (lparam.0 & 0xFFFF) as u32;
            if mouse_msg == WM_RBUTTONUP {
                show_context_menu(hwnd, &inner_clone);
            } else if mouse_msg == 0x0203 {
                // WM_LBUTTONDBLCLK -> abre configurações
                let g = inner_clone.lock().unwrap();
                (g.on_open_settings)(hwnd);
            }
            LRESULT(0)
        }
        WM_APP_OPEN_SETTINGS => {
            let g = inner_clone.lock().unwrap();
            (g.on_open_settings)(hwnd);
            LRESULT(0)
        }
        WM_WTSSESSION_CHANGE => {
            let ev = wparam.0 as u32;
            if ev == WTS_SESSION_LOCK || ev == WTS_SESSION_UNLOCK {
                inner_clone.lock().unwrap().hotkey_ctrl.reset();
            }
            LRESULT(0)
        }
        WM_COMMAND => {
            let id = wparam.0 & 0xFFFF;
            let tx = inner_clone.lock().unwrap().actions_tx.clone();
            match id {
                IDM_SETTINGS => {
                    let g = inner_clone.lock().unwrap();
                    (g.on_open_settings)(hwnd);
                }
                IDM_TOGGLE_TTS => {
                    let _ = tx.try_send(UiAction::ToggleTts);
                }
                IDM_TOGGLE_COMPETITIVE => {
                    let _ = tx.try_send(UiAction::ToggleCompetitive);
                }
                IDM_COPY_LAST => {
                    let _ = tx.try_send(UiAction::CopyLastAnswer);
                }
                IDM_OPEN_CONFIG => {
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
                IDM_RELOAD_CONFIG => {
                    let _ = tx.try_send(UiAction::ReloadConfig);
                }
                IDM_TOGGLE_AUTOSTART => {
                    let cur = is_autostart_enabled();
                    if let Err(e) = set_autostart(!cur) {
                        crate::logging::warn(&format!("Falha ao alternar autostart: {e}"));
                    }
                }
                IDM_QUIT => {
                    let _ = tx.try_send(UiAction::Quit);
                    PostQuitMessage(0);
                }
                _ => {}
            }
            LRESULT(0)
        }
        WM_DESTROY => {
            let _ = WTSUnRegisterSessionNotification(hwnd);
            remove_tray_icon(hwnd);
            let g = inner_clone.lock().unwrap();
            let _ = DestroyIcon(HICON(g.icon_idle as *mut _));
            let _ = DestroyIcon(HICON(g.icon_listening as *mut _));
            let _ = DestroyIcon(HICON(g.icon_error as *mut _));
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}

fn create_circle_icon(argb: u32) -> HICON {
    let w = 32usize;
    let h = 32usize;
    let mut pixels = vec![0u32; w * h];
    let cx = 15.5f32;
    let cy = 15.5f32;
    let r2 = 12.5f32 * 12.5f32;
    let inner_r2 = 5.0f32 * 5.0f32;

    for y in 0..h {
        for x in 0..w {
            let dx = x as f32 - cx;
            let dy = y as f32 - cy;
            let d2 = dx * dx + dy * dy;
            if d2 <= r2 {
                pixels[y * w + x] = if d2 <= inner_r2 { 0xFF_FF_FF_FF } else { argb };
            }
        }
    }

    let mask_bytes = vec![0u8; (w * h) / 8];
    unsafe {
        let color_bmp = CreateBitmap(
            w as i32,
            h as i32,
            1,
            32,
            Some(pixels.as_ptr().cast()),
        );
        let mask_bmp = CreateBitmap(
            w as i32,
            h as i32,
            1,
            1,
            Some(mask_bytes.as_ptr().cast()),
        );
        let info = ICONINFO {
            fIcon: true.into(),
            xHotspot: 0,
            yHotspot: 0,
            hbmMask: mask_bmp,
            hbmColor: color_bmp,
        };
        let icon = CreateIconIndirect(&info).unwrap_or_default();
        let _ = DeleteObject(color_bmp);
        let _ = DeleteObject(mask_bmp);
        icon
    }
}
