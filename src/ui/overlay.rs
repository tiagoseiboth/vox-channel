use std::ptr::null_mut;
use std::sync::mpsc::SyncSender;
use std::sync::{Arc, Mutex};

use windows::core::PCWSTR;
use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{
    BeginPaint, CreateFontW, CreatePen, CreateSolidBrush, DeleteObject, DrawTextW, EndPaint,
    FillRect, InvalidateRect, MonitorFromWindow, RoundRect, SelectObject, SetBkMode, SetTextColor,
    CLEARTYPE_QUALITY, CLIP_DEFAULT_PRECIS, DEFAULT_CHARSET, DEFAULT_PITCH, DT_CALCRECT,
    DT_LEFT, DT_WORDBREAK, FF_SWISS, FW_BOLD, FW_NORMAL, GetMonitorInfoW, MONITORINFO,
    MONITOR_DEFAULTTONEAREST, OUT_DEFAULT_PRECIS, PAINTSTRUCT, PS_SOLID, TRANSPARENT,
};
use windows::Win32::System::DataExchange::{
    CloseClipboard, EmptyClipboard, OpenClipboard, SetClipboardData,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Memory::{GlobalAlloc, GlobalLock, GlobalUnlock, GMEM_MOVEABLE};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    TrackMouseEvent, TME_LEAVE, TRACKMOUSEEVENT,
};
use windows::Win32::UI::Shell::{
    SHQueryUserNotificationState, QUERY_USER_NOTIFICATION_STATE, QUNS_RUNNING_D3D_FULL_SCREEN,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, GetClassNameW, GetForegroundWindow, GetWindowLongPtrW,
    GetWindowRect, KillTimer, PostMessageW, RegisterClassW, SetTimer, SetWindowLongPtrW,
    SetWindowPos, ShowWindow, CREATESTRUCTW, GWL_EXSTYLE, GWL_USERDATA, HWND_TOPMOST,
    SWP_NOACTIVATE, SWP_SHOWWINDOW, SW_HIDE, WM_CREATE, WM_LBUTTONDOWN, WM_MOUSEMOVE,
    WM_NCHITTEST, WM_PAINT, WM_TIMER, WNDCLASSW, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW,
    WS_EX_TOPMOST, WS_EX_TRANSPARENT, WS_POPUP,
};

use crate::ui::{UiAction, WM_APP_OVERLAY_UPDATE};

const OVERLAY_CLASS: &str = "VoxChannelOverlayClass";
const TIMER_AUTOHIDE: usize = 1;
const CF_UNICODETEXT_VAL: u32 = 13;
const WM_MOUSELEAVE: u32 = 0x02A3;

#[derive(Debug, Clone)]
pub enum OverlayState {
    Hidden,
    Listening { hotkey_label: String },
    Processing,
    CommandSuccess(String),
    Answer { question: String, text: String },
    NeedsConfirmation { description: String },
    Error(String),
}

struct OverlayInner {
    state: OverlayState,
    competitive_mode: bool,
    last_answer: Option<String>,
    copy_rect: RECT,
    close_rect: RECT,
    confirm_rect: RECT,
    cancel_rect: RECT,
    hovered: bool,
    actions_tx: SyncSender<UiAction>,
}

#[derive(Clone)]
pub struct OverlayHandle {
    hwnd: isize,
    inner: Arc<Mutex<OverlayInner>>,
}

impl OverlayHandle {
    pub fn show_state(&self, state: OverlayState, competitive_mode: bool) {
        if let Ok(mut g) = self.inner.lock() {
            if let OverlayState::Answer { text, .. } = &state {
                g.last_answer = Some(text.clone());
            }
            g.state = state;
            g.competitive_mode = competitive_mode;
        }
        unsafe {
            let _ = PostMessageW(
                HWND(self.hwnd as *mut _),
                WM_APP_OVERLAY_UPDATE,
                WPARAM(0),
                LPARAM(0),
            );
        }
    }

    pub fn last_answer(&self) -> Option<String> {
        self.inner
            .lock()
            .ok()
            .and_then(|g| g.last_answer.clone())
    }
}

