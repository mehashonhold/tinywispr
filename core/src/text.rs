//! Text assembly from recognizer words, user word fixes, and paste spacing.

use serde::{Deserialize, Serialize};

/// A user-defined replacement applied after recognition.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Fix {
    pub heard: String,
    pub written: String,
}

/// Join recognized words with spaces, honouring `word.join` and newline words (`\n`, `\n\n`).
pub fn join_words(words: &[tinyasr::Word]) -> String {
    let mut out = String::new();
    for w in words {
        if w.text.is_empty() {
            continue;
        }
        let is_nl = w.text == "\n" || w.text == "\n\n" || w.text.starts_with('\n');
        if !out.is_empty() && !w.join && !is_nl && !out.ends_with('\n') {
            out.push(' ');
        }
        out.push_str(&w.text);
    }
    out
}

/// Whether a consecutive dictation pasted into the same untouched window needs a leading space.
pub fn needs_space_before(text: &str) -> bool {
    text.chars().next().is_some_and(char::is_alphanumeric)
}

/// Prepend a space when pasting consecutively into the same window if `needs_space_before(text)`.
pub fn prepend_space_if_needed(text: &str, consecutive: bool) -> String {
    if consecutive && needs_space_before(text) {
        let mut s = String::with_capacity(text.len() + 1);
        s.push(' ');
        s.push_str(text);
        s
    } else {
        text.to_string()
    }
}

/// Punctuation that commonly wraps a word at its start or end without being part of the word.
/// Combining marks (Indic/Arabic vowel signs, virama, etc.) are intentionally excluded.
fn is_edge_punct(c: char) -> bool {
    matches!(
        c,
        '.' | ','
            | '!'
            | '?'
            | ';'
            | ':'
            | '"'
            | '\''
            | '('
            | ')'
            | '['
            | ']'
            | '{'
            | '}'
            | '<'
            | '>'
            | '-'
            | '–'
            | '—'
            | '…'
            | '«'
            | '»'
            | '“'
            | '”'
            | '‘'
            | '’'
            | '„'
            | '‚'
            | '‹'
            | '›'
            | '।'
            | '॥'
            | '。'
            | '？'
            | '！'
            | '，'
            | '、'
            | '；'
            | '：'
            | '（'
            | '）'
            | '「'
            | '」'
            | '『'
            | '』'
            | '《'
            | '》'
            | '؟'
            | '،'
            | '؛'
            | '។'
    )
}

/// Scripts written without spaces between words (CJK, Thai, Lao, Khmer, Myanmar).
fn is_nonspaced_script(c: char) -> bool {
    matches!(
        c as u32,
        0x0E00..=0x0EFF // Thai & Lao
        | 0x1000..=0x109F // Myanmar
        | 0x1780..=0x17FF // Khmer
        | 0x3040..=0x30FF // Hiragana & Katakana
        | 0x3400..=0x4DBF // CJK Ext A
        | 0x4E00..=0x9FFF // CJK Unified Ideographs
        | 0xF900..=0xFAFF // CJK Compatibility Ideographs
    )
}

struct Token<'a> {
    start: usize,
    end: usize,
    raw: &'a str,
    lead: &'a str,
    core: &'a str,
    trail: &'a str,
    core_lower: String,
    raw_lower: String,
}

fn split_token(text: &str, start: usize, end: usize) -> Token<'_> {
    let raw = &text[start..end];
    let lead_len = raw
        .char_indices()
        .find(|&(_, c)| !is_edge_punct(c))
        .map_or(raw.len(), |(i, _)| i);
    let rest = &raw[lead_len..];
    let trail_start_in_rest = rest
        .char_indices()
        .rev()
        .find(|&(_, c)| !is_edge_punct(c))
        .map_or(0, |(i, c)| i + c.len_utf8());
    let lead = &raw[..lead_len];
    let core = &rest[..trail_start_in_rest];
    let trail = &rest[trail_start_in_rest..];
    Token {
        start,
        end,
        raw,
        lead,
        core,
        trail,
        core_lower: core.to_lowercase(),
        raw_lower: raw.to_lowercase(),
    }
}

