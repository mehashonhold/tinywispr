//! Core's data as the window shows it, settings validation, and other pure mapping.

use std::collections::HashSet;
use std::path::Path;

use tinywispr_core::control::clean_words;
use tinywispr_core::flow::{Caption, Id};
use tinywispr_core::history::Entry;
use tinywispr_core::packs::{DownloadProgress, INCLUDED_PACK, catalog};
use tinywispr_core::settings::Settings;
use tinywispr_glass::model::{CaptionEventDto, DownloadEventDto, EntryDto, LangDto};

pub const APP_VERSION: &str = env!("CARGO_PKG_VERSION");

pub fn download_event(p: DownloadProgress) -> DownloadEventDto {
    DownloadEventDto {
        pack: p.pack,
        done: p.done,
        total: p.total,
        state: p.state,
        message: p.message,
    }
}

/// Map a raw microphone RMS (typical speech ~0.02..0.15) into a perceptual `0.0..=1.0` level.
pub fn perceptual_level(rms: f32) -> f32 {
    if !rms.is_finite() || rms <= 0.0 {
        return 0.0;
    }
    ((20.0 * rms.log10() + 55.0) / 40.0).clamp(0.0, 1.0)
}

/// Convert a core `Caption` to what the live words window shows.
pub fn caption_to_dto(cap: &Caption, key: u64, lang: Option<&str>) -> CaptionEventDto {
    match cap {
        Caption::Hidden => CaptionEventDto {
            kind: "hidden".into(),
            hands_free: false,
            settled: String::new(),
            tail: String::new(),
            text: String::new(),
            lang: None,
            key,
        },
        Caption::Listening { hands_free } => CaptionEventDto {
            kind: "listening".into(),
            hands_free: *hands_free,
            settled: String::new(),
            tail: String::new(),
            text: String::new(),
            lang: None,
            key,
        },
        Caption::Words { settled, tail } => CaptionEventDto {
            kind: "words".into(),
            hands_free: false,
            settled: settled.clone(),
            tail: tail.clone(),
            text: String::new(),
            lang: lang.filter(|s| !s.is_empty()).map(str::to_string),
            key,
        },
        Caption::Finishing => CaptionEventDto {
            kind: "finishing".into(),
            hands_free: false,
            settled: String::new(),
            tail: String::new(),
            text: String::new(),
            lang: None,
            key,
        },
        Caption::Message { text, .. } => CaptionEventDto {
            kind: "message".into(),
            hands_free: false,
            settled: String::new(),
            tail: String::new(),
            text: text.clone(),
            lang: None,
            key,
        },
    }
}

/// Map a core history `Entry` to a row of the window.
pub fn entry_to_dto(entry: &Entry, retrying: &HashSet<Id>) -> EntryDto {
    let lang_name = if entry.lang.is_empty() {
        String::new()
    } else {
        catalog()
            .lang(&entry.lang)
            .map(|l| l.name.clone())
            .unwrap_or_else(|| entry.lang.clone())
    };
    EntryDto {
        id: entry.id,
        at: entry.at_ms,
        text: entry.text.clone(),
        lang: entry.lang.clone(),
        lang_name,
        secs: entry.secs,
        has_audio: entry.audio.is_some(),
        retrying: retrying.contains(&entry.id),
        state: entry.state,
    }
}

/// Build the full language list for `AppState.langs` from the catalog, installed packs, and enabled codes.
pub fn build_langs(models_dir: &Path, langs_on: &[String]) -> Vec<LangDto> {
    let cat = catalog();
    let mut rows: Vec<(usize, LangDto)> = Vec::with_capacity(cat.langs.len());

    for (idx, info) in cat.langs.iter().enumerate() {
        let installed_pack = cat.pack_for(models_dir, &info.code);
        let Some(pack) = installed_pack.or_else(|| cat.pack_to_download(&info.code)) else {
            continue;
        };
        let installed = installed_pack.is_some();
        let on = installed && langs_on.iter().any(|c| c.eq_ignore_ascii_case(&info.code));
        rows.push((
            idx,
            LangDto {
                code: info.code.clone(),
                name: info.name.clone(),
                native: info.native.clone(),
                pack: pack.id().to_string(),
                mb: pack.mb(),
                installed,
                on,
                pack_langs: pack.langs.clone(),
            },
        ));
    }

    // Keep the included en-ru-uk pack's languages first so English sits at the top of "On this PC".
    rows.sort_by_key(|(idx, row)| (if row.pack == INCLUDED_PACK { 0u8 } else { 1u8 }, *idx));
    rows.into_iter().map(|(_, row)| row).collect()
}

