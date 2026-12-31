//! Read and write 16 kHz mono 16-bit PCM WAV files, plus raw PCM `.part` journal helpers.

use std::fs::{self, File};
use std::io::{BufReader, BufWriter, Read, Write};
use std::path::Path;

pub const SAMPLE_RATE: u32 = 16_000;
pub const BYTES_PER_SEC: u64 = (SAMPLE_RATE as u64) * 2;

/// Convert f32 samples in `[-1, 1]` to 16-bit signed little-endian PCM bytes.
pub fn samples_to_i16_le(samples: &[f32], out: &mut Vec<u8>) {
    out.reserve(samples.len() * 2);
    for &s in samples {
        let clamped = s.clamp(-1.0, 1.0);
        let v = (clamped * 32767.0).round() as i16;
        out.extend_from_slice(&v.to_le_bytes());
    }
}

/// Duration in seconds of a raw 16 kHz mono 16-bit PCM file of `byte_len` bytes.
pub fn part_duration_secs(byte_len: u64) -> f32 {
    (byte_len / 2) as f32 / SAMPLE_RATE as f32
}

/// Write a 44-byte RIFF/WAVE PCM header for `data_bytes` of 16 kHz mono 16-bit PCM.
pub fn write_header(w: &mut impl Write, data_bytes: u32) -> std::io::Result<()> {
    let riff_size = 36u32.saturating_add(data_bytes);
    let byte_rate = SAMPLE_RATE * 2;
    w.write_all(b"RIFF")?;
    w.write_all(&riff_size.to_le_bytes())?;
    w.write_all(b"WAVE")?;
    w.write_all(b"fmt ")?;
    w.write_all(&16u32.to_le_bytes())?; // PCM fmt chunk size
    w.write_all(&1u16.to_le_bytes())?; // format = PCM
    w.write_all(&1u16.to_le_bytes())?; // channels = 1
    w.write_all(&SAMPLE_RATE.to_le_bytes())?;
    w.write_all(&byte_rate.to_le_bytes())?;
    w.write_all(&2u16.to_le_bytes())?; // block align
    w.write_all(&16u16.to_le_bytes())?; // bits per sample
    w.write_all(b"data")?;
    w.write_all(&data_bytes.to_le_bytes())?;
    Ok(())
}

/// Read a 16 kHz mono 16-bit PCM WAV file into `[-1, 1]` f32 samples.
/// Properly skips metadata chunks (`LIST`, `JUNK`, extra `fmt ` bytes, etc.).
pub fn read_wav(path: &Path) -> Result<Vec<f32>, String> {
    let bytes = fs::read(path).map_err(|e| format!("cannot read wav {}: {e}", path.display()))?;
    parse_wav(&bytes)
}

/// Parse a 16 kHz mono 16-bit PCM WAV from bytes.
pub fn parse_wav(bytes: &[u8]) -> Result<Vec<f32>, String> {
    if bytes.len() < 12 || &bytes[0..4] != b"RIFF" || &bytes[8..12] != b"WAVE" {
        return Err("not a RIFF/WAVE file".into());
    }

    let mut pos = 12usize;
    let mut got_fmt = false;
    let mut audio_format = 0u16;
    let mut channels = 0u16;
    let mut sample_rate = 0u32;
    let mut bits_per_sample = 0u16;
    let mut data_slice: Option<&[u8]> = None;

    while pos + 8 <= bytes.len() {
        let id = &bytes[pos..pos + 4];
        let size = u32::from_le_bytes([
            bytes[pos + 4],
            bytes[pos + 5],
            bytes[pos + 6],
            bytes[pos + 7],
        ]) as usize;
        pos += 8;
        let end = pos.saturating_add(size).min(bytes.len());
        let body = &bytes[pos..end];

        if id == b"fmt " {
            if body.len() < 16 {
                return Err("WAV fmt chunk too short".into());
            }
            audio_format = u16::from_le_bytes([body[0], body[1]]);
            channels = u16::from_le_bytes([body[2], body[3]]);
            sample_rate = u32::from_le_bytes([body[4], body[5], body[6], body[7]]);
            bits_per_sample = u16::from_le_bytes([body[14], body[15]]);
            got_fmt = true;
        } else if id == b"data" {
            data_slice = Some(body);
            if got_fmt {
                break;
            }
        }

        // RIFF chunks are padded to an even byte boundary.
        let padded = size.saturating_add(size & 1);
        pos = pos.saturating_add(padded);
    }

    if !got_fmt {
        return Err("WAV missing fmt chunk".into());
    }
    if audio_format != 1 {
        return Err(format!("unsupported WAV format {audio_format} (need PCM)"));
    }
    if channels != 1 {
        return Err(format!("unsupported WAV channels {channels} (need mono)"));
    }
    if sample_rate != SAMPLE_RATE {
        return Err(format!(
            "unsupported WAV sample rate {sample_rate} (need {SAMPLE_RATE})"
        ));
    }
    if bits_per_sample != 16 {
        return Err(format!(
            "unsupported WAV bit depth {bits_per_sample} (need 16-bit)"
        ));
    }

    let data = data_slice.ok_or_else(|| "WAV missing data chunk".to_string())?;
    let mut out = Vec::with_capacity(data.len() / 2);
    for pair in data.as_chunks::<2>().0 {
        let s = i16::from_le_bytes(*pair);
        out.push(s as f32 / 32768.0);
    }
    Ok(out)
}

