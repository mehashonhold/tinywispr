//! `tinywispr-cli`: read the history and edit the words, through the running app or else its files.

mod time;

use std::fs::{self, File, OpenOptions};
use std::io::Write;
use std::os::windows::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::thread;
use std::time::{Duration, Instant};

use serde::Serialize;
use tinywispr_core::control::{HistoryItem, Reply, Request, answer};
use tinywispr_core::history::{EntryState, History, now_ms};
use tinywispr_core::settings::Settings;
use tinywispr_core::text::Fix;
use tinywispr_core::win::pipe::{self, CallError};

const USAGE: &str = "\
Usage:
  tinywispr-cli history [--since 7d|24h|2026-12-31] [--limit N] [--json]
  tinywispr-cli words list [--json]
  tinywispr-cli words add \"Gemini\" [--heard \"Jemini\" --heard \"Jamini\"]
  tinywispr-cli words remove \"Gemini\"";

#[derive(Debug, PartialEq)]
enum Command {
    Help,
    History {
        since_ms: Option<u64>,
        limit: Option<usize>,
        json: bool,
    },
    List {
        json: bool,
    },
    Add {
        name: String,
        heard: Vec<String>,
    },
    Remove {
        name: String,
    },
}

fn parse(args: &[String], now: u64) -> Result<Command, String> {
    let mut args = args.iter().map(String::as_str);
    let group = args.next().ok_or("No command given. Try --help.")?;
    let action = match group {
        "--help" | "-h" | "help" => return Ok(Command::Help),
        "history" => "history",
        "words" => args.next().ok_or("Say words list, add or remove.")?,
        _ => return Err(format!("Unknown command \"{group}\". Try --help.")),
    };
    let mut command = match (group, action) {
        ("history", _) => Command::History {
            since_ms: None,
            limit: None,
            json: false,
        },
        (_, "list") => Command::List { json: false },
        (_, "add") => Command::Add {
            name: String::new(),
            heard: Vec::new(),
        },
        (_, "remove") => Command::Remove {
            name: String::new(),
        },
        _ => return Err("Say words list, add or remove.".into()),
    };
    while let Some(arg) = args.next() {
        let mut value = || {
            args.next()
                .ok_or_else(|| format!("{arg} needs a value after it."))
        };
        match (&mut command, arg) {
            (Command::History { json, .. } | Command::List { json }, "--json") => *json = true,
            (Command::History { since_ms, .. }, "--since") => {
                *since_ms = Some(time::since(value()?, now)?);
            }
            (Command::History { limit, .. }, "--limit") => {
                *limit = Some(
                    value()?
                        .parse()
                        .ok()
                        .filter(|&n| n > 0)
                        .ok_or("--limit needs a number above 0.")?,
                );
            }
            (Command::Add { heard, .. }, "--heard") => heard.push(value()?.to_string()),
            (Command::Add { name, .. } | Command::Remove { name }, word)
                if name.is_empty() && !word.starts_with("--") && !word.trim().is_empty() =>
            {
                *name = word.to_string();
            }
            _ => return Err(format!("Unexpected \"{arg}\". Try --help.")),
        }
    }
    if let Command::Add { name, .. } | Command::Remove { name } = &command
        && name.is_empty()
    {
        return Err("Say which name, in quotes.".into());
    }
    Ok(command)
}

/// Where requests go: chosen once, so a command is answered by one side from start to end.
enum Target {
    App(PathBuf),
    Files(PathBuf),
}

impl Target {
    fn find(data: PathBuf) -> Result<Self, String> {
        match pipe::call(&data, &Request::Ping) {
            Ok(_) => Ok(Self::App(data)),
            Err(CallError::NotRunning) => Ok(Self::Files(data)),
            Err(CallError::Failed(message)) => Err(message),
        }
    }