/// Validate incoming settings from the UI and merge with the conductor's authoritative `last_lang`.
/// On error, returns a plain-English message and the caller must leave existing settings unchanged.
pub fn validate_and_merge_settings(
    incoming: &Settings,
    current: &Settings,
    models_dir: &Path,
) -> Result<Settings, String> {
    incoming.shortcut.check()?;

    if !matches!(incoming.keep_recordings, 0 | 10 | 50) {
        return Err("Choose 10, 50, or Never for keeping recordings.".into());
    }
    if !matches!(incoming.keep_history_days, 0 | 7 | 10) {
        return Err("Choose 7 days, 10 days, or Never for deleting old history.".into());
    }

    let cat = catalog();
    let mut langs_on: Vec<String> = Vec::new();
    for raw in &incoming.langs_on {
        let code = raw.trim().to_ascii_lowercase();
        if code.is_empty() {
            continue;
        }
        let Some(info) = cat.lang(&code) else {
            return Err("Unknown language selected.".into());
        };
        if cat.pack_for(models_dir, &info.code).is_none() {
            return Err(format!("{} is not installed on this PC.", info.name));
        }
        if !langs_on.contains(&info.code) {
            langs_on.push(info.code.clone());
        }
    }
    if langs_on.is_empty() {
        return Err("At least one installed language must stay on.".into());
    }

    let (names, fixes) = clean_words(&incoming.names, &incoming.fixes)?;

    Ok(Settings {
        shortcut: incoming.shortcut.clone(),
        mode: incoming.mode,
        mic: incoming.mic.trim().to_string(),
        preview: incoming.preview,
        sounds: incoming.sounds,
        restore_clipboard: incoming.restore_clipboard,
        keep_recordings: incoming.keep_recordings,
        keep_history_days: incoming.keep_history_days,
        theme: incoming.theme,
        langs_on,
        // Keep the conductor's last_lang so stale UI snapshots never overwrite recent dictations.
        last_lang: current.last_lang.clone(),
        names,
        fixes,
    })
}

