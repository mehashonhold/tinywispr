//! Memory before, during and after dictations, and what loading the model again costs.
//!
//! `cargo run --release -p tinywispr-core --example memory -- <models folder>`
//! Speaks `tests/data/jfk.wav` in real time. Uses no microphone.

#[cfg(not(windows))]
fn main() {}

#[cfg(windows)]
fn main() {
    use std::path::Path;
    use std::sync::mpsc;
    use std::time::{Duration, Instant};
    use tinywispr_core::recognizer::{self, Cmd, Job, Out};
    use windows_sys::Win32::System::ProcessStatus::*;
    use windows_sys::Win32::System::Threading::GetCurrentProcess;

    let private = || unsafe {
        let mut m: PROCESS_MEMORY_COUNTERS_EX = std::mem::zeroed();
        let size = size_of::<PROCESS_MEMORY_COUNTERS_EX>() as u32;
        GetProcessMemoryInfo(GetCurrentProcess(), (&raw mut m).cast(), size);
        format!(
            "{:6.1} MB private, {:6.1} MB in RAM",
            m.PrivateUsage as f64 / 1048576.,
            m.WorkingSetSize as f64 / 1048576.
        )
    };
    // SAFETY: nothing else runs yet.
    unsafe { std::env::set_var("TINYWISPR_IDLE_UNLOAD_SECS", "2") };
    let models = std::env::args().nth(1).unwrap_or(".dev/models".into());
    let wav = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/data/jfk.wav");
    let pcm = tinywispr_core::wav::read_wav(&wav).expect("jfk.wav");
    let short = pcm[..16000 * 4].to_vec();
    let long = pcm.repeat(4);
    let names: Vec<String> = (0..84).map(|i| format!("Name{i} Copperfield")).collect();
    let dir = std::env::temp_dir().join(format!("tinywispr-memory-{}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("folder");
    let (tx, rx) = mpsc::channel();
    println!("start            {}", private());
    let rec = recognizer::spawn(models.into(), dir.clone(), move |o| {
        let _ = tx.send(o);
    });
    println!("worker           {}", private());
    let speak = |id: u64, speech: &[f32], pause: u64| {
        rec.send(Cmd::Begin(Job {
            id,
            langs: vec!["en".into()],
            preview: true,
            names: names.clone(),
            ..Job::default()
        }))
        .expect("begin");
        for chunk in speech.chunks(3200) {
            std::thread::sleep(Duration::from_millis(pause));
            rec.send(Cmd::Audio {
                id,
                pcm: chunk.to_vec(),
            })
            .expect("audio");
        }
        rec.send(Cmd::End { id }).expect("end");
        let end = Instant::now();
        while !matches!(
            rx.recv().expect("answer"),
            Out::Final { .. } | Out::Failed { .. }
        ) {}
        end.elapsed().as_millis()
    };
    for round in 0..2 {
        let cold = speak(round * 3 + 1, &short, 200);
        println!("after loading    {}, text after {cold} ms", private());
        let warm = speak(round * 3 + 2, &short, 200);
        println!("model kept       {}, text after {warm} ms", private());
        let late = speak(round * 3 + 3, &long, 60);
        println!("after 44 s talk  {}, text after {late} ms", private());
        std::thread::sleep(Duration::from_millis(3000));
        println!("unloaded         {}", private());
    }
    drop(rec);
    let _ = std::fs::remove_dir_all(dir);
}
