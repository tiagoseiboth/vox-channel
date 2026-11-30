#![windows_subsystem = "windows"]

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use windows::core::PCWSTR;
use windows::Win32::Foundation::{CloseHandle, GetLastError, ERROR_ALREADY_EXISTS, LPARAM, WPARAM};
use windows::Win32::System::Threading::{
    CreateMutexW, GetCurrentThread, SetThreadPriority, THREAD_PRIORITY_BELOW_NORMAL,
};
use windows::Win32::UI::WindowsAndMessaging::{
    DispatchMessageW, GetMessageW, MessageBoxW, PostMessageW, TranslateMessage, MB_ICONINFORMATION,
    MB_OK, MSG, WM_QUIT,
};

use vox_channel::audio::{AudioRecorder, SoundFeedback};
use vox_channel::config::{
    config_file_path, log_file_path, secrets_file_path, AppConfig, StartMenuIndex,
};
use vox_channel::executor::{ExecOutcome, Executor};
use vox_channel::gemini::{GeminiClient, GeminiOutcome};
use vox_channel::hotkey::{start_hotkey_thread, suppress_alt_menu_activation, HotkeyEvent};
use vox_channel::router::{route_transcript, Command};
use vox_channel::secrets::resolve_api_key;
use vox_channel::steam::SteamLibraryIndex;
use vox_channel::stt::{build_whisper_prompt, WhisperManager};
use vox_channel::tts::TtsEngine;
use vox_channel::ui::overlay::{copy_text_to_clipboard, create_overlay_window, OverlayHandle, OverlayState};
use vox_channel::ui::settings::{open_settings_window, update_captured_hotkey_if_open};
use vox_channel::ui::tray::{create_tray_window, TrayHandle, TrayStatusSnapshot, TrayVisualState};
use vox_channel::ui::UiAction;

enum WorkerMsg {
    Hotkey(HotkeyEvent),
    Ui(UiAction),
    IdleTick,
}