pub fn create_overlay_window(actions_tx: SyncSender<UiAction>) -> OverlayHandle {
    let inner = Arc::new(Mutex::new(OverlayInner {
        state: OverlayState::Hidden,
        competitive_mode: false,
        last_answer: None,
        copy_rect: RECT::default(),
        close_rect: RECT::default(),
        confirm_rect: RECT::default(),
        cancel_rect: RECT::default(),
        hovered: false,
        actions_tx,
    }));

    let cls_name: Vec<u16> = OVERLAY_CLASS.encode_utf16().chain(std::iter::once(0)).collect();
    let title: Vec<u16> = "VoxChannel Overlay\0".encode_utf16().collect();

    unsafe {
        let hinst = GetModuleHandleW(None).unwrap_or_default();
        let wc = WNDCLASSW {
            lpfnWndProc: Some(overlay_wnd_proc),
            hInstance: hinst.into(),
            lpszClassName: PCWSTR(cls_name.as_ptr()),
            ..Default::default()
        };
        RegisterClassW(&wc);

        let raw_ptr = Arc::into_raw(inner.clone()) as isize;
        let hwnd = CreateWindowExW(
            WS_EX_TOPMOST | WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW | WS_EX_TRANSPARENT,
            PCWSTR(cls_name.as_ptr()),
            PCWSTR(title.as_ptr()),
            WS_POPUP,
            0,
            0,
            340,
            64,
            None,
            None,
            hinst,
            Some(raw_ptr as *const _),
        )
        .unwrap_or_default();

        let _ = ShowWindow(hwnd, SW_HIDE);
        OverlayHandle {
            hwnd: hwnd.0 as isize,
            inner,
        }
    }
}

pub fn copy_text_to_clipboard(text: &str) -> bool {
    let wide: Vec<u16> = text.encode_utf16().chain(std::iter::once(0)).collect();
    let bytes = wide.len() * 2;
    unsafe {
        if OpenClipboard(None).is_err() {
            return false;
        }
        let _ = EmptyClipboard();
        let Ok(hmem) = GlobalAlloc(GMEM_MOVEABLE, bytes) else {
            let _ = CloseClipboard();
            return false;
        };
        let ptr = GlobalLock(hmem) as *mut u16;
        if ptr.is_null() {
            let _ = CloseClipboard();
            return false;
        }
        std::ptr::copy_nonoverlapping(wide.as_ptr(), ptr, wide.len());
        let _ = GlobalUnlock(hmem);
        let ok = SetClipboardData(CF_UNICODETEXT_VAL, windows::Win32::Foundation::HANDLE(hmem.0)).is_ok();
        let _ = CloseClipboard();
        ok
    }
}

fn should_suppress_for_fullscreen(competitive_mode: bool) -> bool {
    unsafe {
        if let Ok(state) = SHQueryUserNotificationState() {
            if state == QUNS_RUNNING_D3D_FULL_SCREEN {
                return true;
            }
            if competitive_mode && state != QUERY_USER_NOTIFICATION_STATE(5) && is_foreground_fullscreen() {
                return true;
            }
        } else if competitive_mode && is_foreground_fullscreen() {
            return true;
        }
    }
    false
}

