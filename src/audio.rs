use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Instant;

use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use cpal::{SampleFormat, Stream};
use thiserror::Error;
use windows::core::PCWSTR;
use windows::Win32::Media::Audio::{PlaySoundW, SND_ASYNC, SND_MEMORY, SND_NODEFAULT};

pub const TARGET_SAMPLE_RATE: u32 = 16_000;

#[derive(Debug, Error)]
pub enum AudioError {
    #[error("Nenhum dispositivo de microfone disponível.")]
    NoInputDevice,
    #[error("Erro ao configurar captura de áudio: {0}")]
    Stream(String),
}

#[derive(Debug, Clone)]
pub struct RecordedAudio {
    pub wav_bytes: Vec<u8>,
    pub duration_ms: u64,
    pub peak_rms: f32,
}

pub fn list_input_devices() -> Vec<String> {
    let host = cpal::default_host();
    let Ok(devices) = host.input_devices() else {
        return Vec::new();
    };
    devices.filter_map(|d| d.name().ok()).collect()
}

/// Gerencia captura WASAPI sob demanda: abre o microfone só durante o Push-to-talk.
pub struct AudioRecorder {
    active_stream: Option<Stream>,
    buffer: Arc<Mutex<Vec<f32>>>,
    source_sample_rate: u32,
    source_channels: usize,
    started_at: Option<Instant>,
    error_flag: Arc<AtomicBool>,
}

impl Default for AudioRecorder {
    fn default() -> Self {
        Self::new()
    }
}

impl AudioRecorder {
    pub fn new() -> Self {
        Self {
            active_stream: None,
            buffer: Arc::new(Mutex::new(Vec::new())),
            source_sample_rate: TARGET_SAMPLE_RATE,
            source_channels: 1,
            started_at: None,
            error_flag: Arc::new(AtomicBool::new(false)),
        }
    }

    pub fn is_recording(&self) -> bool {
        self.active_stream.is_some()
    }

    pub fn start(&mut self, preferred_device: Option<&str>) -> Result<(), AudioError> {
        self.abort();

        let host = cpal::default_host();
        let device = if let Some(name) = preferred_device.filter(|s| !s.trim().is_empty()) {
            host.input_devices()
                .ok()
                .and_then(|mut it| it.find(|d| d.name().ok().as_deref() == Some(name)))
                .or_else(|| host.default_input_device())
        } else {
            host.default_input_device()
        }
        .ok_or(AudioError::NoInputDevice)?;

        let supported = device
            .default_input_config()
            .map_err(|e| AudioError::Stream(e.to_string()))?;

        let sample_rate = supported.sample_rate().0;
        let channels = supported.channels() as usize;
        let sample_format = supported.sample_format();
        let dev_name = device.name().unwrap_or_else(|_| "<desconhecido>".into());
        crate::logging::info(&format!(
            "WASAPI captura: '{dev_name}' ({sample_rate} Hz, {channels} ch, {sample_format:?})"
        ));
        let config: cpal::StreamConfig = supported.into();

        // Pré-aloca ~10s de buffer mono equivalente para evitar realocações durante a fala
        let buf = Arc::new(Mutex::new(Vec::with_capacity(
            (sample_rate as usize) * channels * 10,
        )));
        let err_flag = Arc::new(AtomicBool::new(false));

        let buf_cb = buf.clone();
        let err_cb = err_flag.clone();
        let err_fn = move |err: cpal::StreamError| {
            crate::logging::warn(&format!("Erro no stream WASAPI: {err}"));
            err_cb.store(true, Ordering::Relaxed);
        };

        let stream = match sample_format {
            SampleFormat::F32 => device.build_input_stream(
                &config,
                move |data: &[f32], _| {
                    if let Ok(mut g) = buf_cb.lock() {
                        g.extend_from_slice(data);
                    }
                },
                err_fn,
                None,
            ),
            SampleFormat::I16 => device.build_input_stream(
                &config,
                move |data: &[i16], _| {
                    if let Ok(mut g) = buf_cb.lock() {
                        g.extend(data.iter().map(|&s| s as f32 / 32768.0));
                    }
                },
                err_fn,
                None,
            ),
            SampleFormat::U16 => device.build_input_stream(
                &config,
                move |data: &[u16], _| {
                    if let Ok(mut g) = buf_cb.lock() {
                        g.extend(data.iter().map(|&s| (s as f32 - 32768.0) / 32768.0));
                    }
                },
                err_fn,
                None,
            ),
            other => {
                return Err(AudioError::Stream(format!(
                    "Formato de áudio não suportado: {other:?}"
                )));
            }
        }
        .map_err(|e| AudioError::Stream(e.to_string()))?;

        stream.play().map_err(|e| AudioError::Stream(e.to_string()))?;

        self.active_stream = Some(stream);
        self.buffer = buf;
        self.source_sample_rate = sample_rate;
        self.source_channels = channels.max(1);
        self.started_at = Some(Instant::now());
        self.error_flag = err_flag;
        Ok(())
    }

