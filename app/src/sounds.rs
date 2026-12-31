//! Short, quiet feedback tones synthesized in memory and played asynchronously via `PlaySoundW`.

use std::f32::consts::PI;
use std::sync::OnceLock;

use tinywispr_core::flow::SoundKind;

const SAMPLE_RATE: u32 = 16_000;

static START_WAV: OnceLock<Vec<u8>> = OnceLock::new();
static STOP_WAV: OnceLock<Vec<u8>> = OnceLock::new();
static ERROR_WAV: OnceLock<Vec<u8>> = OnceLock::new();

fn tone_wav(kind: SoundKind) -> &'static [u8] {
    match kind {
        SoundKind::Start => START_WAV.get_or_init(|| build_tone_wav(&[(540.0, 680.0, 52, 0.11)])),
        SoundKind::Stop => STOP_WAV.get_or_init(|| build_tone_wav(&[(640.0, 480.0, 52, 0.11)])),
        SoundKind::Error => ERROR_WAV.get_or_init(|| {
            build_tone_wav(&[
                (310.0, 290.0, 48, 0.13),
                (0.0, 0.0, 24, 0.0),
                (270.0, 250.0, 58, 0.13),
            ])
        }),
    }
}

/// Build a 16 kHz mono 16-bit PCM WAV buffer from `(start_hz, end_hz, duration_ms, amp)` segments.
fn build_tone_wav(segments: &[(f32, f32, u32, f32)]) -> Vec<u8> {
    let mut pcm: Vec<i16> = Vec::new();
    for &(f0, f1, ms, amp) in segments {
        let count = ((SAMPLE_RATE as u64 * ms as u64) / 1000) as usize;
        if count == 0 {
            continue;
        }
        if amp <= 0.0 || (f0 <= 0.0 && f1 <= 0.0) {
            pcm.resize(pcm.len() + count, 0);
            continue;
        }
        let mut phase = 0.0f32;
        for i in 0..count {
            let u = i as f32 / count as f32;
            // Smooth raised-cosine envelope prevents clicks at tone edges.
            let env = 0.5 - 0.5 * (2.0 * PI * u).cos();
            let freq = f0 + (f1 - f0) * u;
            phase += 2.0 * PI * freq / SAMPLE_RATE as f32;
            let sample = (phase.sin() * amp * env).clamp(-1.0, 1.0);
            pcm.push((sample * 32767.0) as i16);
        }
    }

    let data_bytes = (pcm.len() * 2) as u32;
    let mut wav = Vec::with_capacity(44 + data_bytes as usize);
    wav.extend_from_slice(b"RIFF");
    wav.extend_from_slice(&(36 + data_bytes).to_le_bytes());
    wav.extend_from_slice(b"WAVE");
    wav.extend_from_slice(b"fmt ");
    wav.extend_from_slice(&16u32.to_le_bytes());
    wav.extend_from_slice(&1u16.to_le_bytes()); // PCM
    wav.extend_from_slice(&1u16.to_le_bytes()); // mono
    wav.extend_from_slice(&SAMPLE_RATE.to_le_bytes());
    wav.extend_from_slice(&(SAMPLE_RATE * 2).to_le_bytes());
    wav.extend_from_slice(&2u16.to_le_bytes()); // block align
    wav.extend_from_slice(&16u16.to_le_bytes()); // bits per sample
    wav.extend_from_slice(b"data");
    wav.extend_from_slice(&data_bytes.to_le_bytes());
    for s in pcm {
        wav.extend_from_slice(&s.to_le_bytes());
    }
    wav
}

/// Play a short feedback sound without blocking.
pub fn play(kind: SoundKind) {
    #[cfg(windows)]
    {
        use std::ptr::null_mut;
        use windows_sys::Win32::Media::Audio::{PlaySoundW, SND_ASYNC, SND_MEMORY, SND_NODEFAULT};
        let wav = tone_wav(kind);
        unsafe {
            PlaySoundW(
                wav.as_ptr() as *const u16,
                null_mut(),
                SND_MEMORY | SND_ASYNC | SND_NODEFAULT,
            );
        }
    }
    #[cfg(not(windows))]
    {
        let _ = tone_wav(kind);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn synthesized_tones_are_valid_quiet_short_wavs() {
        for kind in [SoundKind::Start, SoundKind::Stop, SoundKind::Error] {
            let wav = tone_wav(kind);
            assert!(wav.len() > 44);
            assert_eq!(&wav[0..4], b"RIFF");
            assert_eq!(&wav[8..12], b"WAVE");
            assert_eq!(&wav[36..40], b"data");
            let data_len = u32::from_le_bytes([wav[40], wav[41], wav[42], wav[43]]) as usize;
            assert_eq!(data_len, wav.len() - 44);
            let samples: Vec<i16> = wav[44..]
                .as_chunks::<2>()
                .0
                .iter()
                .map(|c| i16::from_le_bytes([c[0], c[1]]))
                .collect();
            let peak = samples.iter().map(|s| s.unsigned_abs()).max().unwrap_or(0);
            assert!(peak > 500, "tone should be audible");
            assert!(peak < 8000, "tone should stay quiet (peak={peak})");
            assert!(samples.len() <= (SAMPLE_RATE as usize) / 4);
        }
    }
}