fn is_foreground_fullscreen() -> bool {
    unsafe {
        let fg = GetForegroundWindow();
        if fg.0.is_null() {
            return false;
        }
        let mut cls = [0u16; 64];
        let n = GetClassNameW(fg, &mut cls);
        if n > 0 {
            let cname = String::from_utf16_lossy(&cls[..n as usize]);
            if cname == "Progman" || cname == "WorkerW" || cname == "Shell_TrayWnd" {
                return false;
            }
        }
        let mut wr = RECT::default();
        if GetWindowRect(fg, &mut wr).is_err() {
            return false;
        }
        let hmon = MonitorFromWindow(fg, MONITOR_DEFAULTTONEAREST);
        let mut mi = MONITORINFO {
            cbSize: std::mem::size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        if !GetMonitorInfoW(hmon, &mut mi).as_bool() {
            return false;
        }
        let mr = mi.rcMonitor;
        wr.left <= mr.left && wr.top <= mr.top && wr.right >= mr.right && wr.bottom >= mr.bottom
    }
}

unsafe fn apply_overlay_update(hwnd: HWND, inner: &Arc<Mutex<OverlayInner>>) {
    let _ = KillTimer(hwnd, TIMER_AUTOHIDE);

    let (state, competitive) = {
        let g = inner.lock().unwrap();
        (g.state.clone(), g.competitive_mode)
    };

    if matches!(state, OverlayState::Hidden) || should_suppress_for_fullscreen(competitive) {
        let _ = ShowWindow(hwnd, SW_HIDE);
        return;
    }

    let (width, height, click_through, auto_hide_ms): (i32, i32, bool, Option<u32>) = match &state {
        OverlayState::Hidden => return,
        OverlayState::Listening { .. } => (250, 48, true, None),
        OverlayState::Processing => (240, 48, true, None),
        OverlayState::CommandSuccess(msg) => {
            let h = measure_text_height(msg, 340) + 34;
            (380, h.clamp(56, 140), true, Some(4000))
        }
        OverlayState::Error(msg) => {
            let h = measure_text_height(msg, 360) + 40;
            (400, h.clamp(64, 180), true, Some(6000))
        }
        OverlayState::Answer { text, .. } => {
            let h = measure_text_height(text, 390) + 84;
            (430, h.clamp(110, 360), false, Some(12_000))
        }
        OverlayState::NeedsConfirmation { description } => {
            let h = measure_text_height(description, 360) + 92;
            (400, h.clamp(116, 200), false, Some(8000))
        }
    };

    // Alterna click-through sem roubar foco
    let cur_ex = GetWindowLongPtrW(hwnd, GWL_EXSTYLE) as u32;
    let new_ex = if click_through {
        cur_ex | WS_EX_TRANSPARENT.0
    } else {
        cur_ex & !WS_EX_TRANSPARENT.0
    };
    if new_ex != cur_ex {
        SetWindowLongPtrW(hwnd, GWL_EXSTYLE, new_ex as isize);
    }

    // Posiciona no canto superior direito do monitor ativo
    let fg = GetForegroundWindow();
    let hmon = MonitorFromWindow(fg, MONITOR_DEFAULTTONEAREST);
    let mut mi = MONITORINFO {
        cbSize: std::mem::size_of::<MONITORINFO>() as u32,
        ..Default::default()
    };
    let (x, y) = if GetMonitorInfoW(hmon, &mut mi).as_bool() {
        (mi.rcWork.right - width - 18, mi.rcWork.top + 18)
    } else {
        (24, 24)
    };

    let _ = SetWindowPos(
        hwnd,
        HWND_TOPMOST,
        x,
        y,
        width,
        height,
        SWP_NOACTIVATE | SWP_SHOWWINDOW,
    );
    let _ = InvalidateRect(hwnd, None, false);

    if let Some(ms) = auto_hide_ms {
        let _ = SetTimer(hwnd, TIMER_AUTOHIDE, ms, None);
    }
}

unsafe fn measure_text_height(text: &str, max_width: i32) -> i32 {
    let hdc = windows::Win32::Graphics::Gdi::GetDC(None);
    let font = create_ui_font(17, false);
    let old = SelectObject(hdc, font);
    let mut rc = RECT {
        left: 0,
        top: 0,
        right: max_width,
        bottom: 0,
    };
    let mut wide: Vec<u16> = text.encode_utf16().collect();
    let _ = DrawTextW(hdc, &mut wide, &mut rc, DT_CALCRECT | DT_WORDBREAK | DT_LEFT);
    SelectObject(hdc, old);
    let _ = DeleteObject(font);
    let _ = windows::Win32::Graphics::Gdi::ReleaseDC(None, hdc);
    rc.bottom - rc.top
}

unsafe fn create_ui_font(size: i32, bold: bool) -> windows::Win32::Graphics::Gdi::HFONT {
    let face: Vec<u16> = "Segoe UI\0".encode_utf16().collect();
    CreateFontW(
        size,
        0,
        0,
        0,
        if bold { FW_BOLD.0 as i32 } else { FW_NORMAL.0 as i32 },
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

unsafe extern "system" fn overlay_wnd_proc(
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

    let ptr = GetWindowLongPtrW(hwnd, GWL_USERDATA) as *const Mutex<OverlayInner>;
    if ptr.is_null() {
        return DefWindowProcW(hwnd, msg, wparam, lparam);
    }
    let inner = Arc::from_raw(ptr);
    let inner_clone = inner.clone();
    let _ = Arc::into_raw(inner);

    match msg {
        WM_APP_OVERLAY_UPDATE => {
            apply_overlay_update(hwnd, &inner_clone);
            LRESULT(0)
        }
        WM_NCHITTEST => {
            let click_through = {
                let g = inner_clone.lock().unwrap();
                matches!(
                    g.state,
                    OverlayState::Hidden
                        | OverlayState::Listening { .. }
                        | OverlayState::Processing
                        | OverlayState::CommandSuccess(_)
                        | OverlayState::Error(_)
                )
            };
            if click_through {
                LRESULT(-1) // HTTRANSPARENT
            } else {
                DefWindowProcW(hwnd, msg, wparam, lparam)
            }
        }
        WM_MOUSEMOVE => {
            let mut g = inner_clone.lock().unwrap();
            if !g.hovered {
                g.hovered = true;
                let _ = KillTimer(hwnd, TIMER_AUTOHIDE);
                let mut tme = TRACKMOUSEEVENT {
                    cbSize: std::mem::size_of::<TRACKMOUSEEVENT>() as u32,
                    dwFlags: TME_LEAVE,
                    hwndTrack: hwnd,
                    dwHoverTime: 0,
                };
                let _ = TrackMouseEvent(&mut tme);
            }
            LRESULT(0)
        }
        WM_MOUSELEAVE => {
            let ms = {
                let mut g = inner_clone.lock().unwrap();
                g.hovered = false;
                match g.state {
                    OverlayState::Answer { .. } => Some(6000),
                    OverlayState::NeedsConfirmation { .. } => Some(4000),
                    _ => None,
                }
            };
            if let Some(m) = ms {
                let _ = SetTimer(hwnd, TIMER_AUTOHIDE, m, None);
            }
            LRESULT(0)
        }
        WM_LBUTTONDOWN => {
            let x = (lparam.0 & 0xFFFF) as i16 as i32;
            let y = ((lparam.0 >> 16) & 0xFFFF) as i16 as i32;
            let pt = POINT { x, y };

            let mut hide_now = false;
            {
                let g = inner_clone.lock().unwrap();
                match &g.state {
                    OverlayState::Answer { text, .. } => {
                        if point_in_rect(pt, g.copy_rect) {
                            copy_text_to_clipboard(text);
                            hide_now = true;
                        } else if point_in_rect(pt, g.close_rect) {
                            hide_now = true;
                        }
                    }
                    OverlayState::NeedsConfirmation { .. } => {
                        if point_in_rect(pt, g.confirm_rect) {
                            let _ = g.actions_tx.try_send(UiAction::ConfirmPending);
                            hide_now = true;
                        } else if point_in_rect(pt, g.cancel_rect) {
                            let _ = g.actions_tx.try_send(UiAction::CancelPending);
                            hide_now = true;
                        }
                    }
                    _ => {}
                }
            }
            if hide_now {
                let _ = KillTimer(hwnd, TIMER_AUTOHIDE);
                if let Ok(mut g) = inner_clone.lock() {
                    g.state = OverlayState::Hidden;
                }
                let _ = ShowWindow(hwnd, SW_HIDE);
            }
            LRESULT(0)
        }
        WM_TIMER => {
            if wparam.0 == TIMER_AUTOHIDE {
                let _ = KillTimer(hwnd, TIMER_AUTOHIDE);
                let tx = {
                    let mut g = inner_clone.lock().unwrap();
                    let was_confirm = matches!(g.state, OverlayState::NeedsConfirmation { .. });
                    g.state = OverlayState::Hidden;
                    if was_confirm {
                        Some(g.actions_tx.clone())
                    } else {
                        None
                    }
                };
                if let Some(sender) = tx {
                    let _ = sender.try_send(UiAction::CancelPending);
                }
                let _ = ShowWindow(hwnd, SW_HIDE);
            }
            LRESULT(0)
        }
        WM_PAINT => {
            paint_overlay(hwnd, &inner_clone);
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}

fn point_in_rect(pt: POINT, r: RECT) -> bool {
    pt.x >= r.left && pt.x <= r.right && pt.y >= r.top && pt.y <= r.bottom
}

unsafe fn paint_overlay(hwnd: HWND, inner: &Arc<Mutex<OverlayInner>>) {
    let mut ps = PAINTSTRUCT::default();
    let hdc = BeginPaint(hwnd, &mut ps);
    let mut client = RECT::default();
    let _ = windows::Win32::UI::WindowsAndMessaging::GetClientRect(hwnd, &mut client);

    let bg_brush = CreateSolidBrush(COLORREF(0x0024_1D1A)); // #1A1D24 (BGR)
    let _ = FillRect(hdc, &client, bg_brush);
    let _ = DeleteObject(bg_brush);

    let state = { inner.lock().unwrap().state.clone() };
    let accent_color = match &state {
        OverlayState::Listening { .. } => 0x005E_C522u32, // verde #22C55E
        OverlayState::Processing => 0x00F6_823Bu32,       // azul #3B82F6
        OverlayState::CommandSuccess(_) => 0x0081_B910u32,
        OverlayState::Answer { .. } => 0x00F6_823Bu32,
        OverlayState::NeedsConfirmation { .. } => 0x000B_9EF5u32, // âmbar
        OverlayState::Error(_) => 0x0044_44EFu32,                 // vermelho
        OverlayState::Hidden => 0x0044_4444u32,
    };

    let border_pen = CreatePen(PS_SOLID, 2, COLORREF(accent_color));
    let card_brush = CreateSolidBrush(COLORREF(0x0024_1D1A));
    let old_pen = SelectObject(hdc, border_pen);
    let old_brush = SelectObject(hdc, card_brush);
    let _ = RoundRect(hdc, 1, 1, client.right - 1, client.bottom - 1, 10, 10);
    SelectObject(hdc, old_pen);
    SelectObject(hdc, old_brush);
    let _ = DeleteObject(border_pen);
    let _ = DeleteObject(card_brush);

    SetBkMode(hdc, TRANSPARENT);
    let font_bold = create_ui_font(17, true);
    let font_body = create_ui_font(16, false);

    let mut copy_r = RECT::default();
    let mut close_r = RECT::default();
    let mut confirm_r = RECT::default();
    let mut cancel_r = RECT::default();

    match &state {
        OverlayState::Listening { hotkey_label } => {
            draw_text_line(
                hdc,
                font_bold,
                accent_color,
                &format!("● Ouvindo... (solte {hotkey_label})"),
                RECT {
                    left: 14,
                    top: 13,
                    right: client.right - 12,
                    bottom: client.bottom - 8,
                },
            );
        }
        OverlayState::Processing => {
            draw_text_line(
                hdc,
                font_bold,
                accent_color,
                "⏳ Processando voz...",
                RECT {
                    left: 14,
                    top: 13,
                    right: client.right - 12,
                    bottom: client.bottom - 8,
                },
            );
        }
        OverlayState::CommandSuccess(msg) => {
            draw_text_line(
                hdc,
                font_body,
                0x00F0_F0F0,
                &format!("✓ {msg}"),
                RECT {
                    left: 14,
                    top: 12,
                    right: client.right - 14,
                    bottom: client.bottom - 10,
                },
            );
        }
        OverlayState::Error(msg) => {
            draw_text_line(
                hdc,
                font_body,
                0x008A_8AFF,
                &format!("⚠ {msg}"),
                RECT {
                    left: 14,
                    top: 12,
                    right: client.right - 14,
                    bottom: client.bottom - 10,
                },
            );
        }
        OverlayState::Answer { question, text } => {
            draw_text_line(
                hdc,
                font_bold,
                0x00A0_A0A0,
                question,
                RECT {
                    left: 14,
                    top: 10,
                    right: client.right - 14,
                    bottom: 32,
                },
            );
            draw_text_line(
                hdc,
                font_body,
                0x00F5_F5F5,
                text,
                RECT {
                    left: 14,
                    top: 34,
                    right: client.right - 14,
                    bottom: client.bottom - 42,
                },
            );
            copy_r = RECT {
                left: client.right - 150,
                top: client.bottom - 34,
                right: client.right - 72,
                bottom: client.bottom - 10,
            };
            close_r = RECT {
                left: client.right - 64,
                top: client.bottom - 34,
                right: client.right - 14,
                bottom: client.bottom - 10,
            };
            draw_button(hdc, font_bold, copy_r, 0x00F6_823B, "Copiar");
            draw_button(hdc, font_bold, close_r, 0x0045_3E38, "Fechar");
        }
        OverlayState::NeedsConfirmation { description } => {
            draw_text_line(
                hdc,
                font_bold,
                accent_color,
                "Confirmação necessária (8s)",
                RECT {
                    left: 14,
                    top: 10,
                    right: client.right - 14,
                    bottom: 32,
                },
            );
            draw_text_line(
                hdc,
                font_body,
                0x00F5_F5F5,
                &format!("Deseja {description}? Diga \"confirmar\" ou clique abaixo."),
                RECT {
                    left: 14,
                    top: 34,
                    right: client.right - 14,
                    bottom: client.bottom - 42,
                },
            );
            confirm_r = RECT {
                left: client.right - 186,
                top: client.bottom - 34,
                right: client.right - 98,
                bottom: client.bottom - 10,
            };
            cancel_r = RECT {
                left: client.right - 90,
                top: client.bottom - 34,
                right: client.right - 14,
                bottom: client.bottom - 10,
            };
            draw_button(hdc, font_bold, confirm_r, 0x003D_8B2E, "Confirmar");
            draw_button(hdc, font_bold, cancel_r, 0x0045_3E38, "Cancelar");
        }
        OverlayState::Hidden => {}
    }

    if let Ok(mut g) = inner.lock() {
        g.copy_rect = copy_r;
        g.close_rect = close_r;
        g.confirm_rect = confirm_r;
        g.cancel_rect = cancel_r;
    }

    let _ = DeleteObject(font_bold);
    let _ = DeleteObject(font_body);
    let _ = EndPaint(hwnd, &ps);
    let _ = null_mut::<u8>();
}

unsafe fn draw_text_line(
    hdc: windows::Win32::Graphics::Gdi::HDC,
    font: windows::Win32::Graphics::Gdi::HFONT,
    color_bgr: u32,
    text: &str,
    mut rc: RECT,
) {
    let old = SelectObject(hdc, font);
    SetTextColor(hdc, COLORREF(color_bgr));
    let mut wide: Vec<u16> = text.encode_utf16().collect();
    let _ = DrawTextW(hdc, &mut wide, &mut rc, DT_LEFT | DT_WORDBREAK);
    SelectObject(hdc, old);
}

unsafe fn draw_button(
    hdc: windows::Win32::Graphics::Gdi::HDC,
    font: windows::Win32::Graphics::Gdi::HFONT,
    rc: RECT,
    bg_bgr: u32,
    label: &str,
) {
    let brush = CreateSolidBrush(COLORREF(bg_bgr));
    let _ = FillRect(hdc, &rc, brush);
    let _ = DeleteObject(brush);
    draw_text_line(
        hdc,
        font,
        0x00FF_FFFF,
        label,
        RECT {
            left: rc.left + 8,
            top: rc.top + 4,
            right: rc.right - 4,
            bottom: rc.bottom - 2,
        },
    );
}