fn main() {
    let dry_run_power = std::env::args().any(|a| a == "--dry-run-power");

    let mutex_name: Vec<u16> = "Local\\VoxChannelSingleInstanceMutex\0".encode_utf16().collect();
    let mutex_handle = unsafe { CreateMutexW(None, true, PCWSTR(mutex_name.as_ptr())) };
    let Ok(mutex_h) = mutex_handle else {
        return;
    };
    if unsafe { GetLastError() } == ERROR_ALREADY_EXISTS {
        unsafe {
            let text: Vec<u16> = "VoxChannel já está em execução na bandeja do sistema.\0"
                .encode_utf16()
                .collect();
            let title: Vec<u16> = "VoxChannel\0".encode_utf16().collect();
            let _ = MessageBoxW(
                None,
                PCWSTR(text.as_ptr()),
                PCWSTR(title.as_ptr()),
                MB_OK | MB_ICONINFORMATION,
            );
            let _ = CloseHandle(mutex_h);
        }
        return;
    }

    vox_channel::logging::init(log_file_path());
    vox_channel::logging::info("VoxChannel iniciando...");

    let cfg_path = config_file_path();
    let initial_cfg = AppConfig::load_or_create(&cfg_path).unwrap_or_default();
    let shared_cfg = Arc::new(Mutex::new(initial_cfg.clone()));

    let (hotkey_ctrl, hotkey_rx) = start_hotkey_thread(initial_cfg.hotkey.clone());
    let (ui_actions_tx, ui_actions_rx) = mpsc::sync_channel::<UiAction>(32);

    let overlay = create_overlay_window(ui_actions_tx.clone());

    let cfg_for_settings = shared_cfg.clone();
    let hk_for_settings = hotkey_ctrl.clone();
    let tx_for_settings = ui_actions_tx.clone();
    let tray = create_tray_window(
        TrayStatusSnapshot {
            visual: TrayVisualState::Idle,
            tts_enabled: initial_cfg.feedback.tts_enabled,
            competitive_mode: initial_cfg.feedback.competitive_audio_only_in_games,
            hotkey_label: initial_cfg.hotkey.display_label(),
            has_last_answer: false,
        },
        ui_actions_tx,
        hotkey_ctrl.clone(),
        Box::new(move |_| {
            open_settings_window(
                cfg_for_settings.clone(),
                hk_for_settings.clone(),
                tx_for_settings.clone(),
            );
        }),
    );

    let running = Arc::new(AtomicBool::new(true));
    let (worker_tx, worker_rx) = mpsc::sync_channel::<WorkerMsg>(64);

    // Bridge hotkey_rx -> worker_tx
    {
        let tx = worker_tx.clone();
        let run = running.clone();
        thread::Builder::new()
            .name("vox-hk-bridge".into())
            .spawn(move || {
                while run.load(Ordering::Relaxed) {
                    match hotkey_rx.recv_timeout(Duration::from_millis(300)) {
                        Ok(ev) => {
                            let _ = tx.send(WorkerMsg::Hotkey(ev));
                        }
                        Err(mpsc::RecvTimeoutError::Timeout) => continue,
                        Err(mpsc::RecvTimeoutError::Disconnected) => break,
                    }
                }
            })
            .expect("spawn hk bridge");
    }

    // Bridge ui_actions_rx -> worker_tx
    {
        let tx = worker_tx.clone();
        let run = running.clone();
        thread::Builder::new()
            .name("vox-ui-bridge".into())
            .spawn(move || {
                while run.load(Ordering::Relaxed) {
                    match ui_actions_rx.recv_timeout(Duration::from_millis(300)) {
                        Ok(act) => {
                            let _ = tx.send(WorkerMsg::Ui(act));
                        }
                        Err(mpsc::RecvTimeoutError::Timeout) => continue,
                        Err(mpsc::RecvTimeoutError::Disconnected) => break,
                    }
                }
            })
            .expect("spawn ui bridge");
    }

    // Idle ticker a cada 10s para descarregar Whisper da RAM após inatividade
    {
        let tx = worker_tx.clone();
        let run = running.clone();
        thread::Builder::new()
            .name("vox-idle-tick".into())
            .spawn(move || {
                while run.load(Ordering::Relaxed) {
                    thread::sleep(Duration::from_secs(10));
                    if run.load(Ordering::Relaxed) {
                        let _ = tx.try_send(WorkerMsg::IdleTick);
                    }
                }
            })
            .expect("spawn idle tick");
    }

    let tray_for_worker = tray.clone();
    let overlay_for_worker = overlay.clone();
    let cfg_for_worker = shared_cfg.clone();
    let hk_for_worker = hotkey_ctrl.clone();
    let run_for_worker = running.clone();

    let worker_handle = thread::Builder::new()
        .name("vox-worker".into())
        .spawn(move || {
            unsafe {
                let _ = SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_BELOW_NORMAL);
            }
            run_worker(
                worker_rx,
                cfg_for_worker,
                hk_for_worker,
                overlay_for_worker,
                tray_for_worker,
                run_for_worker,
                dry_run_power,
            );
        })
        .expect("spawn vox-worker");

    // Message loop principal da thread de UI Win32
    unsafe {
        let mut msg = MSG::default();
        while GetMessageW(&mut msg, None, 0, 0).as_bool() {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }

    running.store(false, Ordering::SeqCst);
    hotkey_ctrl.shutdown();
    let _ = worker_tx.try_send(WorkerMsg::Ui(UiAction::Quit));
    let _ = worker_handle.join();
    unsafe {
        let _ = CloseHandle(mutex_h);
    }
    vox_channel::logging::info("VoxChannel encerrado.");
}

