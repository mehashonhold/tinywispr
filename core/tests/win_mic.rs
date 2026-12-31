//! Integration tests for `tinywispr_core::win::mic` using `TINYWISPR_MIC_FILE`.
//!
//! Never opens a real microphone.

#![cfg(windows)]

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, mpsc};
use std::time::{Duration, Instant};

use tinywispr_core::recognizer::{self, Cmd, Job, Out};
use tinywispr_core::wav;
use tinywispr_core::win::mic::{self, MicEvent};

const JFK_EXPECTED: &str = "And so my fellow Americans. Ask not what your country can do for you. Ask what you can do for your country.";

static MIC_ENV_LOCK: Mutex<()> = Mutex::new(());

struct MicFileGuard {
    _lock: MutexGuard<'static, ()>,
    prev: Option<std::ffi::OsString>,
}

impl MicFileGuard {
    fn set(path: &Path) -> Self {
        let lock = MIC_ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let prev = std::env::var_os("TINYWISPR_MIC_FILE");
        unsafe {
            std::env::set_var("TINYWISPR_MIC_FILE", path);
        }
        Self { _lock: lock, prev }
    }
}

impl Drop for MicFileGuard {
    fn drop(&mut self) {
        unsafe {
            match &self.prev {
                Some(v) => std::env::set_var("TINYWISPR_MIC_FILE", v),
                None => std::env::remove_var("TINYWISPR_MIC_FILE"),
            }
        }
    }
}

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
        eprintln!("SKIPPED: .dev/models not found at {}", dir.display());
        None
    }
}

#[test]
fn failed_open_sends_end_on_end_and_nothing_on_abort() {
    let missing = std::env::temp_dir().join("tinywispr-definitely-missing-file.wav");
    let _ = fs::remove_file(&missing);
    let _env = MicFileGuard::set(&missing);

    // Path A: open fails -> MicFailed emitted -> end() still produces Cmd::End.
    let (cmd_tx, cmd_rx) = mpsc::channel();
    let (ev_tx, ev_rx) = mpsc::channel();
    let rec = mic::start(
        1,
        None,
        move |c| {
            let _ = cmd_tx.send(c);
        },
        move |e| {
            let _ = ev_tx.send(e);
        },
    );
    match ev_rx
        .recv_timeout(Duration::from_secs(2))
        .expect("MicFailed")
    {
        MicEvent::MicFailed { id: 1, .. } => {}
        other => panic!("expected MicFailed(1), got {other:?}"),
    }
    rec.end();
    match cmd_rx.recv_timeout(Duration::from_secs(2)).expect("End") {
        Cmd::End { id: 1 } => {}
        other => panic!("expected Cmd::End(1), got {other:?}"),
    }

    // Path B: open fails -> MicFailed emitted -> abort() sends NO Cmd::End.
    let (cmd_tx2, cmd_rx2) = mpsc::channel();
    let (ev_tx2, ev_rx2) = mpsc::channel();
    let rec2 = mic::start(
        2,
        None,
        move |c| {
            let _ = cmd_tx2.send(c);
        },
        move |e| {
            let _ = ev_tx2.send(e);
        },
    );
    match ev_rx2
        .recv_timeout(Duration::from_secs(2))
        .expect("MicFailed 2")
    {
        MicEvent::MicFailed { id: 2, .. } => {}
        other => panic!("expected MicFailed(2), got {other:?}"),
    }
    rec2.abort();
    assert!(
        cmd_rx2.recv_timeout(Duration::from_millis(150)).is_err(),
        "abort() must never emit Cmd::End"
    );
}

#[test]
fn mic_file_end_keeps_250ms_tail_and_abort_stops_without_end() {
    let jfk_path = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/data/jfk.wav");
    let _env = MicFileGuard::set(&jfk_path);

    // 1. end() waits ~250 ms tail then sends Cmd::End.
    let (cmd_tx, cmd_rx) = mpsc::channel();
    let (ev_tx, ev_rx) = mpsc::channel();
    let rec = mic::start(
        10,
        None,
        move |c| {
            let _ = cmd_tx.send(c);
        },
        move |e| {
            let _ = ev_tx.send(e);
        },
    );
    std::thread::sleep(Duration::from_millis(200));
    let t_end = Instant::now();
    rec.end();

    let mut audio_samples = 0usize;
    let mut got_end_after = None;
    let deadline = Instant::now() + Duration::from_secs(2);
    while Instant::now() < deadline {
        if let Ok(cmd) = cmd_rx.recv_timeout(Duration::from_millis(50)) {
            match cmd {
                Cmd::Audio { id: 10, pcm } => audio_samples += pcm.len(),
                Cmd::End { id: 10 } => {
                    got_end_after = Some(t_end.elapsed());
                    break;
                }
                other => panic!("unexpected cmd: {other:?}"),
            }
        }
    }
    let tail_dur = got_end_after.expect("Cmd::End must arrive after end()");
    assert!(
        tail_dur >= Duration::from_millis(200) && tail_dur <= Duration::from_millis(700),
        "expected ~250 ms tail, got {tail_dur:?}"
    );
    // ~450 ms of 16 kHz audio => at least 4800 samples.
    assert!(
        audio_samples >= 4800,
        "expected audio including tail, got {audio_samples} samples"
    );

    let mut levels = 0usize;
    while let Ok(ev) = ev_rx.try_recv() {
        if matches!(ev, MicEvent::Level(_)) {
            levels += 1;
        }
    }
    assert!(
        levels >= 8,
        "expected ~30/s Level events (~13 in 450 ms), got {levels}"
    );

    // 2. abort() stops promptly and never sends Cmd::End.
    let (cmd_tx2, cmd_rx2) = mpsc::channel();
    let rec2 = mic::start(
        11,
        None,
        move |c| {
            let _ = cmd_tx2.send(c);
        },
        |_| {},
    );
    std::thread::sleep(Duration::from_millis(120));
    rec2.abort();
    std::thread::sleep(Duration::from_millis(350));
    while let Ok(cmd) = cmd_rx2.try_recv() {
        assert!(
            !matches!(cmd, Cmd::End { .. }),
            "abort() must not emit Cmd::End"
        );
    }
}

