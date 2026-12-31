//! Dictation history, recording retention, and orphan `.part` recovery (sections 6.5 and 6.8).

use std::collections::HashSet;
use std::ffi::OsStr;
use std::fs;
use std::path::{Component, Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

use crate::flow::Id;
use crate::wav::{self, BYTES_PER_SEC};
use crate::{read_json_or_recover, write_json_atomic};

/// Maximum number of history entries kept.
pub const MAX_ENTRIES: usize = 1000;

const DAY_MS: u64 = 86_400_000;

/// Status of a history entry.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum EntryState {
    #[default]
    Ok,
    Failed,
    Recovered,
}

/// One dictation entry stored in `history.json`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Entry {
    pub id: Id,
    pub at_ms: u64,
    pub text: String,
    pub lang: String,
    pub secs: f32,
    pub audio: Option<String>,
    pub state: EntryState,
}

/// Validate that a stored recording file name is strictly a bare file name inside `recordings\`.
/// Rejects path traversal (`..`), directory separators, drive letters, and empty names.
pub fn is_safe_audio_name(name: &str) -> bool {
    if name.is_empty()
        || name == "."
        || name == ".."
        || name.contains('/')
        || name.contains('\\')
        || name.contains(':')
        || name.contains('\0')
    {
        return false;
    }
    let p = Path::new(name);
    let mut comps = p.components();
    matches!(comps.next(), Some(Component::Normal(_)))
        && comps.next().is_none()
        && p.file_name() == Some(OsStr::new(name))
}

/// Current epoch timestamp in milliseconds.
pub fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as u64)
}

/// Persistent list of dictation entries (newest first) and their audio files.
pub struct History {
    entries: Vec<Entry>,
    file: PathBuf,
    recordings_dir: PathBuf,
}

impl History {
    /// Load history from `<data_dir>/history.json` (renaming corrupt files to `*.bad`).
    pub fn load(data_dir: &Path) -> Self {
        let file = data_dir.join("history.json");
        let recordings_dir = data_dir.join("recordings");
        let mut entries: Vec<Entry> = read_json_or_recover(&file);
        // Sanitize any untrusted audio names read from disk.
        for e in &mut entries {
            if let Some(ref name) = e.audio
                && !is_safe_audio_name(name)
            {
                e.audio = None;
            }
        }
        if entries.len() > MAX_ENTRIES {
            entries.truncate(MAX_ENTRIES);
        }
        Self {
            entries,
            file,
            recordings_dir,
        }
    }

    pub fn recordings_dir(&self) -> &Path {
        &self.recordings_dir
    }

    pub fn entries(&self) -> &[Entry] {
        &self.entries
    }

    pub fn next_id(&self) -> Id {
        self.entries
            .iter()
            .map(|e| e.id)
            .max()
            .unwrap_or(0)
            .saturating_add(1)
    }

    pub fn get(&self, id: Id) -> Option<&Entry> {
        self.entries.iter().find(|e| e.id == id)
    }

    /// Resolve a safe audio path inside `recordings\`, returning `None` if absent or unsafe.
    pub fn audio_path(&self, entry: &Entry) -> Option<PathBuf> {
        let name = entry.audio.as_deref()?;
        if !is_safe_audio_name(name) {
            return None;
        }
        Some(self.recordings_dir.join(name))
    }

    pub fn save(&self) -> Result<(), String> {
        write_json_atomic(&self.file, &self.entries)
    }

    /// Add a new entry at the front, cap to 1000 entries, prune old `Ok` recordings, and save.
    pub fn add(&mut self, mut entry: Entry, keep_recordings: u32) -> Result<(), String> {
        if let Some(ref name) = entry.audio
            && !is_safe_audio_name(name)
        {
            entry.audio = None;
        }
        self.entries.insert(0, entry);
        while self.entries.len() > MAX_ENTRIES {
            if let Some(evicted) = self.entries.pop() {
                self.remove_audio_file(&evicted);
            }
        }
        self.prune_recordings(keep_recordings);
        self.save()
    }

    /// Update a failed/recovered entry after a successful retry, pruning recordings if needed.
    pub fn mark_retried(
        &mut self,
        id: Id,
        text: String,
        lang: String,
        secs: f32,
        keep_recordings: u32,
    ) -> Result<bool, String> {
        let Some(entry) = self.entries.iter_mut().find(|e| e.id == id) else {
            return Ok(false);
        };
        entry.text = text;
        entry.lang = lang;
        entry.secs = secs;
        entry.state = EntryState::Ok;
        self.prune_recordings(keep_recordings);
        self.save()?;
        Ok(true)
    }

