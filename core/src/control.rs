//! What another program may ask of TinyWispr, and the one implementation of the answers.
//!
//! The running app answers these over the control pipe ([`crate::win::pipe`]); the command line calls
//! [`answer`] itself when the app is not running, so both give the same result.

use serde::{Deserialize, Serialize};

use crate::flow::Id;
use crate::history::{EntryState, History};
use crate::settings::Settings;
use crate::text::Fix;

pub const MAX_NAMES: usize = 200;
pub const MAX_FIXES: usize = 2000;
pub const MAX_WORD_CHARS: usize = 120;

/// Largest message on the control pipe, request or reply.
pub const MAX_MESSAGE: usize = 1024 * 1024;
/// Entries or fixes are cut into pages of about this size, leaving room for the rest of the reply.
const PAGE_BYTES: usize = MAX_MESSAGE - 64 * 1024;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "cmd", rename_all = "camelCase", rename_all_fields = "camelCase")]
pub enum Request {
    Ping,
    /// Open the panel.
    Show,
    /// Newest first. `offset` continues a reply that said `more`.
    History {
        #[serde(default)]
        since_ms: Option<u64>,
        #[serde(default)]
        limit: Option<usize>,
        #[serde(default)]
        offset: usize,
    },
    WordsList {
        /// Fixes to pass over, to continue a reply that said `more`.
        #[serde(default)]
        offset: usize,
    },
    WordsAdd {
        name: String,
        #[serde(default)]
        heard: Vec<String>,
    },
    WordsRemove {
        name: String,
    },
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "camelCase")]
pub enum Reply {
    Done {
        changed: bool,
    },
    History {
        entries: Vec<HistoryItem>,
        more: bool,
    },
    Words {
        names: Vec<String>,
        fixes: Vec<Fix>,
        more: bool,
    },
    Error {
        message: String,
    },
}