    fn ask(&self, request: &Request) -> Result<Reply, String> {
        let reply = match self {
            Self::App(data) => pipe::call(data, request).map_err(|e| match e {
                CallError::NotRunning => "TinyWispr closed while answering. Try again.".into(),
                CallError::Failed(message) => message,
            })?,
            Self::Files(data) => from_files(data, request)?,
        };
        match reply {
            Reply::Error { message } => Err(message),
            reply => Ok(reply),
        }
    }
}

fn from_files(data: &Path, request: &Request) -> Result<Reply, String> {
    let writes = matches!(
        request,
        Request::WordsAdd { .. } | Request::WordsRemove { .. }
    );
    let _lock = writes.then(|| lock(data)).transpose()?;
    let mut settings = Settings::try_load(data)?;
    let history = History::try_load(data)?;
    let reply = answer(request, &mut settings, &history, now_ms());
    if writes && reply == (Reply::Done { changed: true }) {
        settings
            .save(data)
            .map_err(|_| "Could not save settings.")?;
    }
    Ok(reply)
}

/// Keeps two commands from writing the settings at once. Gone when closed.
fn lock(data: &Path) -> Result<File, String> {
    const DELETE_ON_CLOSE: u32 = 0x0400_0000;
    fs::create_dir_all(data).map_err(|_| "Could not create the data folder.")?;
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let file = OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .share_mode(0)
            .custom_flags(DELETE_ON_CLOSE)
            .open(data.join("words.lock"));
        match file {
            Ok(file) => return Ok(file),
            Err(_) if Instant::now() < deadline => thread::sleep(Duration::from_millis(20)),
            Err(_) => return Err("Another command is still changing the words.".into()),
        }
    }
}

#[derive(Serialize)]
struct HistoryLine<'a> {
    id: u64,
    time: String,
    text: &'a str,
    language: &'a str,
    seconds: f32,
    state: EntryState,
}

#[derive(Serialize)]
struct Words<'a> {
    names: &'a [String],
    fixes: &'a [Fix],
}

fn history(
    target: &Target,
    since_ms: Option<u64>,
    limit: Option<usize>,
) -> Result<Vec<HistoryItem>, String> {
    let mut all: Vec<HistoryItem> = Vec::new();
    loop {
        let request = Request::History {
            since_ms,
            limit: limit.map(|n| n - all.len()),
            offset: all.len(),
        };
        let Reply::History { entries, more } = target.ask(&request)? else {
            return Err("TinyWispr gave an unexpected answer.".into());
        };
        let done = !more || entries.is_empty();
        all.extend(entries);
        if done {
            return Ok(all);
        }
    }
}

fn words(target: &Target) -> Result<(Vec<String>, Vec<Fix>), String> {
    let (mut names, mut fixes) = (Vec::new(), Vec::new());
    loop {
        let request = Request::WordsList {
            offset: fixes.len(),
        };
        let Reply::Words {
            names: n,
            fixes: f,
            more,
        } = target.ask(&request)?
        else {
            return Err("TinyWispr gave an unexpected answer.".into());
        };
        let done = !more || f.is_empty();
        names.extend(n);
        fixes.extend(f);
        if done {
            return Ok((names, fixes));
        }
    }
}

fn json<T: Serialize>(value: &T) -> Result<String, String> {
    serde_json::to_string_pretty(value).map_err(|_| "Could not write the JSON.".into())
}