    /// Keep at most `keep_recordings` audio files for `EntryState::Ok` entries.
    /// Failed and recovered recordings are always kept until retried or deleted.
    pub fn prune_recordings(&mut self, keep_recordings: u32) {
        let mut kept_ok = 0u32;
        let mut to_remove = Vec::new();
        for entry in &mut self.entries {
            if entry.state != EntryState::Ok {
                continue;
            }
            if entry.audio.is_some() {
                if kept_ok < keep_recordings {
                    kept_ok += 1;
                } else if let Some(name) = entry.audio.take() {
                    to_remove.push(name);
                }
            }
        }
        for name in to_remove {
            if is_safe_audio_name(&name) {
                let _ = fs::remove_file(self.recordings_dir.join(name));
            }
        }
    }

    /// Delete one entry and its recording file (if any).
    pub fn delete(&mut self, id: Id) -> Result<bool, String> {
        let Some(pos) = self.entries.iter().position(|e| e.id == id) else {
            return Ok(false);
        };
        let removed = self.entries.remove(pos);
        self.remove_audio_file(&removed);
        self.save()?;
        Ok(true)
    }

    /// Delete all entries and their recording files.
    pub fn clear(&mut self) -> Result<(), String> {
        let old = std::mem::take(&mut self.entries);
        for entry in old {
            self.remove_audio_file(&entry);
        }
        self.save()
    }

    /// Ids of the entries that have outlived `days` (0: none, they are kept for ever).
    ///
    /// Walks from the oldest entry by order of creation and stops at the first recent one: an entry made
    /// after it but dated before it was written while the clock was behind, and is not really old.
    /// Entries dated in the future are passed over.
    pub fn expired(&self, now_ms: u64, days: u32) -> HashSet<Id> {
        let mut out = HashSet::new();
        let Some(cutoff) = now_ms.checked_sub(u64::from(days) * DAY_MS) else {
            return out;
        };
        if days == 0 {
            return out;
        }
        for entry in self.entries.iter().rev() {
            if entry.at_ms < cutoff {
                out.insert(entry.id);
            } else if entry.at_ms <= now_ms {
                break;
            }
        }
        out
    }

    /// Delete the expired entries and their recordings, except those in `busy`. Returns how many went.
    pub fn purge(&mut self, now_ms: u64, days: u32, busy: &HashSet<Id>) -> Result<usize, String> {
        let mut gone = self.expired(now_ms, days);
        gone.retain(|id| !busy.contains(id));
        if gone.is_empty() {
            return Ok(0);
        }
        let before = self.entries.clone();
        self.entries.retain(|e| !gone.contains(&e.id));
        // The recordings go only once the list without them is on disk.
        if let Err(e) = self.save() {
            self.entries = before;
            return Err(e);
        }
        let used: HashSet<&str> = self
            .entries
            .iter()
            .filter_map(|e| e.audio.as_deref())
            .collect();
        for entry in before.iter().filter(|e| gone.contains(&e.id)) {
            if entry.audio.as_deref().is_some_and(|a| !used.contains(a)) {
                self.remove_audio_file(entry);
            }
        }
        Ok(before.len() - self.entries.len())
    }

    /// Like [`Self::load`] for a reader that must not move a damaged file out of the way.
    pub fn try_load(data_dir: &Path) -> Result<Self, String> {
        crate::check_json::<Vec<Entry>>(&data_dir.join("history.json"))?;
        Ok(Self::load(data_dir))
    }

    /// Return the newest `n` entries.
    pub fn recent(&self, n: usize) -> Vec<Entry> {
        self.entries.iter().take(n).cloned().collect()
    }

    /// Case-insensitive substring search over `text`, paginated by `offset` and `limit`.
    pub fn query(&self, query: &str, offset: usize, limit: usize) -> Vec<Entry> {
        let q = query.trim().to_lowercase();
        self.entries
            .iter()
            .filter(|e| q.is_empty() || e.text.to_lowercase().contains(&q))
            .skip(offset)
            .take(limit)
            .cloned()
            .collect()
    }

