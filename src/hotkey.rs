use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, SyncSender};
use std::sync::{Arc, Mutex, OnceLock};
use std::thread;

use windows::Win32::Foundation::{HINSTANCE, LPARAM, LRESULT, WPARAM};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    SendInput, INPUT, INPUT_0, INPUT_KEYBOARD, KEYBDINPUT, KEYEVENTF_KEYUP,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CallNextHookEx, DispatchMessageW, GetMessageW, SetWindowsHookExW, TranslateMessage,
    UnhookWindowsHookEx, HHOOK, KBDLLHOOKSTRUCT, MSG, WH_KEYBOARD_LL, WM_KEYDOWN, WM_KEYUP,
    WM_SYSKEYDOWN, WM_SYSKEYUP,
};

use crate::config::{HotkeyConfig, Modifier};

pub const VK_LSHIFT: u32 = 0xA0;
pub const VK_RSHIFT: u32 = 0xA1;
pub const VK_LCONTROL: u32 = 0xA2;
pub const VK_RCONTROL: u32 = 0xA3;
pub const VK_LMENU: u32 = 0xA4;
pub const VK_RMENU: u32 = 0xA5;
pub const VK_LWIN: u32 = 0x5B;
pub const VK_RWIN: u32 = 0x5C;
pub const VK_NONAME: u16 = 0xFC;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HotkeyEvent {
    PttStart,
    PttStop { used_alt: bool },
    Captured(HotkeyConfig),
}

#[derive(Debug, Clone, Copy, Default)]
struct ModifierMask {
    lalt: bool,
    ralt: bool,
    lctrl: bool,
    rctrl: bool,
    lshift: bool,
    rshift: bool,
    lwin: bool,
}

impl ModifierMask {
    fn update(&mut self, vk: u32, down: bool) -> bool {
        match vk {
            VK_LMENU => {
                self.lalt = down;
                true
            }
            VK_RMENU => {
                self.ralt = down;
                true
            }
            VK_LCONTROL => {
                self.lctrl = down;
                true
            }
            VK_RCONTROL => {
                self.rctrl = down;
                true
            }
            VK_LSHIFT => {
                self.lshift = down;
                true
            }
            VK_RSHIFT => {
                self.rshift = down;
                true
            }
            VK_LWIN => {
                self.lwin = down;
                true
            }
            _ => false,
        }
    }

    fn matches(&self, required: &[Modifier]) -> bool {
        let mut req = ModifierMask::default();
        for m in required {
            match m {
                Modifier::LAlt => req.lalt = true,
                Modifier::RAlt => req.ralt = true,
                Modifier::LCtrl => req.lctrl = true,
                Modifier::RCtrl => req.rctrl = true,
                Modifier::LShift => req.lshift = true,
                Modifier::RShift => req.rshift = true,
                Modifier::LWin => req.lwin = true,
            }
        }
        self.lalt == req.lalt
            && self.ralt == req.ralt
            && self.lctrl == req.lctrl
            && self.rctrl == req.rctrl
            && self.lshift == req.lshift
            && self.rshift == req.rshift
            && self.lwin == req.lwin
    }