fn tokenize(text: &str) -> Vec<Token<'_>> {
    let mut tokens = Vec::new();
    let mut in_word = false;
    let mut start = 0;
    for (i, c) in text.char_indices() {
        if c.is_whitespace() {
            if in_word {
                tokens.push(split_token(text, start, i));
                in_word = false;
            }
        } else if !in_word {
            start = i;
            in_word = true;
        }
    }
    if in_word {
        tokens.push(split_token(text, start, text.len()));
    }
    tokens
}

struct PreparedFix<'a> {
    words: Vec<String>,
    heard_lower: String,
    has_edge_punct: bool,
    nonspaced: bool,
    written: &'a str,
}

/// Apply user fixes: whole-word, case-insensitive, keeping surrounding punctuation,
/// longest match first, across multiple words and any script.
pub fn apply_fixes(text: &str, fixes: &[Fix]) -> String {
    if text.is_empty() || fixes.is_empty() {
        return text.to_string();
    }

    let mut prepared: Vec<PreparedFix<'_>> = fixes
        .iter()
        .filter_map(|f| {
            let trimmed = f.heard.trim();
            if trimmed.is_empty() {
                return None;
            }
            let words: Vec<String> = trimmed
                .split_whitespace()
                .map(|w| w.to_lowercase())
                .collect();
            if words.is_empty() {
                return None;
            }
            let heard_lower = trimmed.to_lowercase();
            let has_edge_punct = trimmed.chars().any(is_edge_punct);
            let nonspaced = trimmed.chars().any(is_nonspaced_script);
            Some(PreparedFix {
                words,
                heard_lower,
                has_edge_punct,
                nonspaced,
                written: f.written.as_str(),
            })
        })
        .collect();

    if prepared.is_empty() {
        return text.to_string();
    }

    // Longest match first: more words first, then more characters.
    prepared.sort_by(|a, b| {
        b.words.len().cmp(&a.words.len()).then_with(|| {
            b.heard_lower
                .chars()
                .count()
                .cmp(&a.heard_lower.chars().count())
        })
    });

    let spaced_fixes: Vec<&PreparedFix<'_>> = prepared.iter().filter(|f| !f.nonspaced).collect();
    let nonspaced_fixes: Vec<&PreparedFix<'_>> = prepared.iter().filter(|f| f.nonspaced).collect();

    let mut result = if spaced_fixes.is_empty() {
        text.to_string()
    } else {
        apply_spaced_fixes(text, &spaced_fixes)
    };

    if !nonspaced_fixes.is_empty() {
        result = apply_nonspaced_fixes(&result, &nonspaced_fixes);
    }

    result
}