    pub fn stop(&mut self) -> Result<RecordedAudio, AudioError> {
        let stream = self.active_stream.take();
        drop(stream); // Libera imediatamente o microfone WASAPI

        let elapsed_ms = self
            .started_at
            .take()
            .map(|t| t.elapsed().as_millis() as u64)
            .unwrap_or(0);

        if self.error_flag.load(Ordering::Relaxed) {
            return Err(AudioError::Stream(
                "Dispositivo de microfone desconectado durante a gravação.".into(),
            ));
        }

        let raw = self
            .buffer
            .lock()
            .map(|mut g| std::mem::take(&mut *g))
            .unwrap_or_default();

        let mono_16k = resample_to_mono_16k(&raw, self.source_channels, self.source_sample_rate);
        let peak_rms = compute_rms(&mono_16k);
        let padded_16k = pad_silence_16k(&mono_16k, 250);
        let wav_bytes = encode_wav_i16(&padded_16k, TARGET_SAMPLE_RATE);

        let sample_duration_ms = ((mono_16k.len() as u64) * 1000) / (TARGET_SAMPLE_RATE as u64);
        let duration_ms = sample_duration_ms.max(elapsed_ms.min(sample_duration_ms + 150));
        crate::logging::info(&format!(
            "Captura encerrada: {} ms úteis, peak_rms={:.4}",
            duration_ms, peak_rms
        ));

        Ok(RecordedAudio {
            wav_bytes,
            duration_ms,
            peak_rms,
        })
    }

    pub fn abort(&mut self) {
        if let Some(stream) = self.active_stream.take() {
            drop(stream);
        }
        self.started_at = None;
        if let Ok(mut g) = self.buffer.lock() {
            g.clear();
        }
    }
}