#[allow(clippy::too_many_arguments)]
fn run_worker(
    rx: Receiver<WorkerMsg>,
    shared_cfg: Arc<Mutex<AppConfig>>,
    hotkey_ctrl: vox_channel::hotkey::HotkeyController,
    overlay: OverlayHandle,
    tray: TrayHandle,
    running: Arc<AtomicBool>,
    dry_run_power: bool,
) {
    let mut start_menu = StartMenuIndex::scan_default_locations();
    let mut steam_library = SteamLibraryIndex::scan_default();
    vox_channel::logging::info(&format!(
        "Biblioteca Steam indexada: {} jogo(s).",
        steam_library.len()
    ));
    let mut recorder = AudioRecorder::new();
    let sounds = SoundFeedback::new();
    let mut whisper = WhisperManager::new();
    let mut executor = Executor::new(dry_run_power);
    executor.set_browser(shared_cfg.lock().unwrap().browser.clone());
    let tts = TtsEngine::new();
    let mut recording_started_at: Option<Instant> = None;

    while running.load(Ordering::Relaxed) {
        let timeout = if recorder.is_recording() {
            Duration::from_millis(200)
        } else {
            Duration::from_secs(2)
        };

        let msg = match rx.recv_timeout(timeout) {
            Ok(m) => Some(m),
            Err(mpsc::RecvTimeoutError::Timeout) => None,
            Err(mpsc::RecvTimeoutError::Disconnected) => break,
        };

        let cfg = shared_cfg.lock().unwrap().clone();

        // Limite rígido de duração máxima da captura (padrão 30s)
        if let Some(started) = recording_started_at {
            if started.elapsed() >= Duration::from_secs(cfg.audio.max_record_secs) {
                vox_channel::logging::warn("Limite máximo de gravação atingido; encerrando captura.");
                hotkey_ctrl.reset();
                finish_ptt(
                    &mut recorder,
                    &sounds,
                    &mut whisper,
                    &mut executor,
                    &tts,
                    &overlay,
                    &tray,
                    &cfg,
                    &start_menu,
                    &steam_library,
                    false,
                );
                recording_started_at = None;
            }
        }

        let Some(msg) = msg else {
            continue;
        };

        match msg {
            WorkerMsg::IdleTick => {
                whisper.unload_if_idle(cfg.whisper.idle_unload_secs);
            }
            WorkerMsg::Hotkey(HotkeyEvent::Captured(new_hk)) => {
                update_captured_hotkey_if_open(&new_hk);
            }
            WorkerMsg::Hotkey(HotkeyEvent::PttStart) => {
                tts.stop();
                sounds.play_start(cfg.feedback.beeps_enabled);

                // Abre o microfone imediatamente antes do prewarm para não cortar o início da fala
                if let Err(e) = recorder.start(cfg.audio.input_device_id.as_deref()) {
                    sounds.play_error(cfg.feedback.beeps_enabled);
                    overlay.show_state(
                        OverlayState::Error(e.to_string()),
                        cfg.feedback.competitive_audio_only_in_games,
                    );
                    continue;
                }

                recording_started_at = Some(Instant::now());

                // Pré-aquece whisper-server em paralelo enquanto o usuário fala
                if let Err(e) = whisper.prewarm(&cfg.whisper.model, cfg.whisper.threads) {
                    vox_channel::logging::warn(&format!("Pré-aquecimento Whisper: {e}"));
                }
                tray.update_status(TrayStatusSnapshot {
                    visual: TrayVisualState::Listening,
                    tts_enabled: cfg.feedback.tts_enabled,
                    competitive_mode: cfg.feedback.competitive_audio_only_in_games,
                    hotkey_label: cfg.hotkey.display_label(),
                    has_last_answer: overlay.last_answer().is_some(),
                });
                overlay.show_state(
                    OverlayState::Listening {
                        hotkey_label: cfg.hotkey.display_label(),
                    },
                    cfg.feedback.competitive_audio_only_in_games,
                );
            }
            WorkerMsg::Hotkey(HotkeyEvent::PttStop { used_alt }) => {
                if recording_started_at.take().is_none() && !recorder.is_recording() {
                    if used_alt {
                        suppress_alt_menu_activation();
                    }
                    continue;
                }
                finish_ptt(
                    &mut recorder,
                    &sounds,
                    &mut whisper,
                    &mut executor,
                    &tts,
                    &overlay,
                    &tray,
                    &cfg,
                    &start_menu,
                    &steam_library,
                    used_alt,
                );
            }
            WorkerMsg::Ui(action) => match action {
                UiAction::ConfirmPending => {
                    handle_exec_result(
                        executor.execute(Command::ConfirmPending),
                        &sounds,
                        &tts,
                        &overlay,
                        &cfg,
                    );
                }
                UiAction::CancelPending => {
                    let _ = executor.execute(Command::CancelPending);
                    overlay.show_state(
                        OverlayState::CommandSuccess("Ação cancelada.".into()),
                        cfg.feedback.competitive_audio_only_in_games,
                    );
                }
                UiAction::ToggleTts => {
                    let mut g = shared_cfg.lock().unwrap();
                    g.feedback.tts_enabled = !g.feedback.tts_enabled;
                    let _ = g.save(&config_file_path());
                    let new_cfg = g.clone();
                    drop(g);
                    tray.update_status(TrayStatusSnapshot {
                        visual: TrayVisualState::Idle,
                        tts_enabled: new_cfg.feedback.tts_enabled,
                        competitive_mode: new_cfg.feedback.competitive_audio_only_in_games,
                        hotkey_label: new_cfg.hotkey.display_label(),
                        has_last_answer: overlay.last_answer().is_some(),
                    });
                }
                UiAction::ToggleCompetitive => {
                    let mut g = shared_cfg.lock().unwrap();
                    g.feedback.competitive_audio_only_in_games =
                        !g.feedback.competitive_audio_only_in_games;
                    let _ = g.save(&config_file_path());
                    let new_cfg = g.clone();
                    drop(g);
                    tray.update_status(TrayStatusSnapshot {
                        visual: TrayVisualState::Idle,
                        tts_enabled: new_cfg.feedback.tts_enabled,
                        competitive_mode: new_cfg.feedback.competitive_audio_only_in_games,
                        hotkey_label: new_cfg.hotkey.display_label(),
                        has_last_answer: overlay.last_answer().is_some(),
                    });
                }
                UiAction::ReloadConfig => {
                    if let Ok(reloaded) = AppConfig::load_or_create(&config_file_path()) {
                        hotkey_ctrl.update_config(reloaded.hotkey.clone());
                        executor.set_browser(reloaded.browser.clone());
                        *shared_cfg.lock().unwrap() = reloaded.clone();
                        start_menu = StartMenuIndex::scan_default_locations();
                        steam_library = SteamLibraryIndex::scan_default();
                        tray.update_status(TrayStatusSnapshot {
                            visual: TrayVisualState::Idle,
                            tts_enabled: reloaded.feedback.tts_enabled,
                            competitive_mode: reloaded.feedback.competitive_audio_only_in_games,
                            hotkey_label: reloaded.hotkey.display_label(),
                            has_last_answer: overlay.last_answer().is_some(),
                        });
                    }
                }
                UiAction::CopyLastAnswer => {
                    if let Some(ans) = overlay.last_answer() {
                        copy_text_to_clipboard(&ans);
                    }
                }
                UiAction::OpenSettings => {}
                UiAction::Quit => {
                    whisper.shutdown();
                    running.store(false, Ordering::SeqCst);
                    unsafe {
                        let _ = PostMessageW(tray.hwnd(), WM_QUIT, WPARAM(0), LPARAM(0));
                    }
                    break;
                }
            },
        }
    }

    whisper.shutdown();
}

