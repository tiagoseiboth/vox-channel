# VoxChannel Implementation Plan

> **Execution:** Follow this plan task-by-task within the user-authorized scope. If the installed environment provides an executing-plans skill, read it before use; this catalog entry does not bundle that dependency.

**Goal:** Build **VoxChannel**, a lightweight native Windows 11 voice command & Q&A system-tray application in Rust with Push-to-talk (`Left Alt + G`), local `whisper.cpp` STT (`whisper-server.exe` with idle RAM unload), local command execution, Gemini Interactions API v1 fallback, and a 180+ Hz MPO-friendly static overlay + Competitive Mode.

**Architecture:** Four isolated OS threads communicate via lock-free channels/Win32 messages: (1) dedicated `WH_KEYBOARD_LL` hook thread (`~1-5 µs`), (2) Win32 UI thread (`Shell_NotifyIconW` tray, static GDI overlay hidden via `SW_HIDE` when idle, on-demand settings dialog), (3) on-demand WASAPI 16 kHz mono audio capture thread via `cpal`, and (4) `BELOW_NORMAL` worker thread running `whisper-server.exe` (bound to a Windows Job Object and terminated after idle timeout), deterministic pt-BR router, Gemini Interactions API `v1` client (`ureq`), safe Win32/CoreAudio/SendInput executor with 8 s confirmation gate, and STA SAPI TTS thread.

**Tech Stack:** Rust (`edition = "2021"`), `windows` 0.58.0, `cpal` 0.15.3, `ureq` 2.12.1 (`json`), `serde` / `serde_json`, `thiserror`, `unicode-normalization`, `strsim`, `ggml-org/whisper.cpp` `v1.8.4` (`whisper-bin-x64.zip`), Gemini Interactions API `v1`.

---

### Task 1: Scaffolding, Whisper Runtime Setup & Documentation Alignment

**Files:**
- Modify: `docs/DESIGN.md`
- Create: `Cargo.toml`, `.gitignore`, `scripts/setup-whisper.ps1`, `README.md`

**Steps:**
1. Update `docs/DESIGN.md` to reflect `whisper-server.exe` managed via Windows Job Object (`JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE`) instead of `LoadLibraryW` raw C-struct FFI.
2. Create `Cargo.toml` with release profile (`opt-level = 3`, `lto = "thin"`, `codegen-units = 1`, `strip = true`), library + binary targets (`vox_channel`, `vox-channel`).
3. Create `scripts/setup-whisper.ps1` to download `whisper-bin-x64.zip` (`v1.8.4`) and quantized `ggml-base-q5_1.bin` / `ggml-small-q5_1.bin` models idempotently, then verify `whisper-server.exe --help` CLI flags.

---

### Task 2: Logging, Configuration, Start Menu Index & DPAPI Secrets

**Files:**
- Create: `src/logging.rs`, `src/config.rs`, `src/secrets.rs`
- Test: inline `#[cfg(test)]` + `tests/integration_tests.rs`

**Steps:**
1. Write unit tests for `AppConfig` JSON round-trip, default `Left Alt + G` hotkey, and real Windows DPAPI encryption/decryption round-trip (verifying ciphertext does not contain plaintext key).
2. Implement rotating file logger (`%LOCALAPPDATA%\VoxChannel\vox-channel.log`), `AppConfig` + `StartMenuIndex` (`.lnk` scan) + `HKCU\...\Run` autostart helper, and `secrets.rs` (`CryptProtectData` / `CryptUnprotectData` + `GEMINI_API_KEY` env fallback).
3. Verify tests compile and pass (`cargo test`).

---

### Task 3: Push-to-Talk Global Hook (`WH_KEYBOARD_LL`), WASAPI Audio & Whisper Server STT

**Files:**
- Create: `src/hotkey.rs`, `src/audio.rs`, `src/stt.rs`
- Test: inline `#[cfg(test)]` + `tests/integration_tests.rs`

**Steps:**
1. Write unit tests for `HotkeyStateMachine` (`VK_LMENU` vs `VK_RMENU`, `WM_SYSKEYDOWN` + `WM_KEYDOWN`, suppression of `G`, release on modifier or main key, reset, capture mode), audio resampling/WAV header (48 kHz stereo -> 16 kHz mono RIFF), and Whisper transcript cleaning + multipart body builder.
2. Implement `hotkey.rs` (lock-free callback + dedicated `GetMessageW` thread + neutral `VK_NONAME` menu-focus mitigation), `audio.rs` (`cpal` WASAPI on-demand capture + in-memory `PlaySoundW` feedback beeps), and `stt.rs` (`WhisperManager` with Job Object, parallel `prewarm()`, `/inference` multipart upload, `unload_if_idle()`).
3. Run `cargo test` including real `whisper-server.exe` integration test and verify zero orphan `whisper-server.exe` processes.

---

### Task 4: Layer 1 Router, Layer 2 Gemini API v1 Client, Safe Executor & SAPI TTS

**Files:**
- Create: `src/router.rs`, `src/gemini.rs`, `src/executor.rs`, `src/tts.rs`
- Test: inline `#[cfg(test)]` + `tests/integration_tests.rs`

**Steps:**
1. Write unit tests for pt-BR normalization, spoken numbers (`0..100`), fuzzy matching, confirmation matching, Gemini `v1/interactions` HTTP mock (headers, `store: false`, `function_call`, `model_output`, error handling, rejecting unregistered scripts), and `ConfirmationGate` 8 s TTL.
2. Implement `router.rs`, `gemini.rs`, `executor.rs` (`ShellExecuteW`, CoreAudio `IAudioEndpointVolume`, media keys, window management, UIPI elevation check + Unicode `SendInput`, `EnumWindows`/`WM_CLOSE`, `ExitWindowsEx`/`SetSuspendState` with `--dry-run-power`), and `tts.rs` (STA `ISpVoice`).
3. Verify `cargo test` passes.

---

### Task 5: Native Win32 UI (MPO-Friendly Overlay, System Tray, On-Demand Settings) & Orchestrator

**Files:**
- Create: `src/ui/mod.rs`, `src/ui/overlay.rs`, `src/ui/tray.rs`, `src/ui/settings.rs`, `src/lib.rs`, `src/main.rs`

**Steps:**
1. Implement `overlay.rs` (`WS_POPUP | WS_EX_TOPMOST | WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW`, `SW_HIDE` when idle, static GDI opaque paint, `SHQueryUserNotificationState` + borderless detection, Competitive Mode audio-only suppression, `[Copiar]` clipboard + `[Confirmar]/[Cancelar]` buttons, hover timer pause).
2. Implement `tray.rs` (32x32 programmatic `CreateIconIndirect`, `Shell_NotifyIconW`, context menu, `WTSRegisterSessionNotification`), `settings.rs` (on-demand Win32 dialog destroyed on close with hotkey capture, mic selector, Whisper/Gemini settings, DPAPI key entry), and `main.rs` (`CreateMutexW` single instance, 4-thread wiring, `--dry-run-power`).
3. Run `cargo test`, `cargo clippy --all-targets -- -D warnings`, and `cargo build --release`.