#[test]
fn jfk_wav_through_mic_file_and_recognizer_gives_right_sentence() {
    let Some(models) = dev_models_dir() else {
        return;
    };
    let jfk_path = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/data/jfk.wav");
    let jfk_samples = wav::read_wav(&jfk_path).expect("read jfk.wav");
    let jfk_dur = Duration::from_secs_f64(jfk_samples.len() as f64 / wav::SAMPLE_RATE as f64);

    let rec_dir =
        std::env::temp_dir().join(format!("tinywispr-win-mic-jfk-{}", std::process::id()));
    let _ = fs::remove_dir_all(&rec_dir);
    fs::create_dir_all(&rec_dir).expect("mkdir");

    let (out_tx, out_rx) = mpsc::channel();
    let recognizer = Arc::new(Mutex::new(recognizer::spawn(
        models,
        rec_dir.clone(),
        move |o| {
            let _ = out_tx.send(o);
        },
    )));

    // Warm up the English model with a brief silence clip so the timed dictation reflects
    // steady-state ("model loaded") latency from section 3.
    {
        let r = recognizer.lock().expect("lock");
        r.send(Cmd::Begin(Job {
            id: 1,
            langs: vec!["en".into()],
            ..Job::default()
        }))
        .expect("warmup begin");
        r.send(Cmd::Audio {
            id: 1,
            pcm: vec![0.0; 1600],
        })
        .expect("warmup audio");
        r.send(Cmd::End { id: 1 }).expect("warmup end");
    }
    match out_rx
        .recv_timeout(Duration::from_secs(30))
        .expect("warmup out")
    {
        Out::Final { id: 1, .. } => {}
        other => panic!("unexpected warmup out: {other:?}"),
    }

    let _env = MicFileGuard::set(&jfk_path);

    let id = 2u64;
    {
        let r = recognizer.lock().expect("lock");
        r.send(Cmd::Begin(Job {
            id,
            langs: vec!["en".into()],
            preview: false,
            keep_audio: false,
            ..Job::default()
        }))
        .expect("begin 2");
    }

    let (ev_tx, ev_rx) = mpsc::channel();
    let rec_for_mic = recognizer.clone();
    let recording = mic::start(
        id,
        None,
        move |cmd| {
            if let Ok(r) = rec_for_mic.lock() {
                let _ = r.send(cmd);
            }
        },
        move |ev| {
            let _ = ev_tx.send(ev);
        },
    );

    // Let TINYWISPR_MIC_FILE stream the whole JFK clip in real time (~11 s), then release talk key.
    std::thread::sleep(jfk_dur);
    let key_up = Instant::now();
    recording.end();

    let (text, lang, secs) = loop {
        match out_rx
            .recv_timeout(Duration::from_secs(30))
            .expect("recv final")
        {
            Out::Final {
                id: 2,
                text,
                lang,
                secs,
                ..
            } => break (text, lang, secs),
            Out::Failed { id: 2, message, .. } => panic!("dictation failed: {message}"),
            _ => {}
        }
    };
    let end_to_final_ms = key_up.elapsed().as_millis();

    let mut level_count = 0usize;
    let mut sound_count = 0usize;
    while let Ok(ev) = ev_rx.try_recv() {
        match ev {
            MicEvent::Level(_) => level_count += 1,
            MicEvent::MicSound { id: 2 } => sound_count += 1,
            MicEvent::MicFailed { message, .. } => panic!("unexpected MicFailed: {message}"),
            _ => {}
        }
    }

    assert_eq!(lang, "en");
    assert_eq!(text, JFK_EXPECTED);
    assert!(secs >= 10.5, "expected ~11 s audio, got {secs}");
    assert!(
        sound_count >= 5,
        "expected repeated MicSound during 11 s speech, got {sound_count}"
    );
    assert!(
        level_count >= 200,
        "expected ~30/s Level events (~330 in 11 s), got {level_count}"
    );

    eprintln!(
        "TIMING win_mic jfk.wav: key_up(end)->Final = {end_to_final_ms} ms (includes 250 ms tail), levels={level_count}, sounds={sound_count}"
    );

    if let Ok(r) = Arc::try_unwrap(recognizer)
        && let Ok(r) = r.into_inner()
    {
        r.shutdown();
    }
    let _ = fs::remove_dir_all(&rec_dir);
}
