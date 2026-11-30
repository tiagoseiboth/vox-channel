pub mod overlay;
pub mod settings;
pub mod tray;

pub const WM_APP_OVERLAY_UPDATE: u32 = 0x8001;
pub const WM_APP_TRAY_CALLBACK: u32 = 0x8002;
pub const WM_APP_TRAY_STATE: u32 = 0x8003;
pub const WM_APP_OPEN_SETTINGS: u32 = 0x8004;

#[derive(Debug, Clone)]
pub enum UiAction {
    ConfirmPending,
    CancelPending,
    ToggleTts,
    ToggleCompetitive,
    ReloadConfig,
    OpenSettings,
    CopyLastAnswer,
    Quit,
}