/// True if at least one enabled language has an installed pack (and base models exist).
pub fn has_usable_model(models_dir: &Path, langs_on: &[String]) -> bool {
    let cat = catalog();
    if !cat.is_base_installed(models_dir) {
        return false;
    }
    langs_on
        .iter()
        .any(|code| cat.pack_for(models_dir, code).is_some())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use tinywispr_core::control::{MAX_NAMES, MAX_WORD_CHARS};
    use tinywispr_core::history::EntryState;
    use tinywispr_core::settings::{Shortcut, vk};
    use tinywispr_core::text::Fix;

    fn temp_models_dir(tag: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!("tw-state-{tag}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).expect("mkdir");
        dir
    }

    fn install_fake_pack(dir: &Path, file: &str) {
        let mut data = b"TZF7".to_vec();
        data.resize(64, 0);
        fs::write(dir.join(file), data).expect("write tzf");
    }

    #[test]
    fn perceptual_level_maps_speech_rms_into_unit_range() {
        assert_eq!(perceptual_level(0.0), 0.0);
        assert_eq!(perceptual_level(-0.5), 0.0);
        assert_eq!(perceptual_level(f32::NAN), 0.0);
        assert_eq!(perceptual_level(0.001), 0.0);
        let quiet_speech = perceptual_level(0.02);
        let loud_speech = perceptual_level(0.15);
        assert!(
            (0.45..=0.60).contains(&quiet_speech),
            "quiet_speech={quiet_speech}"
        );
        assert!(
            (0.90..=1.0).contains(&loud_speech),
            "loud_speech={loud_speech}"
        );
        assert_eq!(perceptual_level(1.0), 1.0);
    }

    #[test]
    fn validate_settings_preserves_last_lang_trims_and_rejects_bad_inputs() {
        let dir = temp_models_dir("validate");
        install_fake_pack(&dir, "en-ru-uk.tzf");

        let current = Settings {
            last_lang: Some("ru".into()),
            ..Settings::default()
        };

        let incoming = Settings {
            langs_on: vec![" EN ".into(), "en".into(), "ru".into()],
            last_lang: Some("en".into()), // stale from UI
            names: vec!["  Tauri  ".into(), "".into(), "Tauri".into()],
            fixes: vec![
                Fix {
                    heard: "  tiny whisper ".into(),
                    written: " TinyWispr ".into(),
                },
                Fix {
                    heard: "   ".into(),
                    written: "ignored".into(),
                },
            ],
            ..Settings::default()
        };

        let merged = validate_and_merge_settings(&incoming, &current, &dir).expect("valid");
        assert_eq!(merged.last_lang.as_deref(), Some("ru"));
        assert_eq!(merged.langs_on, vec!["en", "ru"]);
        assert_eq!(merged.names, vec!["Tauri"]);
        assert_eq!(
            merged.fixes,
            vec![Fix {
                heard: "tiny whisper".into(),
                written: "TinyWispr".into(),
            }]
        );

        // Reject uninstalled language.
        let bad_lang = Settings {
            langs_on: vec!["bn".into()],
            ..Settings::default()
        };
        assert!(validate_and_merge_settings(&bad_lang, &current, &dir).is_err());

        // Reject empty languages.
        let empty_langs = Settings {
            langs_on: vec![],
            ..Settings::default()
        };
        assert!(validate_and_merge_settings(&empty_langs, &current, &dir).is_err());

        // Reject invalid shortcut.
        let bad_shortcut = Settings {
            shortcut: Shortcut {
                ctrl: true,
                alt: false,
                shift: false,
                win: false,
                vk: b'C' as u32,
            },
            ..Settings::default()
        };
        assert!(validate_and_merge_settings(&bad_shortcut, &current, &dir).is_err());

        // Reject overlong name.
        let long_name = Settings {
            names: vec!["a".repeat(MAX_WORD_CHARS + 1)],
            ..Settings::default()
        };
        assert!(validate_and_merge_settings(&long_name, &current, &dir).is_err());

        // Reject too many names.
        let too_many_names = Settings {
            names: (0..=MAX_NAMES).map(|i| format!("n{i}")).collect(),
            ..Settings::default()
        };
        assert!(validate_and_merge_settings(&too_many_names, &current, &dir).is_err());

        // Reject invalid keep_recordings.
        let bad_keep = Settings {
            keep_recordings: 25,
            ..Settings::default()
        };
        assert!(validate_and_merge_settings(&bad_keep, &current, &dir).is_err());

        for (days, ok) in [(0, true), (7, true), (10, true), (1, false), (30, false)] {
            let s = Settings {
                keep_history_days: days,
                ..Settings::default()
            };
            let merged = validate_and_merge_settings(&s, &current, &dir);
            assert_eq!(merged.map(|m| m.keep_history_days).ok(), ok.then_some(days));
        }

        // Reject Esc shortcut.
        let esc_sc = Settings {
            shortcut: Shortcut {
                ctrl: false,
                alt: false,
                shift: false,
                win: false,
                vk: vk::ESC,
            },
            ..Settings::default()
        };
        assert!(validate_and_merge_settings(&esc_sc, &current, &dir).is_err());

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn entry_and_caption_mapping() {
        let entry = Entry {
            id: 42,
            at_ms: 1_700_000_000_000,
            text: "Hello".into(),
            lang: "en".into(),
            secs: 2.5,
            audio: Some("clip.wav".into()),
            state: EntryState::Ok,
        };
        let mut retrying = HashSet::new();
        retrying.insert(42);
        let dto = entry_to_dto(&entry, &retrying);
        assert_eq!(dto.id, 42);
        assert_eq!(dto.at, 1_700_000_000_000);
        assert_eq!(dto.lang_name, "English");
        assert!(dto.has_audio);
        assert!(dto.retrying);

        let cap = caption_to_dto(
            &Caption::Words {
                settled: "one".into(),
                tail: "two".into(),
            },
            7,
            Some("en"),
        );
        assert_eq!(cap.kind, "words");
        assert_eq!(cap.settled, "one");
        assert_eq!(cap.tail, "two");
        assert_eq!(cap.lang.as_deref(), Some("en"));
        assert_eq!(cap.key, 7);
    }
}
