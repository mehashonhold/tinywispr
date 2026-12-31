//! Integration tests for the recognizer worker, panic recovery,
//! abort handling, fast consecutive dictations, and orphan `.part` recovery.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::mpsc;
use std::time::{Duration, Instant};

use tinywispr_core::history::{EntryState, History};
use tinywispr_core::recognizer::{self, Cmd, Job, Out};
use tinywispr_core::text::Fix;
use tinywispr_core::wav;

const JFK_EXPECTED: &str = "And so my fellow Americans. Ask not what your country can do for you. Ask what you can do for your country.";
const SHORT_EXPECTED: &str = "Can we move the meeting to Thursday afternoon?";
const LONG_PREFIX: &str = "I looked at the report this morning, and most of it is";

fn workspace_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .expect("workspace root")
        .to_path_buf()
}

fn dev_models_dir() -> Option<PathBuf> {
    let dir = workspace_root().join(".dev").join("models");
    if dir.join("en-ru-uk.tzf").exists() && dir.join("silero_vad.onnx").exists() {
        Some(dir)
    } else {
        eprintln!(
            "SKIPPED: .dev/models not found at {} (run fetch_included or unpack models for integration tests)",
            dir.display()
        );
        None
    }
}

fn temp_dir(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("tinywispr-int-{name}-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).expect("mkdir temp");
    dir
}

/// Stream PCM into the recognizer in 200 ms chunks (3200 samples), then send End.
fn feed_chunks(rec: &recognizer::Recognizer, id: u64, pcm: &[f32], chunk_samples: usize) {
    for chunk in pcm.chunks(chunk_samples) {
        rec.send(Cmd::Audio {
            id,
            pcm: chunk.to_vec(),
        })
        .expect("send audio");
    }
    rec.send(Cmd::End { id }).expect("send end");
}

fn wait_for_final(
    rx: &mpsc::Receiver<Out>,
    id: u64,
) -> (String, String, Option<String>, f32, usize) {
    let mut partials = 0usize;
    let deadline = Instant::now() + Duration::from_secs(60);
    loop {
        let rem = deadline.saturating_duration_since(Instant::now());
        assert!(!rem.is_zero(), "timed out waiting for Final({id})");
        match rx.recv_timeout(rem).expect("recv out") {
            Out::Partial { id: pid, .. } if pid == id => partials += 1,
            Out::Final {
                id: fid,
                text,
                lang,
                audio,
                secs,
            } if fid == id => return (text, lang, audio, secs, partials),
            Out::Failed {
                id: fid, message, ..
            } if fid == id => {
                panic!("dictation {id} unexpectedly failed: {message}");
            }
            _ => {}
        }
    }
}

#[test]
fn jfk_without_and_with_preview() {
    let Some(models) = dev_models_dir() else {
        return;
    };
    let rec_dir = temp_dir("jfk");
    let jfk_path = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/data/jfk.wav");
    let pcm = wav::read_wav(&jfk_path).expect("read jfk.wav");

    let (tx, rx) = mpsc::channel();
    let rec = recognizer::spawn(models, rec_dir.clone(), move |o| {
        let _ = tx.send(o);
    });

    // Warm up / without preview.
    let t0 = Instant::now();
    rec.send(Cmd::Begin(Job {
        id: 1,
        langs: vec!["en".into()],
        preview: false,
        keep_audio: true,
        ..Job::default()
    }))
    .expect("begin 1");
    feed_chunks(&rec, 1, &pcm, 3200);
    let (text1, lang1, audio1, secs1, partials1) = wait_for_final(&rx, 1);
    let dur_cold = t0.elapsed();
    assert_eq!(text1, JFK_EXPECTED);
    assert_eq!(lang1, "en");
    assert_eq!(partials1, 0);
    assert!(secs1 > 10.0);
    let wav1 = audio1.expect("keep_audio should produce wav");
    assert!(rec_dir.join(&wav1).exists());

    // Warm run without preview (model already loaded).
    let t1 = Instant::now();
    rec.send(Cmd::Begin(Job {
        id: 2,
        langs: vec!["en".into()],
        preview: false,
        keep_audio: false,
        ..Job::default()
    }))
    .expect("begin 2");
    feed_chunks(&rec, 2, &pcm, 3200);
    let (text2, _, audio2, _, partials2) = wait_for_final(&rx, 2);
    let dur_no_preview = t1.elapsed();
    assert_eq!(text2, JFK_EXPECTED);
    assert!(audio2.is_none());
    assert_eq!(partials2, 0);

    // Warm run with preview enabled; feed in paced chunks so live Session runs during speech,
    // and measure key-up (End) to Final latency separately from total wall time.
    let t2 = Instant::now();
    rec.send(Cmd::Begin(Job {
        id: 3,
        langs: vec!["en".into()],
        preview: true,
        keep_audio: false,
        ..Job::default()
    }))
    .expect("begin 3");
    for chunk in pcm.chunks(8000) {
        rec.send(Cmd::Audio {
            id: 3,
            pcm: chunk.to_vec(),
        })
        .expect("send audio 3");
        // Small gap so live preview receives chunks before End arrives.
        std::thread::sleep(Duration::from_millis(15));
    }
    let end_sent = Instant::now();
    rec.send(Cmd::End { id: 3 }).expect("end 3");
    let (text3, _, _, _, partials3) = wait_for_final(&rx, 3);
    let dur_preview = t2.elapsed();
    let tail_preview = end_sent.elapsed();
    assert_eq!(text3, JFK_EXPECTED);
    assert!(
        partials3 > 0,
        "expected at least one Partial when preview=true"
    );

    eprintln!(
        "TIMING jfk.wav: cold_no_preview={:.0}ms, warm_no_preview={:.0}ms, warm_with_preview={:.0}ms (end_to_final={:.0}ms, partials={partials3})",
        dur_cold.as_secs_f64() * 1000.0,
        dur_no_preview.as_secs_f64() * 1000.0,
        dur_preview.as_secs_f64() * 1000.0,
        tail_preview.as_secs_f64() * 1000.0,
    );

    rec.shutdown();
    let _ = fs::remove_dir_all(&rec_dir);
}

#[test]
fn short_and_long_dev_audio_with_and_without_preview() {
    let Some(models) = dev_models_dir() else {
        return;
    };
    let short_path = workspace_root().join(".dev/audio/short.wav");
    let long_path = workspace_root().join(".dev/audio/long.wav");
    if !short_path.exists() || !long_path.exists() {
        eprintln!("SKIPPED: .dev/audio/short.wav or long.wav missing");
        return;
    }

    let short_pcm = wav::read_wav(&short_path).expect("read short.wav");
    let long_pcm = wav::read_wav(&long_path).expect("read long.wav");
    let rec_dir = temp_dir("dev-audio");

    let (tx, rx) = mpsc::channel();
    let rec = recognizer::spawn(models, rec_dir.clone(), move |o| {
        let _ = tx.send(o);
    });

    // short.wav in English with a user fix applied.
    rec.send(Cmd::Begin(Job {
        id: 1,
        langs: vec!["en".into()],
        preview: false,
        fixes: vec![Fix {
            heard: "thursday".into(),
            written: "Thursday".into(),
        }],
        ..Job::default()
    }))
    .expect("begin short");
    feed_chunks(&rec, 1, &short_pcm, 3200);
    let (short_text, short_lang, _, _, _) = wait_for_final(&rx, 1);
    assert_eq!(short_lang, "en");
    assert_eq!(short_text, SHORT_EXPECTED);

    // long.wav without preview (warm, single language).
    let t0 = Instant::now();
    rec.send(Cmd::Begin(Job {
        id: 2,
        langs: vec!["en".into()],
        preview: false,
        ..Job::default()
    }))
    .expect("begin long no preview");
    feed_chunks(&rec, 2, &long_pcm, 3200);
    let (long_text_a, _, _, _, _) = wait_for_final(&rx, 2);
    let dur_long_no_preview = t0.elapsed();
    assert!(
        long_text_a.starts_with(LONG_PREFIX),
        "long.wav unexpected text: {long_text_a:?}"
    );

    // long.wav with preview (warm).
    let t1 = Instant::now();
    rec.send(Cmd::Begin(Job {
        id: 3,
        langs: vec!["en".into()],
        preview: true,
        ..Job::default()
    }))
    .expect("begin long preview");
    for chunk in long_pcm.chunks(16_000) {
        rec.send(Cmd::Audio {
            id: 3,
            pcm: chunk.to_vec(),
        })
        .expect("send long chunk");
        std::thread::sleep(Duration::from_millis(15));
    }
    let end_sent = Instant::now();
    rec.send(Cmd::End { id: 3 }).expect("end long preview");
    let (long_text_b, _, _, _, partials) = wait_for_final(&rx, 3);
    let dur_long_preview = t1.elapsed();
    let tail_long_preview = end_sent.elapsed();
    assert_eq!(
        long_text_b, long_text_a,
        "preview must never alter final text"
    );
    assert!(partials > 0, "expected live partials on long.wav");

    // Multi-language LID switch test: start with hint "bn" on English long.wav -> must switch to "en".
    rec.send(Cmd::Begin(Job {
        id: 4,
        langs: vec!["en".into(), "bn".into()],
        last_lang: Some("bn".into()),
        preview: false,
        ..Job::default()
    }))
    .expect("begin lid switch");
    feed_chunks(&rec, 4, &long_pcm, 16_000);
    let (lid_text, lid_lang, _, _, _) = wait_for_final(&rx, 4);
    assert_eq!(
        lid_lang, "en",
        "LID should switch from bn hint to en on long.wav"
    );
    assert_eq!(lid_text, long_text_a);

    // A short clip whose raw probability is only 0.19, though nothing else comes close.
    rec.send(Cmd::Begin(Job {
        id: 5,
        langs: vec!["en".into(), "bn".into()],
        last_lang: Some("bn".into()),
        ..Job::default()
    }))
    .expect("begin short switch");
    feed_chunks(&rec, 5, &short_pcm, 16_000);
    let (text, lang, ..) = wait_for_final(&rx, 5);
    assert_eq!((text.as_str(), lang.as_str()), (SHORT_EXPECTED, "en"));

    eprintln!(
        "TIMING long.wav: warm_no_preview={:.0}ms, warm_with_preview={:.0}ms (end_to_final={:.0}ms, partials={partials})",
        dur_long_no_preview.as_secs_f64() * 1000.0,
        dur_long_preview.as_secs_f64() * 1000.0,
        tail_long_preview.as_secs_f64() * 1000.0,
    );

    rec.shutdown();
    let _ = fs::remove_dir_all(&rec_dir);
}

#[test]
fn forced_panic_preserves_recording_and_worker_survives() {
    let Some(models) = dev_models_dir() else {
        return;
    };
    let short_path = workspace_root().join(".dev/audio/short.wav");
    let pcm = if short_path.exists() {
        wav::read_wav(&short_path).expect("read short.wav")
    } else {
        wav::read_wav(&Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/data/jfk.wav"))
            .expect("read jfk.wav")
    };
    let rec_dir = temp_dir("panic");

    let (tx, rx) = mpsc::channel();
    let rec = recognizer::spawn(models, rec_dir.clone(), move |o| {
        let _ = tx.send(o);
    });

    // Inject a panic on dictation 1.
    rec.inject_panic_once();
    rec.send(Cmd::Begin(Job {
        id: 1,
        langs: vec!["en".into()],
        keep_audio: false, // Even when keep_audio is false, failure MUST keep the recording!
        ..Job::default()
    }))
    .expect("begin 1");
    feed_chunks(&rec, 1, &pcm, 3200);

    let failed_wav = match rx
        .recv_timeout(Duration::from_secs(30))
        .expect("recv failed")
    {
        Out::Failed {
            id: 1,
            audio: Some(name),
            secs,
            ..
        } => {
            let spoken = pcm.len() as f32 / 16_000.0;
            assert!((secs - spoken).abs() < 0.01, "kept {secs} s of {spoken} s");
            assert!(
                rec_dir.join(&name).exists(),
                "failed wav must exist on disk"
            );
            name
        }
        other => panic!("expected Out::Failed with audio, got {other:?}"),
    };

    // Worker must survive and successfully retry the preserved WAV!
    rec.send(Cmd::Retry {
        job: Job {
            id: 1,
            langs: vec!["en".into()],
            ..Job::default()
        },
        file: rec_dir.join(&failed_wav),
    })
    .expect("send retry");

    match rx
        .recv_timeout(Duration::from_secs(30))
        .expect("recv retry")
    {
        Out::RetryDone {
            id: 1,
            result: Ok((text, lang, _)),
        } => {
            assert_eq!(lang, "en");
            assert!(!text.is_empty());
        }
        other => panic!("expected RetryDone Ok, got {other:?}"),
    }

    rec.shutdown();
    let _ = fs::remove_dir_all(&rec_dir);
}

#[test]
fn abort_deletes_journal_and_fast_second_dictation_both_deliver() {
    let Some(models) = dev_models_dir() else {
        return;
    };
    let short_path = workspace_root().join(".dev/audio/short.wav");
    let pcm = if short_path.exists() {
        wav::read_wav(&short_path).expect("read short.wav")
    } else {
        wav::read_wav(&Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/data/jfk.wav"))
            .expect("read jfk.wav")
    };
    let expected = if short_path.exists() {
        SHORT_EXPECTED
    } else {
        JFK_EXPECTED
    };
    let rec_dir = temp_dir("abort-fast");

    let (tx, rx) = mpsc::channel();
    let rec = recognizer::spawn(models, rec_dir.clone(), move |o| {
        let _ = tx.send(o);
    });

    // 1. Start dictation 10, send some audio, then abort it.
    rec.send(Cmd::Begin(Job {
        id: 10,
        langs: vec!["en".into()],
        keep_audio: true,
        ..Job::default()
    }))
    .expect("begin 10");
    rec.send(Cmd::Audio {
        id: 10,
        pcm: pcm[..pcm.len() / 2].to_vec(),
    })
    .expect("audio 10");
    rec.abort(10);

    // 2. Immediately queue TWO back-to-back dictations (11 and 12) without waiting for 11 to finish!
    for id in [11u64, 12u64] {
        rec.send(Cmd::Begin(Job {
            id,
            langs: vec!["en".into()],
            keep_audio: false,
            ..Job::default()
        }))
        .expect("begin");
        feed_chunks(&rec, id, &pcm, 8000);
    }

    // Receive Finals: 10 must NEVER appear; 11 and 12 must both deliver in order.
    let mut got = Vec::new();
    let deadline = Instant::now() + Duration::from_secs(60);
    while got.len() < 2 {
        let rem = deadline.saturating_duration_since(Instant::now());
        match rx.recv_timeout(rem).expect("recv") {
            Out::Final { id, text, .. } => {
                assert_ne!(id, 10, "aborted dictation 10 must not emit Final");
                got.push((id, text));
            }
            Out::Failed { id, message, .. } => panic!("unexpected failure on {id}: {message}"),
            _ => {}
        }
    }
    assert_eq!(
        got,
        vec![(11, expected.to_string()), (12, expected.to_string())]
    );
    assert!(
        fs::read_dir(&rec_dir)
            .expect("read recordings")
            .flatten()
            .all(|f| f.path().extension().is_none_or(|e| e != "part")),
        "the aborted journal must be deleted"
    );

    rec.shutdown();
    let _ = fs::remove_dir_all(&rec_dir);
}

#[test]
fn leftover_part_recovers_and_retries_through_worker() {
    let Some(models) = dev_models_dir() else {
        return;
    };
    let short_path = workspace_root().join(".dev/audio/short.wav");
    let pcm = if short_path.exists() {
        wav::read_wav(&short_path).expect("read short.wav")
    } else {
        wav::read_wav(&Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/data/jfk.wav"))
            .expect("read jfk.wav")
    };
    let expected = if short_path.exists() {
        SHORT_EXPECTED
    } else {
        JFK_EXPECTED
    };

    let data_dir = temp_dir("orphan");
    let rec_dir = data_dir.join("recordings");
    fs::create_dir_all(&rec_dir).expect("mkdir rec");

    // Simulate a crash leaving behind an unfinalized raw PCM .part file.
    let mut raw = Vec::new();
    wav::samples_to_i16_le(&pcm, &mut raw);
    fs::write(rec_dir.join("77.part"), &raw).expect("write orphan part");

    let mut history = History::load(&data_dir);
    let recovered = history.recover_orphans().expect("recover orphans");
    assert_eq!(recovered.len(), 1);
    assert_eq!(recovered[0].state, EntryState::Recovered);
    let wav_path = history.audio_path(&recovered[0]).expect("audio path");
    assert!(wav_path.exists());

    // Retry the recovered WAV through the real worker.
    let (tx, rx) = mpsc::channel();
    let rec = recognizer::spawn(models, rec_dir.clone(), move |o| {
        let _ = tx.send(o);
    });
    rec.send(Cmd::Retry {
        job: Job {
            id: recovered[0].id,
            langs: vec!["en".into()],
            ..Job::default()
        },
        file: wav_path,
    })
    .expect("send retry");

    match rx
        .recv_timeout(Duration::from_secs(30))
        .expect("recv retry")
    {
        Out::RetryDone {
            id,
            result: Ok((text, lang, secs)),
        } => {
            assert_eq!(id, recovered[0].id);
            assert_eq!(lang, "en");
            assert_eq!(text, expected);
            history
                .mark_retried(id, text, lang, secs, 10)
                .expect("mark_retried");
            assert_eq!(history.get(id).map(|e| e.state), Some(EntryState::Ok));
        }
        other => panic!("expected RetryDone Ok, got {other:?}"),
    }

    rec.shutdown();
    let _ = fs::remove_dir_all(&data_dir);
}

#[test]
fn model_that_cannot_load_keeps_the_whole_recording() {
    let rec_dir = temp_dir("no-model");
    let (tx, rx) = mpsc::channel();
    let rec = recognizer::spawn(rec_dir.join("nothing"), rec_dir.clone(), move |o| {
        let _ = tx.send(o);
    });
    rec.send(Cmd::Begin(Job {
        id: 1,
        ..Job::default()
    }))
    .expect("begin");
    // The failure comes at once; the user is still speaking.
    std::thread::sleep(Duration::from_millis(100));
    feed_chunks(&rec, 1, &vec![0.1; 32_000], 3200);
    match rx.recv_timeout(Duration::from_secs(5)).expect("result") {
        Out::Failed {
            audio: Some(name),
            secs,
            ..
        } => {
            assert_eq!(secs, 2.0);
            assert_eq!(
                wav::read_wav(&rec_dir.join(name)).expect("wav").len(),
                32_000
            );
        }
        other => panic!("expected Failed with audio, got {other:?}"),
    }
    rec.shutdown();
    let _ = fs::remove_dir_all(&rec_dir);
}

#[test]
fn quitting_while_speaking_returns_and_leaves_the_recording() {
    let Some(models) = dev_models_dir() else {
        return;
    };
    let data = temp_dir("quit");
    let rec = recognizer::spawn(models, data.join("recordings"), |_| {});
    rec.send(Cmd::Begin(Job {
        id: 1,
        ..Job::default()
    }))
    .expect("begin");
    rec.send(Cmd::Audio {
        id: 1,
        pcm: vec![0.1; 32_000],
    })
    .expect("audio");
    let t = Instant::now();
    rec.shutdown();
    assert!(t.elapsed() < Duration::from_secs(5));
    let found = History::load(&data).recover_orphans().expect("recover");
    assert_eq!(found.len(), 1);
    assert_eq!(found[0].secs, 2.0);
    let _ = fs::remove_dir_all(&data);
}
