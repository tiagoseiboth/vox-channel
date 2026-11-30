use std::fs;
use std::path::PathBuf;

use vox_channel::audio::encode_wav_i16;
use vox_channel::config::{AppConfig, StartMenuIndex};
use vox_channel::executor::{ExecOutcome, Executor};
use vox_channel::router::{route_transcript, Command, PowerAction};
use vox_channel::secrets::{load_api_key, save_api_key};
use vox_channel::steam::{build_steam_game, SteamLibraryIndex};
use vox_channel::stt::{locate_model, locate_whisper_server, WhisperManager};

#[test]
fn real_whisper_server_transcribes_wav_and_shuts_down_cleanly() {
    let model = if locate_model("ggml-small-q5_1.bin").is_some() {
        "ggml-small-q5_1.bin"
    } else if locate_model("ggml-base-q5_1.bin").is_some() {
        "ggml-base-q5_1.bin"
    } else {
        panic!("Nenhum modelo Whisper encontrado; execute scripts/setup-whisper.ps1");
    };
    if locate_whisper_server().is_none() {
        panic!("whisper-server.exe ausente; execute scripts/setup-whisper.ps1");
    }

    // Gera 1 segundo de silêncio 16 kHz mono válido
    let samples = vec![0i16; 16_000];
    let wav = encode_wav_i16(&samples, 16_000);

    let mut mgr = WhisperManager::new();
    let res = mgr.transcribe(&wav, model, 4, "Comandos em português: abrir Steam.");
    assert!(res.is_ok(), "whisper-server falhou: {res:?}");
    assert!(mgr.is_running());

    mgr.shutdown();
    assert!(!mgr.is_running());
}

#[test]
fn end_to_end_local_routing_and_destructive_gate_dry_run() {
    let mut cfg = AppConfig::default();
    cfg.scripts
        .insert("limpar".into(), "E:\\projetos\\dummy.bat".into());
    let mut map = std::collections::BTreeMap::new();
    map.insert("steam".into(), PathBuf::from("C:\\Steam\\Steam.lnk"));
    let idx = StartMenuIndex::from_entries(map);
    let steam = SteamLibraryIndex::from_games(vec![build_steam_game(
        "730".into(),
        "Counter-Strike 2".into(),
    )]);

    let cmd = route_transcript("abrir steam", &cfg, &idx, &steam, false);
    assert_eq!(
        cmd,
        Command::OpenApp {
            name: "steam".into(),
            target: "C:\\Steam\\Steam.lnk".into(),
        }
    );

    let cs_cmd = route_transcript("jogar cs2", &cfg, &idx, &steam, false);
    assert_eq!(
        cs_cmd,
        Command::OpenSteamGame {
            name: "Counter-Strike 2".into(),
            app_id: "730".into(),
        }
    );

    let mut exec = Executor::new(true);
    let power_cmd = route_transcript("desligar computador", &cfg, &idx, &steam, false);
    assert_eq!(power_cmd, Command::SystemPower(PowerAction::Shutdown));
    let out1 = exec.execute(power_cmd).unwrap();
    assert!(matches!(out1, ExecOutcome::NeedsConfirmation { .. }));

    let confirm_cmd = route_transcript("confirmar", &cfg, &idx, &steam, exec.gate.is_pending());
    let out2 = exec.execute(confirm_cmd).unwrap();
    match out2 {
        ExecOutcome::Executed(msg) => assert!(msg.contains("dry-run")),
        other => panic!("esperava Executed em dry-run, veio {other:?}"),
    }
}

#[test]
fn dpapi_integration_round_trip() {
    let mut dir = std::env::temp_dir();
    dir.push(format!("vox_int_dpapi_{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    let file = dir.join("secrets.bin");

    save_api_key(&file, "test-integration-key-9876").unwrap();
    assert_eq!(
        load_api_key(&file).unwrap().as_deref(),
        Some("test-integration-key-9876")
    );

    let _ = fs::remove_dir_all(&dir);
}
