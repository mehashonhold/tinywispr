//! How far the live words fall behind speech, alone and with every CPU busy, without and with
//! [`PriorityBoost`]. Run with `--release`; it keeps the CPU fully loaded for about half a minute.
//!
//! `cargo run --release -p tinywispr-core --example priority_lag`

use std::path::Path;
use std::process::{Child, Command};
use std::time::{Duration, Instant};

use tinyasr::{Models, Options, Session};
use tinywispr_core::win::priority::PriorityBoost;

/// Burners stop by themselves, so that none outlives a run that was broken off.
const BURN_LIMIT: Duration = Duration::from_secs(60);

struct Burners(Vec<Child>);

impl Drop for Burners {
    fn drop(&mut self) {
        for child in &mut self.0 {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

fn main() -> Result<(), String> {
    if std::env::args().nth(1).as_deref() == Some("burn") {
        let start = Instant::now();
        let mut x = 1u64;
        while start.elapsed() < BURN_LIMIT {
            for _ in 0..1_000_000 {
                x = std::hint::black_box(x.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1));
            }
        }
        return Ok(());
    }

    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let models = root.join("../.dev/models");
    let mut models =
        Models::load_file(models.join("en-ru-uk.tzf"), models.join("silero_vad.onnx"))?;
    models.set_threads(2);
    let pcm = tinywispr_core::wav::read_wav(&root.join("tests/data/jfk.wav"))?;

    // Speech arrives in real time; the lag of a piece is how long after it arrived it has been handled.
    let run = |label: &str| -> Result<(), String> {
        let mut session = Session::new(&models, "en", Options::default())?;
        let start = Instant::now();
        let mut lag = Vec::new();
        for (i, chunk) in pcm.chunks(1600).enumerate() {
            let due = Duration::from_millis(100 * (i as u64 + 1));
            if let Some(wait) = due.checked_sub(start.elapsed()) {
                std::thread::sleep(wait);
            }
            session.push(chunk);
            lag.push((start.elapsed() - due).as_secs_f64() * 1e3);
        }
        lag.sort_by(f64::total_cmp);
        println!(
            "{label}: live lag median {:.0} ms, 9 in 10 under {:.0} ms, worst {:.0} ms",
            lag[lag.len() / 2],
            lag[lag.len() * 9 / 10],
            lag[lag.len() - 1]
        );
        Ok(())
    };

    run("idle machine")?;
    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    let cpus = std::thread::available_parallelism().map_or(2, |n| n.get());
    let _burners = Burners(
        (0..cpus * 2)
            .map(|_| Command::new(&exe).arg("burn").spawn())
            .collect::<Result<_, _>>()
            .map_err(|e| e.to_string())?,
    );
    std::thread::sleep(Duration::from_millis(500));
    for round in 1..=2 {
        run(&format!("CPU full, no guard   ({round})"))?;
        let _boost = PriorityBoost::new();
        run(&format!("CPU full, with guard ({round})"))?;
    }
    Ok(())
}