#[allow(clippy::too_many_arguments)]
fn finish_ptt(
    recorder: &mut AudioRecorder,
    sounds: &SoundFeedback,
    whisper: &mut WhisperManager,
    executor: &mut Executor,
    tts: &TtsEngine,
    overlay: &OverlayHandle,
    tray: &TrayHandle,
    cfg: &AppConfig,
    start_menu: &StartMenuIndex,
    steam_library: &SteamLibraryIndex,
    used_alt: bool,
) {
    if used_alt {
        suppress_alt_menu_activation();
    }
    sounds.play_stop(cfg.feedback.beeps_enabled);

    let comp = cfg.feedback.competitive_audio_only_in_games;
    tray.update_status(TrayStatusSnapshot {
        visual: TrayVisualState::Idle,
        tts_enabled: cfg.feedback.tts_enabled,
        competitive_mode: comp,
        hotkey_label: cfg.hotkey.display_label(),
        has_last_answer: overlay.last_answer().is_some(),
    });

    let recorded = match recorder.stop() {
        Ok(r) => r,
        Err(e) => {
            sounds.play_error(cfg.feedback.beeps_enabled);
            overlay.show_state(OverlayState::Error(e.to_string()), comp);
            return;
        }
    };

    if recorded.duration_ms < cfg.audio.min_record_ms || recorded.peak_rms < 0.002 {
        overlay.show_state(OverlayState::Hidden, comp);
        return;
    }

    overlay.show_state(OverlayState::Processing, comp);

    let prompt = build_whisper_prompt(cfg, start_menu, steam_library);
    let transcript = match whisper.transcribe(
        &recorded.wav_bytes,
        &cfg.whisper.model,
        cfg.whisper.threads,
        &prompt,
    ) {
        Ok(t) => t,
        Err(e) => {
            sounds.play_error(cfg.feedback.beeps_enabled);
            overlay.show_state(OverlayState::Error(e.to_string()), comp);
            speak_if_enabled(tts, cfg, &e.to_string());
            return;
        }
    };

    if transcript.trim().is_empty() {
        overlay.show_state(OverlayState::Hidden, comp);
        return;
    }

    vox_channel::logging::info(&format!("Transcrição: \"{transcript}\""));
    let pending = executor.gate.is_pending();
    let cmd = route_transcript(&transcript, cfg, start_menu, steam_library, pending);
    vox_channel::logging::info(&format!("Roteado: {cmd:?}"));

    match cmd {
        Command::AskGemini(question) => {
            let api_key = resolve_api_key(&secrets_file_path());
            let client = GeminiClient::new(cfg.gemini.timeout_ms, cfg.gemini.base_url.as_deref());
            match client.ask(api_key.as_deref(), &question, cfg, start_menu, steam_library) {
                Ok(GeminiOutcome::ToolCommand(tool_cmd)) => {
                    handle_exec_result(executor.execute(tool_cmd), sounds, tts, overlay, cfg);
                }
                Ok(GeminiOutcome::Answer(answer)) => {
                    overlay.show_state(
                        OverlayState::Answer {
                            question,
                            text: answer.clone(),
                        },
                        comp,
                    );
                    tray.update_status(TrayStatusSnapshot {
                        visual: TrayVisualState::Idle,
                        tts_enabled: cfg.feedback.tts_enabled,
                        competitive_mode: comp,
                        hotkey_label: cfg.hotkey.display_label(),
                        has_last_answer: true,
                    });
                    if cfg.feedback.tts_enabled {
                        speak_if_enabled(tts, cfg, &answer);
                    }
                }
                Err(e) => {
                    sounds.play_error(cfg.feedback.beeps_enabled);
                    let msg = e.to_string();
                    overlay.show_state(
                        OverlayState::Error(format!("Ouvi: \"{question}\"\n{msg}")),
                        comp,
                    );
                    speak_if_enabled(tts, cfg, &msg);
                }
            }
        }
        local_cmd => {
            handle_exec_result(executor.execute(local_cmd), sounds, tts, overlay, cfg);
        }
    }
}