/// Write f32 samples atomically as a 16 kHz mono 16-bit PCM WAV file.
pub fn write_wav(path: &Path, samples: &[f32]) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|e| format!("create wav dir: {e}"))?;
    }
    let tmp = path.with_extension("wav.tmp");
    let data_bytes = u32::try_from(samples.len().saturating_mul(2))
        .map_err(|_| "recording too large for WAV".to_string())?;

    let mut pcm = Vec::with_capacity(data_bytes as usize);
    samples_to_i16_le(samples, &mut pcm);

    let result = (|| -> std::io::Result<()> {
        let file = File::create(&tmp)?;
        let mut w = BufWriter::new(file);
        write_header(&mut w, data_bytes)?;
        w.write_all(&pcm)?;
        w.flush()?;
        w.into_inner().map_err(|e| e.into_error())?.sync_all()?;
        Ok(())
    })();

    if let Err(e) = result {
        let _ = fs::remove_file(&tmp);
        return Err(format!("write wav {}: {e}", path.display()));
    }

    fs::rename(&tmp, path).map_err(|e| {
        let _ = fs::remove_file(&tmp);
        format!("rename wav {}: {e}", path.display())
    })
}

/// Convert a raw 16-bit LE PCM `.part` journal into a valid WAV file atomically and delete `.part`.
/// Returns the duration in seconds.
pub fn finalize_part_to_wav(part_path: &Path, wav_path: &Path) -> Result<f32, String> {
    let meta =
        fs::metadata(part_path).map_err(|e| format!("stat part {}: {e}", part_path.display()))?;
    // Trim any trailing odd byte if the process crashed mid-sample.
    let pcm_len = meta.len() & !1;
    let data_bytes =
        u32::try_from(pcm_len).map_err(|_| "recording too large for WAV".to_string())?;

    if let Some(parent) = wav_path.parent() {
        fs::create_dir_all(parent).map_err(|e| format!("create wav dir: {e}"))?;
    }
    let tmp = wav_path.with_extension("wav.tmp");

    let copy_res = (|| -> std::io::Result<()> {
        let mut reader = BufReader::new(File::open(part_path)?).take(pcm_len);
        let mut writer = BufWriter::new(File::create(&tmp)?);
        write_header(&mut writer, data_bytes)?;
        std::io::copy(&mut reader, &mut writer)?;
        writer.flush()?;
        writer
            .into_inner()
            .map_err(|e| e.into_error())?
            .sync_all()?;
        Ok(())
    })();

    if let Err(e) = copy_res {
        let _ = fs::remove_file(&tmp);
        return Err(format!("finalize wav {}: {e}", wav_path.display()));
    }

    fs::rename(&tmp, wav_path).map_err(|e| {
        let _ = fs::remove_file(&tmp);
        format!("rename wav {}: {e}", wav_path.display())
    })?;
    let _ = fs::remove_file(part_path);
    Ok(part_duration_secs(pcm_len))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trip_wav_and_part_finalize() {
        let dir = std::env::temp_dir().join(format!("tinywispr-wav-test-{}", std::process::id()));
        let _ = fs::create_dir_all(&dir);
        let samples: Vec<f32> = (0..1600).map(|i| ((i as f32) * 0.05).sin() * 0.5).collect();
        let wav_path = dir.join("roundtrip.wav");
        write_wav(&wav_path, &samples).expect("write_wav");
        let read_back = read_wav(&wav_path).expect("read_wav");
        assert_eq!(read_back.len(), samples.len());
        for (a, b) in samples.iter().zip(&read_back) {
            assert!((a - b).abs() < 1e-3, "{a} vs {b}");
        }

        // Test .part -> .wav with an extra trailing odd byte (simulating crash mid-sample).
        let part_path = dir.join("99.part");
        let mut raw = Vec::new();
        samples_to_i16_le(&samples, &mut raw);
        raw.push(0xAA); // odd byte
        fs::write(&part_path, &raw).expect("write part");

        let recovered_wav = dir.join("recovered.wav");
        let secs = finalize_part_to_wav(&part_path, &recovered_wav).expect("finalize");
        assert!(!part_path.exists());
        assert!((secs - 0.1).abs() < 1e-4);
        let rec_samples = read_wav(&recovered_wav).expect("read recovered");
        assert_eq!(rec_samples.len(), samples.len());

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn reads_repo_jfk_with_list_chunk() {
        let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/data/jfk.wav");
        let samples = read_wav(&path).expect("read jfk.wav");
        assert!(samples.len() > 16_000 * 10, "expected ~11 s of audio");
    }
}
