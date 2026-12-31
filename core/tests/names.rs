//! 200 saved names reach the engine, leave unrelated speech alone, and cost little.

use std::path::Path;
use std::time::{Duration, Instant};

use tinyasr::{DEFAULT_CONTEXT_SCORE, Models, Transcription};
use tinywispr_core::text::join_words;
use tinywispr_core::wav;

const PLAIN: &str = "And so my fellow Americans. Ask not what your country can do for you. Ask what you can do for your country.";

fn unrelated() -> Vec<String> {
    let first = [
        "Zubin", "Marisol", "Keanu", "Priyanka", "Tobias", "Ngozi", "Evander", "Saoirse",
    ];
    let second = ["Qureshi", "Lindqvist", "Okonkwo", "Varga", "Takahashi"];
    let other = ["Kubernetes", "PostgreSQL", "Zapformer", "Gemini", "Tauri"];
    (0..200)
        .map(|i| {
            if i % 5 == 4 {
                format!("{} {i}x", other[i / 5 % 5])
            } else {
                format!("{} {}", first[i % 8], second[i / 8 % 5])
            }
        })
        .collect()
}

fn transcribe(models: &Models, pcm: &[f32], names: &[String]) -> (String, Duration) {
    biased(models, pcm, names, DEFAULT_CONTEXT_SCORE)
}

fn biased(models: &Models, pcm: &[f32], names: &[String], score: f32) -> (String, Duration) {
    let refs: Vec<&str> = names.iter().map(String::as_str).collect();
    let start = Instant::now();
    let mut t = Transcription::new(models, "en", 4).expect("transcription");
    if !refs.is_empty() {
        t.set_context_phrases(&refs, score);
    }
    t.push(pcm);
    t.push(&[0.0; 6400]);
    t.finish();
    let words: Vec<_> = (&mut t).flatten().collect();
    (join_words(&words).trim().to_string(), start.elapsed())
}

#[test]
fn two_hundred_names() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let models = root.join("../.dev/models");
    if !models.join("en-ru-uk.tzf").exists() {
        eprintln!("SKIPPED: .dev/models not found");
        return;
    }
    let models = Models::load_file(models.join("en-ru-uk.tzf"), models.join("silero_vad.onnx"))
        .expect("models");
    let pcm = wav::read_wav(&root.join("tests/data/jfk.wav")).expect("jfk");

    let mut names = unrelated();
    let (plain, _) = transcribe(&models, &pcm, &[]);
    assert_eq!(plain, PLAIN);
    assert_eq!(transcribe(&models, &pcm, &names).0, PLAIN);

    // Name number 150 of 200 is heard: the engine used to stop after 64 phrases. The audio is too clear
    // for the app's gentle bias to change a word, so this step alone pushes harder.
    names[149] = "Amerikans".into();
    let heard = biased(&models, &pcm, &names, 4.0).0;
    assert!(heard.contains("Amerikans"), "{heard}");
    names[149] = "Tobias Varga".into();

    // Added time: alternate, and compare the fastest run of each.
    let (mut without, mut with) = (Duration::MAX, Duration::MAX);
    for _ in 0..5 {
        without = without.min(transcribe(&models, &pcm, &[]).1);
        with = with.min(transcribe(&models, &pcm, &names).1);
    }
    let start = Instant::now();
    let refs: Vec<&str> = names.iter().map(String::as_str).collect();
    let mut t = Transcription::new(&models, "en", 4).expect("transcription");
    t.set_context_phrases(&refs, DEFAULT_CONTEXT_SCORE);
    eprintln!(
        "TIMING jfk.wav (11 s): no names {without:?}, 200 names {with:?}; building the graph {:?}",
        start.elapsed()
    );
}