    /// Scan `recordings\` at start-up for leftover `.part` journals (section 6.5).
    /// Files over 1 s become WAV files with a `Recovered` history entry; shorter ones are removed.
    pub fn recover_orphans(&mut self) -> Result<Vec<Entry>, String> {
        let Ok(rd) = fs::read_dir(&self.recordings_dir) else {
            return Ok(Vec::new());
        };
        let mut parts: Vec<PathBuf> = rd
            .filter_map(Result::ok)
            .map(|e| e.path())
            .filter(|p| p.extension() == Some(OsStr::new("part")))
            .collect();
        parts.sort();

        let mut recovered = Vec::new();
        for part in parts {
            let len = match fs::metadata(&part) {
                Ok(m) => m.len(),
                Err(_) => continue,
            };
            // Only recordings strictly over 1 second are worth recovering.
            if len <= BYTES_PER_SEC {
                let _ = fs::remove_file(&part);
                continue;
            }
            let at_ms = fs::metadata(&part)
                .and_then(|m| m.modified())
                .ok()
                .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                .map_or_else(now_ms, |d| d.as_millis() as u64);
            let id = self.next_id();
            let wav_name = format!("recovered-{at_ms}-{id}.wav");
            let wav_path = self.recordings_dir.join(&wav_name);
            match wav::finalize_part_to_wav(&part, &wav_path) {
                Ok(secs) => {
                    let entry = Entry {
                        id,
                        at_ms,
                        text: String::new(),
                        lang: String::new(),
                        secs,
                        audio: Some(wav_name),
                        state: EntryState::Recovered,
                    };
                    self.entries.insert(0, entry.clone());
                    recovered.push(entry);
                }
                // For example a full disk: the journal stays for the next start.
                Err(e) => crate::log_warn(&format!("cannot recover a recording: {e}")),
            }
        }

        if !recovered.is_empty() {
            while self.entries.len() > MAX_ENTRIES {
                if let Some(evicted) = self.entries.pop() {
                    self.remove_audio_file(&evicted);
                }
            }
            self.save()?;
        }
        Ok(recovered)
    }