fn run(command: Command) -> Result<String, String> {
    if command == Command::Help {
        return Ok(USAGE.to_string());
    }
    let target = Target::find(tinywispr_core::data_dir())?;
    let changed = |request: Request| match target.ask(&request)? {
        Reply::Done { changed } => Ok(changed),
        _ => Err("TinyWispr gave an unexpected answer.".to_string()),
    };
    Ok(match command {
        Command::Help => USAGE.to_string(),
        Command::History {
            since_ms,
            limit,
            json: as_json,
        } => {
            let items = history(&target, since_ms, limit)?;
            if as_json {
                let lines: Vec<HistoryLine<'_>> = items
                    .iter()
                    .map(|e| HistoryLine {
                        id: e.id,
                        time: time::iso(e.at_ms),
                        text: &e.text,
                        language: &e.language,
                        seconds: e.seconds,
                        state: e.state,
                    })
                    .collect();
                json(&lines)?
            } else {
                items.iter().map(line).collect::<Vec<_>>().join("\n")
            }
        }
        Command::List { json: as_json } => {
            let (names, fixes) = words(&target)?;
            if as_json {
                json(&Words {
                    names: &names,
                    fixes: &fixes,
                })?
            } else {
                let mut out = vec!["Names:".to_string()];
                out.extend(names.iter().map(|n| format!("  {n}")));
                out.push("Fixes:".to_string());
                out.extend(
                    fixes
                        .iter()
                        .map(|f| format!("  {} -> {}", f.heard, f.written)),
                );
                out.join("\n")
            }
        }
        Command::Add { name, heard } => if changed(Request::WordsAdd { name, heard })? {
            "Added."
        } else {
            "Already there, nothing changed."
        }
        .to_string(),
        Command::Remove { name } => if changed(Request::WordsRemove { name })? {
            "Removed."
        } else {
            "There was nothing to remove."
        }
        .to_string(),
    })
}

/// One entry for a person to read: local time, language, text.
fn line(e: &HistoryItem) -> String {
    let time = time::iso(e.at_ms);
    let time = format!("{} {}", &time[..10], &time[11..16]);
    let text = match e.state {
        EntryState::Ok => e.text.replace('\n', "\n    "),
        EntryState::Failed => "(could not be written out)".into(),
        EntryState::Recovered => "(recovered recording, not written out yet)".into(),
    };
    format!("{time}  {:<3} {text}", e.language)
}

fn main() -> ExitCode {
    let args: Option<Vec<String>> = std::env::args_os()
        .skip(1)
        .map(|a| a.into_string().ok())
        .collect();
    let command = args
        .ok_or_else(|| "The arguments are not valid text.".to_string())
        .and_then(|args| parse(&args, now_ms()));
    let (result, code) = match command {
        Ok(command) => (run(command), 1),
        Err(usage) => (Err(usage), 2),
    };
    match result {
        Ok(out) => {
            // Not `println!`, which panics when the reader has gone away (`| head`).
            if !out.is_empty() {
                let _ = writeln!(std::io::stdout(), "{out}");
            }
            ExitCode::SUCCESS
        }
        Err(message) => {
            let _ = writeln!(std::io::stderr(), "{message}");
            ExitCode::from(code)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn p(args: &[&str]) -> Result<Command, String> {
        let args: Vec<String> = args.iter().map(|s| s.to_string()).collect();
        parse(&args, 1_000_000_000_000)
    }

    #[test]
    fn arguments() {
        assert_eq!(
            p(&["history", "--since", "24h", "--limit", "3", "--json"]),
            Ok(Command::History {
                since_ms: Some(1_000_000_000_000 - 86_400_000),
                limit: Some(3),
                json: true
            })
        );
        assert_eq!(
            p(&[
                "words", "add", "Gemini", "--heard", "Jemini", "--heard", "-x"
            ]),
            Ok(Command::Add {
                name: "Gemini".into(),
                heard: vec!["Jemini".into(), "-x".into()]
            })
        );
        assert_eq!(p(&["words", "list"]), Ok(Command::List { json: false }));
        assert_eq!(p(&["-h"]), Ok(Command::Help));
        for bad in [
            &[][..],
            &["nothing"],
            &["words"],
            &["words", "clear"],
            &["words", "add"],
            &["words", "add", "a", "b"],
            &["words", "add", "  "],
            &["words", "remove", "a", "--heard", "b"],
            &["history", "--since"],
            &["history", "--since", "soon"],
            &["history", "--limit", "0"],
            &["history", "extra"],
        ] {
            assert!(p(bad).is_err(), "{bad:?}");
        }
    }
}