fn speak_if_enabled(tts: &TtsEngine, cfg: &AppConfig, text: &str) {
    if cfg.feedback.tts_enabled {
        let api_key = resolve_api_key(&secrets_file_path());
        tts.speak_with_config(text, cfg, api_key);
    }
}

fn handle_exec_result(
    res: Result<ExecOutcome, vox_channel::executor::ExecError>,
    sounds: &SoundFeedback,
    tts: &TtsEngine,
    overlay: &OverlayHandle,
    cfg: &AppConfig,
) {
    let comp = cfg.feedback.competitive_audio_only_in_games;
    match res {
        Ok(ExecOutcome::Executed(msg)) => {
            overlay.show_state(OverlayState::CommandSuccess(msg.clone()), comp);
            speak_if_enabled(tts, cfg, &msg);
        }
        Ok(ExecOutcome::NeedsConfirmation { description, .. }) => {
            overlay.show_state(
                OverlayState::NeedsConfirmation {
                    description: description.clone(),
                },
                comp,
            );
            speak_if_enabled(
                tts,
                cfg,
                &format!("Confirme se deseja {description}. Segure o atalho e diga confirmar."),
            );
        }
        Ok(ExecOutcome::Cancelled) => {
            overlay.show_state(OverlayState::CommandSuccess("Cancelado.".into()), comp);
        }
        Err(e) => {
            sounds.play_error(cfg.feedback.beeps_enabled);
            let msg = e.to_string();
            overlay.show_state(OverlayState::Error(msg.clone()), comp);
            speak_if_enabled(tts, cfg, &msg);
        }
    }
}