impl Reply {
    pub fn error(message: impl Into<String>) -> Self {
        Self::Error {
            message: message.into(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HistoryItem {
    pub id: Id,
    pub at_ms: u64,
    pub text: String,
    pub language: String,
    pub seconds: f32,
    pub state: EntryState,
}

/// Carry out one request. Only `settings` can change (`Done { changed: true }`), and the caller saves it.
pub fn answer(request: &Request, settings: &mut Settings, history: &History, now_ms: u64) -> Reply {
    let changed = |result: Result<bool, String>| match result {
        Ok(changed) => Reply::Done { changed },
        Err(message) => Reply::Error { message },
    };
    match request {
        Request::Ping | Request::Show => Reply::Done { changed: false },
        Request::History {
            since_ms,
            limit,
            offset,
        } => {
            // What is due for deletion is already gone as far as anyone outside can tell.
            let expired = history.expired(now_ms, settings.keep_history_days);
            let mut matching = history
                .entries()
                .iter()
                .filter(|e| since_ms.is_none_or(|since| e.at_ms >= since))
                .filter(|e| !expired.contains(&e.id))
                .skip(*offset)
                .take(limit.unwrap_or(usize::MAX))
                .map(|e| HistoryItem {
                    id: e.id,
                    at_ms: e.at_ms,
                    text: e.text.clone(),
                    language: e.lang.clone(),
                    seconds: e.secs,
                    state: e.state,
                });
            let (entries, more) = page(&mut matching);
            Reply::History { entries, more }
        }
        Request::WordsList { offset } => {
            let (fixes, more) = page(&mut settings.fixes.iter().skip(*offset).cloned());
            Reply::Words {
                names: if *offset == 0 {
                    settings.names.clone()
                } else {
                    Vec::new()
                },
                fixes,
                more,
            }
        }
        Request::WordsAdd { name, heard } => changed(words_add(settings, name, heard)),
        Request::WordsRemove { name } => changed(Ok(words_remove(settings, name))),
    }
}

/// As many items as fit in one reply, and whether some are left. Always at least one.
fn page<T: Serialize>(items: &mut dyn Iterator<Item = T>) -> (Vec<T>, bool) {
    let mut out = Vec::new();
    let mut bytes = 0;
    for item in items {
        bytes += serde_json::to_vec(&item).map_or(0, |v| v.len() + 1);
        if bytes > PAGE_BYTES && !out.is_empty() {
            return (out, true);
        }
        out.push(item);
    }
    (out, false)
}

/// Trim names and fixes, drop empty ones and repeated names, and enforce the limits.
pub fn clean_words(names: &[String], fixes: &[Fix]) -> Result<(Vec<String>, Vec<Fix>), String> {
    let mut out_names: Vec<String> = Vec::new();
    for raw in names {
        let name = raw.trim();
        if name.is_empty() {
            continue;
        }
        if name.chars().count() > MAX_WORD_CHARS {
            return Err(format!(
                "Each name must be at most {MAX_WORD_CHARS} characters."
            ));
        }
        if !out_names.iter().any(|existing| existing == name) {
            out_names.push(name.to_string());
        }
        if out_names.len() > MAX_NAMES {
            return Err(format!("You can save at most {MAX_NAMES} names."));
        }
    }

    let mut out_fixes: Vec<Fix> = Vec::new();
    for fix in fixes {
        let heard = fix.heard.trim();
        let written = fix.written.trim();
        if heard.is_empty() {
            continue;
        }
        if heard.chars().count() > MAX_WORD_CHARS || written.chars().count() > MAX_WORD_CHARS {
            return Err(format!(
                "Each word fix must be at most {MAX_WORD_CHARS} characters."
            ));
        }
        out_fixes.push(Fix {
            heard: heard.to_string(),
            written: written.to_string(),
        });
        if out_fixes.len() > MAX_FIXES {
            return Err(format!("You can save at most {MAX_FIXES} word fixes."));
        }
    }
    Ok((out_names, out_fixes))
}

/// The form in which two "heard" spellings are the same to [`crate::text::apply_fixes`].
fn heard_key(s: &str) -> String {
    s.split_whitespace()
        .map(str::to_lowercase)
        .collect::<Vec<_>>()
        .join(" ")
}

/// Add a name and one fix per misheard spelling. All or nothing; what is there already stays as it is.
fn words_add(settings: &mut Settings, name: &str, heard: &[String]) -> Result<bool, String> {
    let name = name.trim();
    if name.is_empty() {
        return Err("Type a name to add.".into());
    }
    if std::iter::once(name)
        .chain(heard.iter().map(String::as_str))
        .any(|s| s.chars().any(char::is_control))
    {
        return Err("Names cannot contain line breaks or control characters.".into());
    }
    let mut names = settings.names.clone();
    let mut fixes = settings.fixes.clone();
    if !names.iter().any(|n| n.trim() == name) {
        names.push(name.to_string());
    }
    for h in heard.iter().map(|h| h.trim()) {
        if h.is_empty() || h == name {
            continue;
        }
        let key = heard_key(h);
        match fixes.iter().find(|f| heard_key(&f.heard) == key) {
            Some(f) if f.written.trim() == name => {}
            Some(f) => {
                return Err(format!(
                    "\"{h}\" is already changed to \"{}\". Remove that first.",
                    f.written
                ));
            }
            None => fixes.push(Fix {
                heard: h.to_string(),
                written: name.to_string(),
            }),
        }
    }
    if names == settings.names && fixes == settings.fixes {
        return Ok(false);
    }
    (settings.names, settings.fixes) = clean_words(&names, &fixes)?;
    Ok(true)
}

/// Remove a name and every fix that writes it: the exact spelling, or failing that any capitalization.
fn words_remove(settings: &mut Settings, name: &str) -> bool {
    let name = name.trim();
    let exact = settings.names.iter().any(|n| n.trim() == name)
        || settings.fixes.iter().any(|f| f.written.trim() == name);
    let lower = name.to_lowercase();
    let same = |s: &str| {
        if exact {
            s.trim() == name
        } else {
            s.trim().to_lowercase() == lower
        }
    };
    let before = settings.names.len() + settings.fixes.len();
    if !name.is_empty() {
        settings.names.retain(|n| !same(n));
        settings.fixes.retain(|f| !same(&f.written));
    }
    before != settings.names.len() + settings.fixes.len()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::history::Entry;

    fn add(s: &mut Settings, name: &str, heard: &[&str]) -> Reply {
        let request = Request::WordsAdd {
            name: name.into(),
            heard: heard.iter().map(|h| h.to_string()).collect(),
        };
        let history = History::load(&std::env::temp_dir().join("tw-no-such-folder"));
        answer(&request, s, &history, 0)
    }

    #[test]
    fn words_are_added_once_and_removed_with_their_fixes() {
        let mut s = Settings::default();
        let done = |changed| Reply::Done { changed };
        assert_eq!(add(&mut s, " Gemini ", &["Jemini", "Jamini"]), done(true));
        assert_eq!(s.names, ["Gemini"]);
        assert_eq!(s.fixes.len(), 2);
        assert_eq!(add(&mut s, "Gemini", &["jemini", " Jamini "]), done(false));
        assert_eq!(add(&mut s, "Cole", &[]), done(true));
        // A spelling that already writes another name is refused, and nothing else is added with it.
        let before = s.clone();
        assert!(matches!(
            add(&mut s, "Jimmy", &["Jimi", "JEMINI"]),
            Reply::Error { .. }
        ));
        assert_eq!(s, before);
        assert!(matches!(add(&mut s, "  ", &[]), Reply::Error { .. }));
        assert!(matches!(add(&mut s, "a\nb", &[]), Reply::Error { .. }));

        assert!(words_remove(&mut s, "gemini"));
        assert_eq!(s.names, ["Cole"]);
        assert!(s.fixes.is_empty());
        assert!(!words_remove(&mut s, "Gemini"));
    }

    #[test]
    fn limits_hold() {
        let names: Vec<String> = (0..MAX_NAMES).map(|i| format!("n{i}")).collect();
        let mut s = Settings {
            names,
            ..Settings::default()
        };
        assert!(matches!(add(&mut s, "one more", &[]), Reply::Error { .. }));
        let heard: Vec<String> = (0..=MAX_FIXES).map(|i| format!("h{i}")).collect();
        let heard: Vec<&str> = heard.iter().map(String::as_str).collect();
        assert!(matches!(add(&mut s, "n1", &heard), Reply::Error { .. }));
        assert!(s.fixes.is_empty());
        assert_eq!(
            add(&mut s, "n1", &heard[..MAX_FIXES]),
            Reply::Done { changed: true }
        );
    }

    #[test]
    fn requests_have_the_documented_shape() {
        let parse = |s: &str| serde_json::from_str::<Request>(s).expect(s);
        assert_eq!(parse(r#"{"cmd":"show"}"#), Request::Show);
        assert_eq!(
            parse(r#"{"cmd":"history","sinceMs":5,"limit":2}"#),
            Request::History {
                since_ms: Some(5),
                limit: Some(2),
                offset: 0
            }
        );
        assert_eq!(
            parse(r#"{"cmd":"wordsAdd","name":"A","heard":["b"]}"#),
            Request::WordsAdd {
                name: "A".into(),
                heard: vec!["b".into()]
            }
        );
    }

    #[test]
    fn history_is_filtered_and_paged_under_the_message_limit() {
        let dir = std::env::temp_dir().join(format!("tw-control-page-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let mut history = History::load(&dir);
        for id in 1..=40 {
            let entry = Entry {
                id,
                at_ms: id * 1000,
                text: "\"long\" ".repeat(10_000),
                lang: "en".into(),
                secs: 1.0,
                audio: None,
                state: EntryState::Ok,
            };
            history.add(entry, 0).expect("add");
        }
        let mut s = Settings::default();
        let mut got = Vec::new();
        let mut pages = 0;
        loop {
            let request = Request::History {
                since_ms: Some(11_000),
                limit: Some(25 - got.len()),
                offset: got.len(),
            };
            let reply = answer(&request, &mut s, &history, 50_000);
            assert!(serde_json::to_vec(&reply).expect("json").len() < MAX_MESSAGE);
            let Reply::History { entries, more } = reply else {
                panic!("not history");
            };
            got.extend(entries.iter().map(|e| e.id));
            pages += 1;
            if !more {
                break;
            }
        }
        assert!(pages > 1);
        assert_eq!(got, (16..=40).rev().collect::<Vec<_>>());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
