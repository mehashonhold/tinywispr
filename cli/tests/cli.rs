//! The built program against a data folder of its own: once with no app, once with a pipe server that
//! answers as the app does. Both must print the same.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use tinywispr_core::control::{Reply, answer};
use tinywispr_core::history::{Entry, EntryState, History, now_ms};
use tinywispr_core::settings::Settings;
use tinywispr_core::win::pipe;

fn data_dir(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("tw-cli-{tag}-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).expect("mkdir");
    dir
}

/// (exit code, stdout, stderr)
fn cli(data: &Path, args: &[&str]) -> (i32, String, String) {
    let out = Command::new(env!("CARGO_BIN_EXE_tinywispr-cli"))
        .env("TINYWISPR_DATA", data)
        .args(args)
        .output()
        .expect("run");
    (
        out.status.code().unwrap_or(-1),
        String::from_utf8(out.stdout).expect("utf-8"),
        String::from_utf8(out.stderr).expect("utf-8"),
    )
}

/// Long enough that the history takes several messages.
fn fill_history(data: &Path) {
    let mut history = History::load(data);
    let now = now_ms();
    for id in 1..=60u64 {
        let entry = Entry {
            id,
            at_ms: now - (61 - id) * 3_600_000,
            text: format!("entry {id} é বাংলা\n{}", "word ".repeat(5_000)),
            lang: "en".into(),
            secs: 1.5,
            audio: None,
            state: EntryState::Ok,
        };
        history.add(entry, 0).expect("add");
    }
}

/// Serve `data` as the app does: the same `answer`, saving what changed.
fn fake_app(data: &Path) -> pipe::Server {
    let dir = data.to_path_buf();
    let lock = std::sync::Mutex::new(());
    pipe::serve(data, move |request| {
        let _one = lock.lock().expect("lock");
        let mut settings = Settings::load(&dir);
        let reply = answer(&request, &mut settings, &History::load(&dir), now_ms());
        if reply == (Reply::Done { changed: true }) {
            settings.save(&dir).expect("save");
        }
        reply
    })
    .expect("serve")
}

fn script(data: &Path) -> Vec<(i32, String, String)> {
    [
        &["words", "list", "--json"][..],
        &[
            "words", "add", "Gemini", "--heard", "Jemini", "--heard", "Jamini",
        ],
        &["words", "add", "Gemini", "--heard", "jemini"],
        &["words", "add", "Jimmy", "--heard", "Jemini"],
        &["words", "add", "বাংলা"],
        &["words", "list"],
        &["words", "remove", "Gemini"],
        &["words", "remove", "Gemini"],
        &["words", "list", "--json"],
        &["history", "--json"],
        &["history", "--since", "5h", "--limit", "3"],
        &[
            "history",
            "--since",
            "2000-01-01",
            "--limit",
            "50",
            "--json",
        ],
        &["history", "--since", "tomorrow"],
        &["words", "add"],
        &["--help"],
    ]
    .iter()
    .map(|args| cli(data, args))
    .collect()
}

#[test]
fn the_same_with_and_without_the_app() {
    let (alone, served) = (data_dir("alone"), data_dir("served"));
    fill_history(&alone);
    // Byte for byte the same files, so that times agree.
    fs::copy(alone.join("history.json"), served.join("history.json")).expect("copy");

    let without = script(&alone);
    let server = fake_app(&served);
    let with = script(&served);
    for (i, (a, b)) in without.iter().zip(&with).enumerate() {
        assert!(
            a == b,
            "command {i} differs: {:?} / {:?}",
            (a.0, &a.2),
            (b.0, &b.2)
        );
    }
    drop(server);

    let codes: Vec<i32> = without.iter().map(|r| r.0).collect();
    assert_eq!(codes, [0, 0, 0, 1, 0, 0, 0, 0, 0, 0, 0, 0, 2, 2, 0]);
    assert_eq!(without[1].1.trim(), "Added.");
    assert_eq!(without[2].1.trim(), "Already there, nothing changed.");
    assert!(without[3].2.contains("already changed to \"Gemini\""));
    assert_eq!(without[3].2.trim_end().lines().count(), 1);
    assert!(without[5].1.contains("Jemini -> Gemini"));
    let left: serde_json::Value = serde_json::from_str(&without[8].1).expect("json");
    assert_eq!(left, serde_json::json!({ "names": ["বাংলা"], "fixes": [] }));
    let history: serde_json::Value = serde_json::from_str(&without[9].1).expect("json");
    let first = &history[0];
    assert_eq!(history.as_array().map(Vec::len), Some(60));
    assert_eq!(first["id"], 60);
    assert_eq!(first["language"], "en");
    assert_eq!(first["seconds"], 1.5);
    assert_eq!(first["state"], "ok");
    assert!(
        first["time"]
            .as_str()
            .is_some_and(|t| t.len() == 25 && &t[10..11] == "T")
    );
    assert!(
        first["text"]
            .as_str()
            .is_some_and(|t| t.starts_with("entry 60 é বাংলা\n"))
    );
    let some: serde_json::Value = serde_json::from_str(&without[11].1).expect("json");
    assert_eq!(some.as_array().map(Vec::len), Some(50));
    assert!(!alone.join("words.lock").exists());
    let _ = fs::remove_dir_all(&alone);
    let _ = fs::remove_dir_all(&served);
}

#[test]
fn damaged_files_are_reported_and_left_alone() {
    let data = data_dir("damaged");
    fs::write(data.join("settings.json"), "{ not json").expect("write");
    let (code, out, err) = cli(&data, &["words", "add", "Gemini"]);
    assert_eq!((code, out.as_str()), (1, ""));
    assert_eq!(err.trim(), "settings.json is damaged.");
    assert_eq!(
        fs::read_to_string(data.join("settings.json")).expect("read"),
        "{ not json"
    );
    let _ = fs::remove_dir_all(&data);
}

#[test]
fn commands_at_the_same_time_lose_nothing() {
    let data = data_dir("parallel");
    let children: Vec<_> = (0..8)
        .map(|i| {
            Command::new(env!("CARGO_BIN_EXE_tinywispr-cli"))
                .env("TINYWISPR_DATA", &data)
                .args(["words", "add", &format!("name{i}")])
                .stdout(std::process::Stdio::null())
                .spawn()
                .expect("spawn")
        })
        .collect();
    for mut child in children {
        assert!(child.wait().expect("wait").success());
    }
    assert_eq!(Settings::load(&data).names.len(), 8);
    let _ = fs::remove_dir_all(&data);
}