fn apply_spaced_fixes(text: &str, fixes: &[&PreparedFix<'_>]) -> String {
    let tokens = tokenize(text);
    if tokens.is_empty() {
        return text.to_string();
    }

    let mut out = String::with_capacity(text.len());
    let mut cursor = 0usize;
    let mut i = 0usize;

    while i < tokens.len() {
        // Copy whitespace before token i.
        out.push_str(&text[cursor..tokens[i].start]);

        let mut matched = false;
        for fix in fixes {
            let k = fix.words.len();
            if i + k > tokens.len() {
                continue;
            }
            if k == 1 {
                let tok = &tokens[i];
                if !tok.core.is_empty() && tok.core_lower == fix.words[0] {
                    out.push_str(tok.lead);
                    out.push_str(fix.written);
                    out.push_str(tok.trail);
                    cursor = tok.end;
                    i += 1;
                    matched = true;
                    break;
                }
                if fix.has_edge_punct && tok.raw_lower == fix.words[0] {
                    out.push_str(fix.written);
                    cursor = tok.end;
                    i += 1;
                    matched = true;
                    break;
                }
            } else {
                // Multi-word match: intermediate tokens must have no separating punctuation or newlines.
                let mut ok = true;
                for m in 0..k {
                    let tok = &tokens[i + m];
                    if tok.core.is_empty() || tok.core_lower != fix.words[m] {
                        ok = false;
                        break;
                    }
                    if m + 1 < k {
                        let next = &tokens[i + m + 1];
                        let between = &text[tok.end..next.start];
                        if !tok.trail.is_empty() || !next.lead.is_empty() || between.contains('\n')
                        {
                            ok = false;
                            break;
                        }
                    }
                }
                if ok {
                    out.push_str(tokens[i].lead);
                    out.push_str(fix.written);
                    out.push_str(tokens[i + k - 1].trail);
                    cursor = tokens[i + k - 1].end;
                    i += k;
                    matched = true;
                    break;
                }
            }
        }

        if !matched {
            out.push_str(tokens[i].raw);
            cursor = tokens[i].end;
            i += 1;
        }
    }

    out.push_str(&text[cursor..]);
    out
}

fn apply_nonspaced_fixes(text: &str, fixes: &[&PreparedFix<'_>]) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while !rest.is_empty() {
        let mut matched = false;
        for fix in fixes {
            let needle_chars = fix.heard_lower.chars().count();
            let prefix_bytes: usize = rest.chars().take(needle_chars).map(char::len_utf8).sum();
            if prefix_bytes > 0 && rest[..prefix_bytes].to_lowercase() == fix.heard_lower {
                out.push_str(fix.written);
                rest = &rest[prefix_bytes..];
                matched = true;
                break;
            }
        }
        if !matched {
            if let Some(c) = rest.chars().next() {
                out.push(c);
                rest = &rest[c.len_utf8()..];
            } else {
                break;
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn w(text: &str, join: bool) -> tinyasr::Word {
        tinyasr::Word {
            text: text.to_string(),
            start: 0.0,
            end: 0.1,
            join,
        }
    }

    #[test]
    fn join_words_honours_join_and_newlines() {
        let words = vec![
            w("Hello,", false),
            w("world.", false),
            w("\n\n", true),
            w("Next", false),
            w("line.", false),
            w("\n", true),
            w("你", false),
            w("好", true),
        ];
        assert_eq!(join_words(&words), "Hello, world.\n\nNext line.\n你好");
    }

    #[test]
    fn fixes_whole_word_case_insensitive_and_keeps_punctuation() {
        let fixes = vec![
            Fix {
                heard: "tiny whisper".into(),
                written: "TinyWispr".into(),
            },
            Fix {
                heard: "whisper".into(),
                written: "Wispr".into(),
            },
            Fix {
                heard: "cat".into(),
                written: "dog".into(),
            },
        ];
        // Longest match first ("tiny whisper" beats "whisper"), keeps quotes and punctuation.
        assert_eq!(
            apply_fixes(
                "Use \"TINY WHISPER\"! Not a whisper, nor a category of cat.",
                &fixes
            ),
            "Use \"TinyWispr\"! Not a Wispr, nor a category of dog."
        );
    }

    #[test]
    fn fixes_work_across_scripts_including_combining_marks_and_cjk() {
        let fixes = vec![
            Fix {
                heard: "привет мир".into(),
                written: "Привет, мир".into(),
            },
            Fix {
                heard: "বাংলা".into(),
                written: "বাংলাদেশ".into(),
            },
            Fix {
                heard: "小明".into(),
                written: "大明".into(),
            },
        ];
        assert_eq!(
            apply_fixes("«ПРИВЕТ МИР»! আমি বাংলা বলি। 我是小明。", &fixes),
            "«Привет, мир»! আমি বাংলাদেশ বলি। 我是大明。"
        );
    }

    #[test]
    fn fixes_do_not_match_across_punctuation_or_newlines() {
        let fixes = vec![Fix {
            heard: "foo bar".into(),
            written: "FOOBAR".into(),
        }];
        assert_eq!(apply_fixes("foo, bar", &fixes), "foo, bar");
        assert_eq!(apply_fixes("foo\nbar", &fixes), "foo\nbar");
        assert_eq!(apply_fixes("foo   bar.", &fixes), "FOOBAR.");
    }

    #[test]
    fn needs_space_before_checks_alphanumeric_start() {
        assert!(needs_space_before("Hello"));
        assert!(needs_space_before("42"));
        assert!(needs_space_before("বাংলা"));
        assert!(!needs_space_before(", and then"));
        assert!(!needs_space_before(". Next"));
        assert!(!needs_space_before(""));
        assert_eq!(prepend_space_if_needed("world", true), " world");
        assert_eq!(prepend_space_if_needed("world", false), "world");
        assert_eq!(prepend_space_if_needed(", world", true), ", world");
    }
}