    fn to_modifiers(self) -> Vec<Modifier> {
        let mut v = Vec::new();
        if self.lctrl {
            v.push(Modifier::LCtrl);
        }
        if self.rctrl {
            v.push(Modifier::RCtrl);
        }
        if self.lalt {
            v.push(Modifier::LAlt);
        }
        if self.ralt {
            v.push(Modifier::RAlt);
        }
        if self.lshift {
            v.push(Modifier::LShift);
        }
        if self.rshift {
            v.push(Modifier::RShift);
        }
        if self.lwin {
            v.push(Modifier::LWin);
        }
        v
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KeyProcessResult {
    pub suppress: bool,
    pub event: Option<HotkeyEvent>,
}

/// Máquina de estados pura para o atalho global Push-to-talk e captura de atalhos.
#[derive(Debug)]
pub struct HotkeyStateMachine {
    config: HotkeyConfig,
    pressed: ModifierMask,
    ptt_active: bool,
    suppress_key_up: bool,
    capturing: bool,
}

impl HotkeyStateMachine {
    pub fn new(config: HotkeyConfig) -> Self {
        Self {
            config,
            pressed: ModifierMask::default(),
            ptt_active: false,
            suppress_key_up: false,
            capturing: false,
        }
    }

    pub fn set_config(&mut self, config: HotkeyConfig) {
        self.config = config;
        self.reset();
    }

    pub fn set_capturing(&mut self, capturing: bool) {
        self.capturing = capturing;
        self.ptt_active = false;
        self.suppress_key_up = false;
    }

    pub fn is_ptt_active(&self) -> bool {
        self.ptt_active
    }

    pub fn reset(&mut self) {
        self.pressed = ModifierMask::default();
        self.ptt_active = false;
        self.suppress_key_up = false;
    }

    pub fn handle_key(&mut self, msg: u32, vk: u32) -> KeyProcessResult {
        let is_down = msg == WM_KEYDOWN || msg == WM_SYSKEYDOWN;
        let is_up = msg == WM_KEYUP || msg == WM_SYSKEYUP;
        if !is_down && !is_up {
            return KeyProcessResult {
                suppress: false,
                event: None,
            };
        }

        if self.capturing {
            if self.pressed.update(vk, is_down) {
                return KeyProcessResult {
                    suppress: false,
                    event: None,
                };
            }
            if is_down && vk != VK_RWIN {
                let mods = self.pressed.to_modifiers();
                let key_name = vk_to_name(vk);
                self.capturing = false;
                return KeyProcessResult {
                    suppress: true,
                    event: Some(HotkeyEvent::Captured(HotkeyConfig {
                        modifiers: mods,
                        key_vk: vk,
                        key_name,
                    })),
                };
            }
            return KeyProcessResult {
                suppress: false,
                event: None,
            };
        }

        let is_mod = self.pressed.update(vk, is_down);
        if is_mod {
            if is_up && self.ptt_active && !self.pressed.matches(&self.config.modifiers) {
                self.ptt_active = false;
                let used_alt = self
                    .config
                    .modifiers
                    .iter()
                    .any(|m| matches!(m, Modifier::LAlt | Modifier::RAlt));
                return KeyProcessResult {
                    suppress: false,
                    event: Some(HotkeyEvent::PttStop { used_alt }),
                };
            }
            return KeyProcessResult {
                suppress: false,
                event: None,
            };
        }

        if vk == self.config.key_vk {
            if is_down {
                if self.ptt_active {
                    // Auto-repeat durante a fala: suprime silenciosamente
                    return KeyProcessResult {
                        suppress: true,
                        event: None,
                    };
                }
                if self.pressed.matches(&self.config.modifiers) {
                    self.ptt_active = true;
                    self.suppress_key_up = true;
                    return KeyProcessResult {
                        suppress: true,
                        event: Some(HotkeyEvent::PttStart),
                    };
                }
            } else if is_up {
                let mut event = None;
                if self.ptt_active {
                    self.ptt_active = false;
                    let used_alt = self
                        .config
                        .modifiers
                        .iter()
                        .any(|m| matches!(m, Modifier::LAlt | Modifier::RAlt));
                    event = Some(HotkeyEvent::PttStop { used_alt });
                }
                if self.suppress_key_up {
                    self.suppress_key_up = false;
                    return KeyProcessResult {
                        suppress: true,
                        event,
                    };
                }
                return KeyProcessResult {
                    suppress: false,
                    event,
                };
            }
        }

        KeyProcessResult {
            suppress: false,
            event: None,
        }
    }
}

pub fn vk_to_name(vk: u32) -> String {
    match vk {
        0x30..=0x39 | 0x41..=0x5A => ((vk as u8) as char).to_string(),
        0x70..=0x87 => format!("F{}", vk - 0x70 + 1),
        0x20 => "Space".into(),
        0x0D => "Enter".into(),
        0x09 => "Tab".into(),
        0x1B => "Esc".into(),
        0xC0 => "`".into(),
        _ => format!("VK_{vk:02X}"),
    }
}

struct HookContext {
    machine: Mutex<HotkeyStateMachine>,
    tx: SyncSender<HotkeyEvent>,
    active: AtomicBool,
}

static HOOK_CTX: OnceLock<Arc<HookContext>> = OnceLock::new();

#[derive(Clone)]
pub struct HotkeyController {
    ctx: Arc<HookContext>,
}

impl HotkeyController {
    pub fn update_config(&self, cfg: HotkeyConfig) {
        if let Ok(mut guard) = self.ctx.machine.lock() {
            guard.set_config(cfg);
        }
    }

    pub fn set_capturing(&self, capturing: bool) {
        if let Ok(mut guard) = self.ctx.machine.lock() {
            guard.set_capturing(capturing);
        }
    }

    pub fn reset(&self) {
        if let Ok(mut guard) = self.ctx.machine.lock() {
            guard.reset();
        }
    }

    pub fn shutdown(&self) {
        self.ctx.active.store(false, Ordering::SeqCst);
    }
}

unsafe extern "system" fn ll_keyboard_proc(code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if code >= 0 {
        if let Some(ctx) = HOOK_CTX.get() {
            if ctx.active.load(Ordering::Relaxed) {
                let kb = &*(lparam.0 as *const KBDLLHOOKSTRUCT);
                // Ignora eventos injetados por nós mesmos (ex.: VK_NONAME)
                if (kb.flags.0 & 0x10) == 0 {
                    if let Ok(mut guard) = ctx.machine.try_lock() {
                        let res = guard.handle_key(wparam.0 as u32, kb.vkCode);
                        if let Some(ev) = res.event {
                            let _ = ctx.tx.try_send(ev);
                        }
                        if res.suppress {
                            return LRESULT(1);
                        }
                    }
                }
            }
        }
    }
    CallNextHookEx(HHOOK::default(), code, wparam, lparam)
}

/// Inicia a thread dedicada ao hook global `WH_KEYBOARD_LL`.
pub fn start_hotkey_thread(
    initial_config: HotkeyConfig,
) -> (HotkeyController, mpsc::Receiver<HotkeyEvent>) {
    let (tx, rx) = mpsc::sync_channel(64);
    let ctx = Arc::new(HookContext {
        machine: Mutex::new(HotkeyStateMachine::new(initial_config)),
        tx,
        active: AtomicBool::new(true),
    });
    let _ = HOOK_CTX.set(ctx.clone());

    let controller = HotkeyController { ctx: ctx.clone() };
    thread::Builder::new()
        .name("vox-hotkey".into())
        .spawn(move || unsafe {
            let hook = match SetWindowsHookExW(
                WH_KEYBOARD_LL,
                Some(ll_keyboard_proc),
                HINSTANCE::default(),
                0,
            ) {
                Ok(h) => h,
                Err(e) => {
                    crate::logging::error(&format!("Falha ao instalar WH_KEYBOARD_LL: {e}"));
                    return;
                }
            };
            crate::logging::info("Hook global WH_KEYBOARD_LL ativo.");

            let mut msg = MSG::default();
            while ctx.active.load(Ordering::Relaxed) && GetMessageW(&mut msg, None, 0, 0).as_bool() {
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }

            let _ = UnhookWindowsHookEx(hook);
            crate::logging::info("Hook global WH_KEYBOARD_LL removido.");
        })
        .expect("spawn vox-hotkey thread");

    (controller, rx)
}

/// Evita que soltar `Left Alt` após usar `Left Alt + G` ative a barra de menus da janela ativa.
pub fn suppress_alt_menu_activation() {
    let inputs = [
        INPUT {
            r#type: INPUT_KEYBOARD,
            Anonymous: INPUT_0 {
                ki: KEYBDINPUT {
                    wVk: windows::Win32::UI::Input::KeyboardAndMouse::VIRTUAL_KEY(VK_NONAME),
                    wScan: 0,
                    dwFlags: Default::default(),
                    time: 0,
                    dwExtraInfo: 0,
                },
            },
        },
        INPUT {
            r#type: INPUT_KEYBOARD,
            Anonymous: INPUT_0 {
                ki: KEYBDINPUT {
                    wVk: windows::Win32::UI::Input::KeyboardAndMouse::VIRTUAL_KEY(VK_NONAME),
                    wScan: 0,
                    dwFlags: KEYEVENTF_KEYUP,
                    time: 0,
                    dwExtraInfo: 0,
                },
            },
        },
    ];
    unsafe {
        let _ = SendInput(&inputs, std::mem::size_of::<INPUT>() as i32);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn left_alt_plus_g_starts_and_suppresses_key_while_right_alt_does_not() {
        let mut sm = HotkeyStateMachine::new(HotkeyConfig::default());

        // Right Alt (AltGr) + G não deve acionar
        assert_eq!(
            sm.handle_key(WM_SYSKEYDOWN, VK_RMENU),
            KeyProcessResult {
                suppress: false,
                event: None
            }
        );
        assert_eq!(
            sm.handle_key(WM_SYSKEYDOWN, 0x47),
            KeyProcessResult {
                suppress: false,
                event: None
            }
        );
        assert!(!sm.is_ptt_active());
        sm.handle_key(WM_SYSKEYUP, 0x47);
        sm.handle_key(WM_KEYUP, VK_RMENU);

        // Left Alt + G deve iniciar e suprimir 'G' (inclusive auto-repeat) e KeyUp de 'G'
        assert_eq!(
            sm.handle_key(WM_SYSKEYDOWN, VK_LMENU),
            KeyProcessResult {
                suppress: false,
                event: None
            }
        );
        assert_eq!(
            sm.handle_key(WM_SYSKEYDOWN, 0x47),
            KeyProcessResult {
                suppress: true,
                event: Some(HotkeyEvent::PttStart)
            }
        );
        assert!(sm.is_ptt_active());
        assert_eq!(
            sm.handle_key(WM_SYSKEYDOWN, 0x47),
            KeyProcessResult {
                suppress: true,
                event: None
            }
        );
        assert_eq!(
            sm.handle_key(WM_SYSKEYUP, 0x47),
            KeyProcessResult {
                suppress: true,
                event: Some(HotkeyEvent::PttStop { used_alt: true })
            }
        );
        assert!(!sm.is_ptt_active());
    }

    #[test]
    fn releasing_modifier_stops_ptt() {
        let mut sm = HotkeyStateMachine::new(HotkeyConfig::default());
        sm.handle_key(WM_SYSKEYDOWN, VK_LMENU);
        assert_eq!(
            sm.handle_key(WM_SYSKEYDOWN, 0x47).event,
            Some(HotkeyEvent::PttStart)
        );
        // Solta LAlt antes de G
        assert_eq!(
            sm.handle_key(WM_KEYUP, VK_LMENU),
            KeyProcessResult {
                suppress: false,
                event: Some(HotkeyEvent::PttStop { used_alt: true })
            }
        );
        // KeyUp residual do G ainda é suprimido para não vazar ao jogo
        assert_eq!(
            sm.handle_key(WM_KEYUP, 0x47),
            KeyProcessResult {
                suppress: true,
                event: None
            }
        );
    }

    #[test]
    fn capture_mode_records_new_combo() {
        let mut sm = HotkeyStateMachine::new(HotkeyConfig::default());
        sm.set_capturing(true);
        sm.handle_key(WM_KEYDOWN, VK_LCONTROL);
        sm.handle_key(WM_KEYDOWN, VK_LSHIFT);
        let res = sm.handle_key(WM_KEYDOWN, 0x56); // 'V'
        assert!(res.suppress);
        assert_eq!(
            res.event,
            Some(HotkeyEvent::Captured(HotkeyConfig {
                modifiers: vec![Modifier::LCtrl, Modifier::LShift],
                key_vk: 0x56,
                key_name: "V".into(),
            }))
        );
    }
}