pub fn resample_to_mono_16k(interleaved: &[f32], channels: usize, src_rate: u32) -> Vec<i16> {
    if interleaved.is_empty() || channels == 0 || src_rate == 0 {
        return Vec::new();
    }

    let frame_count = interleaved.len() / channels;
    if frame_count == 0 {
        return Vec::new();
    }

    let mut mono = Vec::with_capacity(frame_count);
    for frame in interleaved.chunks_exact(channels) {
        let sum: f32 = frame.iter().copied().sum();
        mono.push((sum / channels as f32).clamp(-1.0, 1.0));
    }

    if src_rate == TARGET_SAMPLE_RATE {
        return mono
            .into_iter()
            .map(|s| (s * 32767.0).round() as i16)
            .collect();
    }

    let out_len = ((frame_count as u64 * TARGET_SAMPLE_RATE as u64) / src_rate as u64) as usize;
    let mut out = Vec::with_capacity(out_len.max(1));
    let ratio = src_rate as f64 / TARGET_SAMPLE_RATE as f64;

    if ratio > 1.0 {
        // Filtro anti-aliasing por média ponderada em janela antes de subamostrar (preserva fricativas como 's'/'st')
        let half_win = ratio * 0.5;
        let max_idx = (mono.len() - 1) as isize;
        for i in 0..out_len {
            let center = (i as f64 + 0.5) * ratio;
            let start = ((center - half_win).floor() as isize).max(0);
            let end = ((center + half_win).ceil() as isize).min(max_idx);
            let mut acc = 0.0f64;
            let mut weight_sum = 0.0f64;
            for j in start..=end {
                let dist = (j as f64 - center).abs();
                let w = (1.0 - dist / (half_win + 0.5)).max(0.1);
                acc += mono[j as usize] as f64 * w;
                weight_sum += w;
            }
            let filtered = if weight_sum > 0.0 {
                (acc / weight_sum) as f32
            } else {
                0.0
            };
            out.push((filtered.clamp(-1.0, 1.0) * 32767.0).round() as i16);
        }
    } else {
        for i in 0..out_len {
            let src_pos = i as f64 * ratio;
            let idx = src_pos.floor() as usize;
            let frac = (src_pos - idx as f64) as f32;
            let s0 = mono[idx.min(mono.len() - 1)];
            let s1 = mono[(idx + 1).min(mono.len() - 1)];
            let interp = s0 + (s1 - s0) * frac;
            out.push((interp * 32767.0).round() as i16);
        }
    }

    out
}

/// Adiciona margem de silêncio antes/depois para evitar que o Whisper corte sílabas iniciais ou finais.
pub fn pad_silence_16k(samples: &[i16], pad_ms: u32) -> Vec<i16> {
    let pad_samples = ((TARGET_SAMPLE_RATE as u64 * pad_ms as u64) / 1000) as usize;
    let mut padded = Vec::with_capacity(samples.len() + pad_samples * 2);
    padded.resize(pad_samples, 0);
    padded.extend_from_slice(samples);
    padded.resize(padded.len() + pad_samples, 0);
    padded
}

pub fn encode_wav_i16(samples: &[i16], sample_rate: u32) -> Vec<u8> {
    let data_bytes = (samples.len() * 2) as u32;
    let riff_size = 36 + data_bytes;
    let byte_rate = sample_rate * 2;

    let mut wav = Vec::with_capacity(44 + data_bytes as usize);
    wav.extend_from_slice(b"RIFF");
    wav.extend_from_slice(&riff_size.to_le_bytes());
    wav.extend_from_slice(b"WAVE");
    wav.extend_from_slice(b"fmt ");
    wav.extend_from_slice(&16u32.to_le_bytes()); // PCM chunk size
    wav.extend_from_slice(&1u16.to_le_bytes()); // PCM format
    wav.extend_from_slice(&1u16.to_le_bytes()); // Mono
    wav.extend_from_slice(&sample_rate.to_le_bytes());
    wav.extend_from_slice(&byte_rate.to_le_bytes());
    wav.extend_from_slice(&2u16.to_le_bytes()); // Block align
    wav.extend_from_slice(&16u16.to_le_bytes()); // Bits per sample
    wav.extend_from_slice(b"data");
    wav.extend_from_slice(&data_bytes.to_le_bytes());
    for &s in samples {
        wav.extend_from_slice(&s.to_le_bytes());
    }
    wav
}

fn compute_rms(samples: &[i16]) -> f32 {
    if samples.is_empty() {
        return 0.0;
    }
    let sum_sq: f64 = samples
        .iter()
        .map(|&s| {
            let f = s as f64 / 32768.0;
            f * f
        })
        .sum();
    (sum_sq / samples.len() as f64).sqrt() as f32
}

/// Beeps sutis em memória reproduzidos via `PlaySoundW` sem bloquear a thread de áudio/UI.
pub struct SoundFeedback {
    start_wav: Vec<u8>,
    stop_wav: Vec<u8>,
    error_wav: Vec<u8>,
}