    fn remove_audio_file(&self, entry: &Entry) {
        if let Some(path) = self.audio_path(entry) {
            let _ = fs::remove_file(path);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn safe_audio_name_blocks_traversal() {
        assert!(is_safe_audio_name("2026-01-01-1.wav"));
        assert!(!is_safe_audio_name(""));
        assert!(!is_safe_audio_name("."));
        assert!(!is_safe_audio_name(".."));
        assert!(!is_safe_audio_name("../secret.wav"));
        assert!(!is_safe_audio_name("sub/a.wav"));
        assert!(!is_safe_audio_name("sub\\a.wav"));
        assert!(!is_safe_audio_name("C:a.wav"));
        assert!(!is_safe_audio_name("a.wav:ads"));
    }

    #[test]
    fn retention_keeps_failed_and_prunes_old_ok() {
        let dir =
            std::env::temp_dir().join(format!("tinywispr-history-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let rec = dir.join("recordings");
        fs::create_dir_all(&rec).expect("mkdir");

        let mut h = History::load(&dir);

        // Add a failed entry with audio: must never be pruned by keep_recordings=1.
        fs::write(rec.join("fail.wav"), b"fail").expect("w");
        h.add(
            Entry {
                id: 1,
                at_ms: 100,
                text: String::new(),
                lang: String::new(),
                secs: 2.0,
                audio: Some("fail.wav".into()),
                state: EntryState::Failed,
            },
            1,
        )
        .expect("add fail");

        // Add two Ok entries with audio; keep_recordings = 1 should delete the older Ok wav.
        fs::write(rec.join("ok1.wav"), b"ok1").expect("w");
        h.add(
            Entry {
                id: 2,
                at_ms: 200,
                text: "First note".into(),
                lang: "en".into(),
                secs: 1.0,
                audio: Some("ok1.wav".into()),
                state: EntryState::Ok,
            },
            1,
        )
        .expect("add ok1");

        fs::write(rec.join("ok2.wav"), b"ok2").expect("w");
        h.add(
            Entry {
                id: 3,
                at_ms: 300,
                text: "Second note".into(),
                lang: "en".into(),
                secs: 1.0,
                audio: Some("ok2.wav".into()),
                state: EntryState::Ok,
            },
            1,
        )
        .expect("add ok2");

        assert!(rec.join("fail.wav").exists());
        assert!(!rec.join("ok1.wav").exists());
        assert!(rec.join("ok2.wav").exists());
        assert_eq!(h.query("first", 0, 10).len(), 1);
        assert_eq!(h.recent(2).len(), 2);

        // Reload and confirm persistence.
        let h2 = History::load(&dir);
        assert_eq!(h2.entries().len(), 3);
        assert_eq!(h2.get(2).and_then(|e| e.audio.as_deref()), None);
        assert_eq!(h2.get(1).and_then(|e| e.audio.as_deref()), Some("fail.wav"));

        let _ = fs::remove_dir_all(&dir);
    }

    fn scratch(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("tw-history-{tag}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join("recordings")).expect("mkdir");
        dir
    }

    fn put(h: &mut History, id: Id, at_ms: u64, state: EntryState) {
        let name = format!("{id}.wav");
        fs::write(h.recordings_dir.join(&name), b"wav").expect("audio");
        let entry = Entry {
            id,
            at_ms,
            text: format!("entry {id}"),
            lang: "en".into(),
            secs: 1.0,
            audio: Some(name),
            state,
        };
        h.add(entry, 50).expect("add");
    }

    const NOW: u64 = 2_000_000_000_000;

    fn ids(h: &History) -> Vec<Id> {
        h.entries().iter().map(|e| e.id).collect()
    }

    #[test]
    fn purge_removes_old_entries_and_only_their_recordings() {
        let dir = scratch("purge");
        let mut h = History::load(&dir);
        put(&mut h, 1, NOW - 30 * DAY_MS, EntryState::Ok);
        put(&mut h, 2, NOW - 9 * DAY_MS, EntryState::Failed);
        put(&mut h, 3, NOW - 8 * DAY_MS, EntryState::Recovered);
        put(&mut h, 4, NOW - 7 * DAY_MS, EntryState::Ok); // exactly the limit: not older
        put(&mut h, 5, NOW + 5 * DAY_MS, EntryState::Ok); // dated in the future
        fs::write(dir.join("recordings/stray.wav"), b"x").expect("stray");
        fs::write(dir.join("recordings/9.part"), b"x").expect("part");

        assert_eq!(h.purge(NOW, 0, &HashSet::new()), Ok(0));
        assert_eq!(h.purge(NOW, 10, &HashSet::new()), Ok(1));
        // Entry 2 is being retried.
        assert_eq!(h.purge(NOW, 7, &HashSet::from([2])), Ok(1));
        assert_eq!(ids(&h), [5, 4, 2]);
        assert_eq!(ids(&History::load(&dir)), [5, 4, 2]);
        for (name, there) in [
            ("1.wav", false),
            ("2.wav", true),
            ("3.wav", false),
            ("4.wav", true),
            ("5.wav", true),
            ("stray.wav", true),
            ("9.part", true),
        ] {
            assert_eq!(dir.join("recordings").join(name).exists(), there, "{name}");
        }
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_clock_set_back_deletes_nothing() {
        let dir = scratch("clock");
        let mut h = History::load(&dir);
        put(&mut h, 1, NOW - 2 * DAY_MS, EntryState::Ok);
        put(&mut h, 2, NOW - DAY_MS, EntryState::Ok);
        for now in [NOW - 30 * DAY_MS, 0, DAY_MS] {
            assert_eq!(h.purge(now, 7, &HashSet::new()), Ok(0), "now {now}");
        }
        // Dictated while the clock was far behind, then the clock was put right.
        put(&mut h, 3, NOW - 900 * DAY_MS, EntryState::Ok);
        assert_eq!(h.purge(NOW, 7, &HashSet::new()), Ok(0));
        assert_eq!(ids(&h), [3, 2, 1]);
        // It goes with its neighbours once they are old.
        assert_eq!(h.purge(NOW + 30 * DAY_MS, 7, &HashSet::new()), Ok(3));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_purge_that_cannot_be_saved_deletes_nothing() {
        let dir = scratch("unsaved");
        let mut h = History::load(&dir);
        put(&mut h, 1, NOW - 30 * DAY_MS, EntryState::Ok);
        fs::create_dir(dir.join("history.json.tmp")).expect("block the save");
        assert!(h.purge(NOW, 7, &HashSet::new()).is_err());
        assert_eq!(ids(&h), [1]);
        assert!(dir.join("recordings/1.wav").exists());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn recover_orphans_converts_long_part_and_deletes_short_part() {
        let dir =
            std::env::temp_dir().join(format!("tinywispr-recover-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let rec = dir.join("recordings");
        fs::create_dir_all(&rec).expect("mkdir");

        // Short part (0.5 s): should be deleted without creating a history entry.
        fs::write(rec.join("1.part"), vec![0u8; 16_000]).expect("short part");
        // Long part (1.5 s): should become a WAV and a Recovered entry.
        fs::write(rec.join("2.part"), vec![0u8; 48_000]).expect("long part");

        let mut h = History::load(&dir);
        let recovered = h.recover_orphans().expect("recover");
        assert_eq!(recovered.len(), 1);
        assert_eq!(recovered[0].state, EntryState::Recovered);
        assert!((recovered[0].secs - 1.5).abs() < 0.01);
        assert!(!rec.join("1.part").exists());
        assert!(!rec.join("2.part").exists());
        let wav_path = h.audio_path(&recovered[0]).expect("wav path");
        assert!(wav_path.exists());
        let pcm = wav::read_wav(&wav_path).expect("valid wav");
        assert_eq!(pcm.len(), 24_000);

        let _ = fs::remove_dir_all(&dir);
    }
}
