//! Which language a dictation is in (section 6.3).

use tinyasr::lid;

/// Seconds of audio after which the language is checked while still speaking.
pub const MID_CHECK_SECS: [f32; 3] = [1.5, 3.0, 6.0];

/// Share needed to switch while still speaking.
pub const MID_SWITCH_SHARE: f32 = 0.85;

/// Share needed to switch at the end, with all the audio at hand.
pub const END_SWITCH_SHARE: f32 = 0.60;

/// Most audio handed to language detection (it hears only the first 30 s of speech in it).
pub const MAX_LID_SAMPLES: usize = 60 * 16_000;

/// The language to start with: the last one used, else English, else the first one switched on.
pub fn pick_initial(langs_on: &[String], last_lang: Option<&str>) -> Option<String> {
    let on = |code: &str| langs_on.iter().find(|l| l.eq_ignore_ascii_case(code));
    last_lang
        .and_then(on)
        .or_else(|| on("en"))
        .or_else(|| langs_on.first())
        .cloned()
}

/// Only detect when there is something to choose from.
pub fn should_detect(langs_on: &[String]) -> bool {
    langs_on.len() > 1
}

/// The likeliest of `langs_on` in this audio and its share among them, 0..1. `None` without speech.
///
/// `lid::Model::detect` is not enough: its probability also counts languages that are not switched on, so clear
/// English scores 0.19 when a third of the mass goes elsewhere.
pub fn detect(model: &lid::Model, audio: &[f32], langs_on: &[&str]) -> Option<(String, f32)> {
    let audio = &audio[..audio.len().min(MAX_LID_SAMPLES)];
    let speech = model.speech(audio);
    let heard = speech.as_deref().unwrap_or(audio);
    if heard.is_empty() {
        return None;
    }
    let probs = model.restrict(&model.predict_parallel(heard, lid::Mode::Fast), langs_on);
    top_share(model.languages(), &probs, langs_on)
}

fn top_share(model_langs: &[String], probs: &[f32], langs_on: &[&str]) -> Option<(String, f32)> {
    let mut sum = 0.0;
    let mut best: Option<(&str, f32)> = None;
    for (lang, &p) in model_langs.iter().zip(probs) {
        let base = lang.split('-').next().unwrap_or(lang);
        let Some(code) = langs_on
            .iter()
            .find(|c| c.eq_ignore_ascii_case(lang) || c.eq_ignore_ascii_case(base))
        else {
            continue;
        };
        sum += p;
        if best.is_none_or(|(_, b)| p > b) {
            best = Some((code, p));
        }
    }
    best.filter(|_| sum > 0.0)
        .map(|(code, p)| (code.to_string(), p / sum))
}

/// The language to change to, if another one than `current` was heard with at least `min_share`.
pub fn switch_to(current: &str, heard: Option<&(String, f32)>, min_share: f32) -> Option<String> {
    heard
        .filter(|(lang, share)| !lang.eq_ignore_ascii_case(current) && *share >= min_share)
        .map(|(lang, _)| lang.clone())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn langs(codes: &[&str]) -> Vec<String> {
        codes.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn initial_language() {
        for (on, last, want) in [
            (&[][..], None, None),
            (&["de"][..], None, Some("de")),
            (&["de", "en"][..], None, Some("en")),
            (&["de", "en", "ru"][..], Some("ru"), Some("ru")),
            (&["de", "en"][..], Some("fr"), Some("en")),
            (&["de", "fr"][..], Some("ru"), Some("de")),
        ] {
            assert_eq!(pick_initial(&langs(on), last).as_deref(), want);
        }
    }

    #[test]
    fn detects_only_with_a_choice() {
        assert!(!should_detect(&[]));
        assert!(!should_detect(&langs(&["en"])));
        assert!(should_detect(&langs(&["en", "bn"])));
    }

    #[test]
    fn share_ignores_languages_that_are_off() {
        let model = langs(&["en", "bn", "other"]);
        // Measured on a clear English clip.
        let (lang, share) = top_share(&model, &[0.188, 0.001, 0.811], &["en", "bn"]).unwrap();
        assert_eq!(lang, "en");
        assert!(share > 0.99);
        assert_eq!(top_share(&model, &[0.0, 0.0, 1.0], &["en", "bn"]), None);
        assert_eq!(top_share(&model, &[0.5, 0.5, 0.0], &["fr"]), None);
    }

    #[test]
    fn switches_only_when_sure_enough() {
        let heard = |l: &str, s: f32| Some((l.to_string(), s));
        for (heard, min, want) in [
            (None, 0.6, None),
            (heard("en", 0.99), 0.6, None),
            (heard("bn", 0.59), 0.6, None),
            (heard("bn", 0.60), 0.6, Some("bn")),
            (heard("bn", 0.84), 0.85, None),
            (heard("bn", 0.85), 0.85, Some("bn")),
        ] {
            assert_eq!(switch_to("en", heard.as_ref(), min).as_deref(), want);
        }
    }
}