impl Default for SoundFeedback {
    fn default() -> Self {
        Self::new()
    }
}

impl SoundFeedback {
    pub fn new() -> Self {
        Self {
            start_wav: generate_tone_wav(740.0, 55, 0.14),
            stop_wav: generate_tone_wav(520.0, 50, 0.12),
            error_wav: generate_tone_wav(290.0, 110, 0.16),
        }
    }

    pub fn play_start(&self, enabled: bool) {
        if enabled {
            play_wav_memory(&self.start_wav);
        }
    }

    pub fn play_stop(&self, enabled: bool) {
        if enabled {
            play_wav_memory(&self.stop_wav);
        }
    }

    pub fn play_error(&self, enabled: bool) {
        if enabled {
            play_wav_memory(&self.error_wav);
        }
    }
}

fn generate_tone_wav(freq_hz: f32, duration_ms: u32, amplitude: f32) -> Vec<u8> {
    let rate = 22_050u32;
    let total = (rate * duration_ms / 1000) as usize;
    let fade = (total / 5).max(1);
    let mut samples = Vec::with_capacity(total);
    for i in 0..total {
        let t = i as f32 / rate as f32;
        let env = if i < fade {
            i as f32 / fade as f32
        } else if i > total - fade {
            (total - i) as f32 / fade as f32
        } else {
            1.0
        };
        let v = (2.0 * std::f32::consts::PI * freq_hz * t).sin() * amplitude * env;
        samples.push((v * 32767.0).round() as i16);
    }
    encode_wav_i16(&samples, rate)
}

fn play_wav_memory(wav: &[u8]) {
    unsafe {
        let _ = PlaySoundW(
            PCWSTR(wav.as_ptr() as *const u16),
            None,
            SND_MEMORY | SND_ASYNC | SND_NODEFAULT,
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resample_48k_stereo_to_16k_mono_produces_valid_wav() {
        // 1 segundo de áudio 48 kHz estéreo (48_000 frames * 2 canais)
        let mut stereo = Vec::with_capacity(48_000 * 2);
        for i in 0..48_000 {
            let v = ((i as f32 / 48_000.0) * 440.0 * 2.0 * std::f32::consts::PI).sin() * 0.5;
            stereo.push(v);
            stereo.push(v);
        }
        let mono_16k = resample_to_mono_16k(&stereo, 2, 48_000);
        assert_eq!(mono_16k.len(), 16_000);

        let wav = encode_wav_i16(&mono_16k, 16_000);
        assert_eq!(&wav[0..4], b"RIFF");
        assert_eq!(&wav[8..12], b"WAVE");
        assert_eq!(u32::from_le_bytes(wav[24..28].try_into().unwrap()), 16_000);
        assert_eq!(wav.len(), 44 + 16_000 * 2);

        let padded = pad_silence_16k(&mono_16k, 250);
        assert_eq!(padded.len(), 16_000 + 4000 * 2);
        assert!(padded[..4000].iter().all(|&s| s == 0));
        assert!(padded[padded.len() - 4000..].iter().all(|&s| s == 0));
    }

    #[test]
    fn anti_aliasing_attenuates_above_nyquist_on_48k_to_16k() {
        // Tom de 18 kHz em 48 kHz (acima de Nyquist de 8 kHz) deve ser atenuado no downsample
        let mut high_freq = Vec::with_capacity(4800);
        for i in 0..4800 {
            let v = ((i as f32 / 48_000.0) * 18_000.0 * 2.0 * std::f32::consts::PI).sin();
            high_freq.push(v);
        }
        let down = resample_to_mono_16k(&high_freq, 1, 48_000);
        let rms = compute_rms(&down);
        assert!(rms < 0.25, "esperava atenuação anti-aliasing, veio rms={rms}");
    }
}
