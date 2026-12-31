use crate::{controls::*, draw::Rect, model::*};
use Action::*;
use Kind::{Bar, Button, Entry, Error, Keys, Link, Note, Switch, Text, Title, Value, Wave};
use std::{
    collections::HashMap,
    time::{SystemTime, UNIX_EPOCH},
};
use tinywispr_core::control::{MAX_FIXES, MAX_NAMES, MAX_WORD_CHARS};
#[derive(Default)]
pub struct View {
    pub page: Page,
    pub state: AppStateDto,
    pub input: Interaction,
    pub copied: Option<u64>,
    pub error: String,
    pub history: Vec<EntryDto>,
    pub query: String,
    pub find: String,
    pub confirm: bool,
    pub scroll: f32,
    pub menu: Option<Setting>,
    pub capture: bool,
    pub downloads: HashMap<String, DownloadEventDto>,
    pub draft: Option<Draft>,
    pub serial: u64,
}
#[derive(Clone, Debug, PartialEq)]
pub enum Word {
    Name(String),
    Fix(Fix),
}
pub enum Mutation {
    Word(Draft),
    Remove(Word),
    Setting(Setting, usize),
    Mic(String),
    Language(String, bool),
}
impl Mutation {
    /// Apply only the requested edit to a fresh snapshot. A CLI change can reorder the lists.
    pub fn apply(self, mut s: SettingsDto) -> Result<SettingsDto, String> {
        match self {
            Self::Word(mut d) => {
                if let Some(original) = d.original.take() {
                    d.editing = Some(
                        match original {
                            Word::Name(t) => {
                                s.inner.names.iter().position(|x| x == &t).map(ChangeName)
                            }
                            Word::Fix(f) => {
                                s.inner.fixes.iter().position(|x| x == &f).map(ChangeFix)
                            }
                        }
                        .ok_or("That word has changed. Please open it again.")?,
                    );
                }
                d.apply(&mut s.inner)?
            }
            Self::Remove(Word::Name(t)) => s.inner.names.retain(|x| x != &t),
            Self::Remove(Word::Fix(f)) => {
                if let Some(i) = s.inner.fixes.iter().position(|x| x == &f) {
                    s.inner.fixes.remove(i);
                }
            }
            Self::Setting(k, i) => change(&mut s, k, i, &[]),
            Self::Mic(t) => s.inner.mic = t,
            Self::Language(code, enable) => {
                let on = &mut s.inner.langs_on;
                if enable {
                    if !on.contains(&code) {
                        on.push(code)
                    }
                } else {
                    on.retain(|x| x != &code);
                    if on.is_empty() {
                        return Err("At least one language must stay on.".into());
                    }
                }
            }
        }
        Ok(s)
    }
}
#[derive(Clone, Default)]
pub struct Draft {
    pub written: String,
    pub heard: String,
    pub editing: Option<Action>,
    pub original: Option<Word>,
}
impl Draft {
    pub fn apply(&self, s: &mut Settings) -> Result<(), String> {
        let written = self.written.trim();
        let heard = self.heard.trim();
        if written.is_empty() && heard.is_empty() {
            return Err("Enter a name or a word you heard.".into());
        }
        if [written, heard]
            .iter()
            .any(|a| a.chars().count() > MAX_WORD_CHARS)
        {
            return Err(format!("Use at most {MAX_WORD_CHARS} characters per word."));
        }
        match self.editing {
            Some(ChangeFix(i)) if i < s.fixes.len() => {
                s.fixes.remove(i);
            }
            Some(ChangeName(i)) if i < s.names.len() => {
                s.names.remove(i);
            }
            _ => {}
        }
        if heard.is_empty() {
            if !s.names.iter().any(|a| a == written) {
                if s.names.len() >= MAX_NAMES {
                    return Err(format!("You can save at most {MAX_NAMES} names."));
                }
                s.names.push(written.into())
            }
        } else {
            if s.fixes.len() >= MAX_FIXES {
                return Err(format!("You can save at most {MAX_FIXES} word fixes."));
            }
            let fix = Fix {
                heard: heard.into(),
                written: written.into(),
            };
            if let Some(ChangeFix(i)) = self.editing {
                s.fixes.insert(i.min(s.fixes.len()), fix)
            } else {
                s.fixes.push(fix)
            }
        }
        Ok(())
    }
}
pub fn options(k: Setting, s: &AppStateDto) -> Vec<String> {
    use Setting::*;
    match k {
        Mic => {
            return std::iter::once("Windows default".into())
                .chain(s.mics.iter().cloned())
                .collect();
        }
        Mode => vec!["Hold or tap", "Hold only", "Tap only"],
        Keep => vec!["Never", "Last 10", "Last 50"],
        Days => vec!["Never", "After 7 days", "After 10 days"],
        Theme => vec!["Same as Windows", "Light", "Dark"],
        _ => vec![],
    }
    .into_iter()
    .map(String::from)
    .collect()
}
pub fn change(s: &mut SettingsDto, k: Setting, i: usize, mics: &[String]) {
    let a = &mut s.inner;
    match k {
        Setting::Preview => a.preview = !a.preview,
        Setting::Sounds => a.sounds = !a.sounds,
        Setting::Autostart => s.autostart = !s.autostart,
        Setting::Restore => a.restore_clipboard = !a.restore_clipboard,
        Setting::Mic => {
            a.mic = i
                .checked_sub(1)
                .and_then(|i| mics.get(i))
                .cloned()
                .unwrap_or_default()
        }
        Setting::Theme => a.theme = [Theme::System, Theme::Light, Theme::Dark][i.min(2)],
        Setting::Mode => a.mode = [Mode::HoldOrTap, Mode::Hold, Mode::Tap][i.min(2)],
        Setting::Keep => a.keep_recordings = [0, 10, 50][i.min(2)],
        Setting::Days => a.keep_history_days = [0, 7, 10][i.min(2)],
    }
}
impl View {
    pub fn scene(&self) -> Scene {
        let mut u = Scene::default();
        if self.page != Page::Home {
            u.text(Rect(16., 12., 144., 28.), Title, format!("{:?}", self.page));
        }
        match self.page {
            Page::Home => self.home(&mut u),
            Page::History => self.history(&mut u),
            Page::Words => self.words(&mut u),
            Page::Settings => self.settings(&mut u),
            Page::Languages => self.languages(&mut u),
        }
        if !self.error.is_empty() && self.page != Page::Home {
            u.text(Rect(16., 381., 332., 24.), Error, &self.error)
        }
        u.nav(self.page);
        u
    }
    fn end(&self) -> f32 {
        if self.error.is_empty() { 399. } else { 378. }
    }
    fn home(&self, u: &mut Scene) {
        let s = &self.state;
        u.text(Rect(16., 14., 120., 30.), Wave, "");
        u.put(
            Rect(140., 14., 208., 30.),
            Keys,
            "",
            &s.shortcut_label,
            None,
        );
        let main = Rect(16., 54., 332., 24.);
        let note = Rect(16., 80., 245., 24.);
        if let Some(msg) = (!self.error.is_empty())
            .then_some(&self.error)
            .or(s.problem.as_ref())
        {
            let lang =
                msg.to_lowercase().contains("language") || msg.to_lowercase().contains("model");
            u.text(main, Error, msg);
            u.button(
                Rect(252., 80., 96., 24.),
                Button,
                if lang { "Languages" } else { "Settings" },
                Go(if lang {
                    Page::Languages
                } else {
                    Page::Settings
                }),
            );
        } else if s.preparing {
            u.text(main, Text, "Getting ready");
            u.text(note, Note, "Unpacking English speech model…");
            u.text(Rect(16., 109., 332., 3.), Bar(0.35), "");
        } else if s.paused {
            u.text(main, Text, "Voice typing is paused");
            u.text(note, Note, "Resume from the tray icon menu.");
        } else if let Some(dl) = self
            .downloads
            .values()
            .find(|d| matches!(d.state, DownloadState::Waiting | DownloadState::Running))
        {
            let name = s
                .langs
                .iter()
                .find(|a| a.pack == dl.pack)
                .map_or("language", |a| &a.name);
            let (t, f) = progress(dl);
            u.text(main, Text, format!("Getting {name}…"));
            u.text(note, Note, t);
            u.text(Rect(16., 108., 332., 3.), Bar(f), "");
            u.button(
                Rect(254., 80., 94., 24.),
                Button,
                "Languages",
                Go(Page::Languages),
            );
        } else if let Some(e) = s.recent.first() {
            let (title, sub) = self.entry(e);
            u.text(main, Text, title);
            u.text(note, Note, sub);
            if e.state == EntryState::Ok {
                u.button(
                    Rect(296., 80., 52., 24.),
                    Button,
                    if self.copied == Some(e.id) {
                        "Copied"
                    } else {
                        "Copy"
                    },
                    Copy(e.id),
                );
            } else if e.has_audio {
                u.button(Rect(272., 80., 76., 24.), Button, "Try again", Retry(e.id))
                    .disabled = e.retrying;
            }
        } else {
            let (verb, help) = match s.settings.inner.mode {
                Mode::Tap => ("Tap", "Tap again to finish. Esc cancels."),
                Mode::Hold => ("Hold", "Release to finish. Esc cancels."),
                Mode::HoldOrTap => ("Hold", "Tap to go hands-free. Esc cancels."),
            };
            u.text(main, Text, format!("{verb} {} and speak", s.shortcut_label));
            u.text(Rect(16., 80., 332., 24.), Note, help);
        }
    }
    fn entry(&self, e: &EntryDto) -> (String, String) {
        if e.state == EntryState::Ok {
            let mut sub = if self.copied == Some(e.id) {
                "Copied".into()
            } else {
                relative(e.at)
            };
            if !e.lang_name.is_empty() && e.lang != "en" {
                sub.push_str(" · ");
                sub.push_str(&e.lang_name)
            }
            (e.text.replace(['\n', '\r'], " "), sub)
        } else {
            let n = e.secs.round() as u32;
            let t = if e.state == EntryState::Recovered {
                "Recovered recording"
            } else {
                "Recording kept"
            };
            (
                format!("{t}, {}:{:02}", n / 60, n % 60),
                if e.retrying {
                    "Trying again…"
                } else if e.has_audio {
                    "Could not be written out. Try again"
                } else {
                    "Could not be written out."
                }
                .into(),
            )
        }
    }
    fn history(&self, u: &mut Scene) {
        if self.confirm {
            u.text(Rect(174., 12., 78., 28.), Note, "Clear all?");
            u.button(Rect(254., 12., 44., 28.), Link, "Yes", Yes);
            u.button(Rect(302., 12., 46., 28.), Link, "No", No);
        } else if !self.history.is_empty() || !self.query.is_empty() {
            u.button(Rect(296., 12., 52., 28.), Link, "Clear", Clear);
        }
        u.put(
            Rect(16., 48., 332., 32.),
            Kind::Edit,
            "Search history",
            &self.query,
            Some(Action::Edit(Field::Search)),
        );
        if self.history.is_empty() {
            u.text(
                Rect(16., 96., 332., 24.),
                Note,
                if self.query.is_empty() {
                    "No dictations yet."
                } else {
                    "No matches."
                },
            )
        }
        for (i, y) in u.rows(88., self.end(), self.history.len(), 54., self.scroll) {
            let e = &self.history[i];
            let (t, sub) = self.entry(e);
            let ok = e.state == EntryState::Ok;
            u.put(
                Rect(16., y, 298., 52.),
                Entry,
                t,
                sub,
                Some(if ok { Copy(e.id) } else { Retry(e.id) }),
            )
            .disabled = !ok && (!e.has_audio || e.retrying);
            u.button(
                Rect(318., y + 11., 30., 30.),
                Kind::Delete,
                "Delete entry",
                Action::Delete(e.id),
            );
            if i + 1 < self.history.len() {
                u.rule(y + 53.)
            }
        }
        u.finish(self.end());
    }
    fn words(&self, u: &mut Scene) {
        let s = &self.state.settings.inner;
        if let Some(form) = &self.draft {
            u.text(Rect(16., 58., 332., 24.), Text, "Name or written spelling");
            u.put(
                Rect(16., 88., 332., 34.),
                Kind::Edit,
                "Written",
                &form.written,
                Some(Action::Edit(Field::Written)),
            );
            u.text(Rect(16., 136., 332., 24.), Text, "Heard as");
            u.put(
                Rect(16., 166., 332., 34.),
                Kind::Edit,
                "Optional",
                &form.heard,
                Some(Action::Edit(Field::Heard)),
            );
            u.text(
                Rect(16., 210., 332., 24.),
                Note,
                "Leave “Heard as” empty to save just a name.",
            );
            u.button(Rect(16., 254., 72., 32.), Button, "Save", Save);
            u.button(Rect(96., 254., 72., 32.), Link, "Cancel", Cancel);
            return;
        }
        let n = s.names.len() + s.fixes.len();
        if n == 0 {
            u.text(
                Rect(16., 58., 332., 24.),
                Note,
                "Add names and words that are often misheard.",
            )
        }
        for (i, y) in u.rows(48., 320., n, 41., self.scroll) {
            let (t, v, a, rm) = if let Some(name) = s.names.get(i) {
                (name.as_str(), "Name".into(), ChangeName(i), RemoveName(i))
            } else {
                let j = i - s.names.len();
                let f = &s.fixes[j];
                (
                    if f.written.is_empty() {
                        "Remove word"
                    } else {
                        &f.written
                    },
                    format!("heard as {}", f.heard),
                    ChangeFix(j),
                    RemoveFix(j),
                )
            };
            u.put(Rect(16., y, 297., 40.), Value, t, v, Some(a));
            u.button(Rect(318., y + 5., 30., 30.), Kind::Delete, "Remove", rm);
            if i + 1 < n {
                u.rule(y + 40.)
            }
        }
        u.finish(320.);
        let y = (54. + n as f32 * 41.).clamp(102., 332.);
        u.button(Rect(16., y, 104., 32.), Button, "Add a word", Add);
        if s.names.len() >= 180 || s.fixes.len() >= 1800 {
            let msg = if s.names.len() >= 180 {
                format!("{} names left.", MAX_NAMES.saturating_sub(s.names.len()))
            } else {
                format!(
                    "{} word fixes left.",
                    MAX_FIXES.saturating_sub(s.fixes.len())
                )
            };
            u.text(Rect(134., y, 214., 32.), Note, msg);
        }
    }
    fn settings(&self, u: &mut Scene) {
        let a = &self.state;
        let s = &a.settings.inner;
        if let Some(k) = self.menu
            && options(k, a).len() > 8
        {
            let choices = options(k, a);
            u.button(Rect(278., 12., 70., 28.), Link, "Back", Cancel);
            for (i, y) in u.rows(50., self.end(), choices.len(), 40., self.scroll) {
                u.button(Rect(16., y, 332., 38.), Text, &choices[i], Choose(k, i));
                u.rule(y + 39.)
            }
            u.finish(self.end());
            return;
        }
        let names = a
            .langs
            .iter()
            .filter(|l| l.on)
            .map(|l| l.name.as_str())
            .collect::<Vec<_>>()
            .join(", ");
        let start = if self.capture {
            u.text(
                Rect(16., 44., 332., 24.),
                Note,
                "Press keys to set the shortcut. Esc cancels.",
            );
            72.
        } else {
            46.
        };
        for (i, y) in u.rows(start, self.end(), 14, 40., self.scroll) {
            let r = Rect(16., y, 332., 39.);
            let value = |u: &mut Scene, t: &str, k, idx: usize| {
                let v = options(k, a);
                u.put(r, Value, t, &v[idx], Some(Set(k)));
            };
            match i {
                0 => {
                    let reset = a.shortcut_label != "Ctrl + Space" && !self.capture;
                    u.put(
                        Rect(16., y, if reset { 276. } else { 332. }, 39.),
                        Keys,
                        "Shortcut",
                        if self.capture {
                            "Press keys"
                        } else {
                            &a.shortcut_label
                        },
                        Some(Capture),
                    );
                    if reset {
                        u.button(Rect(296., y, 52., 39.), Link, "Reset", Reset);
                    }
                }
                1 => {
                    u.put(
                        r,
                        Value,
                        "Microphone",
                        if s.mic.is_empty() { "Default" } else { &s.mic },
                        Some(Set(Setting::Mic)),
                    );
                }
                2 => {
                    u.put(r, Value, "Languages", &names, Some(Go(Page::Languages)));
                }
                3 | 4 | 7 | 8 => {
                    let (t, on, k) = match i {
                        3 => ("Words at the cursor", s.preview, Setting::Preview),
                        4 => (
                            "Start with Windows",
                            a.settings.autostart,
                            Setting::Autostart,
                        ),
                        7 => ("Sounds", s.sounds, Setting::Sounds),
                        _ => (
                            "Put my clipboard back after pasting",
                            s.restore_clipboard,
                            Setting::Restore,
                        ),
                    };
                    u.button(r, Switch(on), t, Set(k));
                }
                5 => value(u, "Theme", Setting::Theme, s.theme as usize),
                6 => value(u, "How it works", Setting::Mode, s.mode as usize),
                9 => value(
                    u,
                    "Keep recordings",
                    Setting::Keep,
                    match s.keep_recordings {
                        10 => 1,
                        50 => 2,
                        _ => 0,
                    },
                ),
                10 => value(
                    u,
                    "Delete old history",
                    Setting::Days,
                    match s.keep_history_days {
                        7 => 1,
                        10 => 2,
                        _ => 0,
                    },
                ),
                11 => u.text(r, Note, "Older dictations are deleted right away."),
                12 => u.text(r, Note, "Words at the cursor uses more battery."),
                _ => u.text(
                    r,
                    Note,
                    format!("Everything stays on this PC. Version {}", a.version),
                ),
            }
            if i < 10 {
                u.rule(y + 39.)
            }
        }
        u.finish(self.end());
        if let Some(k) = self.menu {
            let labels = options(k, a);
            let height = 12. + labels.len() as f32 * 34.;
            let row_y = u
                .items
                .iter()
                .find(|w| w.action == Some(Set(k)))
                .map_or(46., |w| w.r.1);
            let y = if row_y + 40. + height < 400. {
                row_y + 40.
            } else {
                (row_y - height).max(44.)
            };
            let x = if k == Setting::Mic { 24. } else { 148. };
            for item in &mut u.items {
                item.action = None;
            }
            u.menu = u.items.len();
            u.up = y < row_y;
            u.button(
                Rect(x, y, 348. - x, height),
                Kind::Dropdown,
                "Close choices",
                Cancel,
            );
            for (i, label) in labels.iter().enumerate() {
                u.button(
                    Rect(x + 13., y + 6. + 34. * i as f32, 322. - x, 34.),
                    Text,
                    label,
                    Choose(k, i),
                );
            }
        }
    }
    fn languages(&self, u: &mut Scene) {
        u.button(
            Rect(272., 12., 76., 28.),
            Link,
            "Settings",
            Go(Page::Settings),
        );
        u.put(
            Rect(16., 48., 332., 32.),
            Kind::Edit,
            "Find a language",
            &self.find,
            Some(Action::Edit(Field::Find)),
        );
        let a = &self.state;
        let q = self.find.trim().to_lowercase();
        let mut list: Vec<_> = a
            .langs
            .iter()
            .enumerate()
            .filter(|(_, l)| {
                [&l.name, &l.native, &l.code]
                    .iter()
                    .any(|t| t.to_lowercase().contains(&q))
            })
            .collect();
        list.sort_by_key(|(_, l)| {
            (
                !l.on,
                a.suggested
                    .iter()
                    .position(|c| *c == l.code)
                    .unwrap_or(usize::MAX),
                l.name.as_str(),
            )
        });
        let enabled = a.langs.iter().filter(|l| l.on).count();
        let mut rows = Vec::new();
        for on in [true, false] {
            let mut heading = true;
            for &(idx, l) in list.iter().filter(|(_, l)| l.on == on) {
                if heading {
                    rows.push(Err(if on {
                        "Your languages"
                    } else {
                        "Add a language"
                    }));
                    heading = false;
                }
                rows.push(Ok((idx, l)));
            }
        }
        if rows.is_empty() {
            u.text(Rect(16., 96., 332., 24.), Note, "No matches.")
        }
        for (j, y) in u.rows(84., self.end(), rows.len(), 52.5, self.scroll) {
            let (i, l) = match rows[j] {
                Ok(v) => v,
                Err(title) => {
                    u.text(Rect(16., y + 6., 332., 38.), Kind::Section, title);
                    continue;
                }
            };
            let info = Rect(16., y, 212., 48.);
            let btn = Rect(238., y + 10., 110., 30.);
            let native = if l.code == "en" {
                "Included"
            } else {
                &l.native
            };
            if l.installed {
                u.put(
                    Rect(16., y, 150., 48.),
                    Entry,
                    &l.name,
                    if l.on { native } else { "No download needed" },
                    None,
                );
                u.button(Rect(306., y, 42., 48.), Switch(l.on), "", Language(i))
                    .disabled = l.on && enabled <= 1;
                if l.pack != "en-ru-uk"
                    && !a
                        .langs
                        .iter()
                        .any(|a| a.on && (a.pack == l.pack || l.pack_langs.contains(&a.code)))
                    && !rows[..j]
                        .iter()
                        .any(|r| r.is_ok_and(|(_, a)| a.pack == l.pack))
                {
                    u.button(
                        Rect(166., y + 10., 136., 30.),
                        Link,
                        format!("Remove, {} MB", l.mb),
                        Remove(i),
                    );
                }
            } else if let Some(dl) = self.downloads.get(&l.pack) {
                if dl.state == DownloadState::Failed {
                    u.put(
                        info,
                        Entry,
                        &l.name,
                        dl.message.as_deref().unwrap_or("Download failed."),
                        None,
                    );
                    u.button(btn, Button, "Try again", Get(i));
                } else {
                    let (t, f) = progress(dl);
                    u.put(info, Entry, &l.name, t, None);
                    u.text(Rect(16., y + 46., 194., 3.), Bar(f), "");
                    u.button(btn, Link, "Cancel", Stop(i));
                }
            } else {
                u.put(info, Entry, &l.name, native, None);
                u.button(btn, Button, format!("Get, {} MB", l.mb), Get(i));
            }
            if rows.get(j + 1).is_some_and(|a| a.is_ok()) {
                u.rule(y + 51.)
            }
        }
        u.finish(self.end())
    }
}
fn progress(d: &DownloadEventDto) -> (String, f32) {
    if d.total == 0 || d.state == DownloadState::Waiting {
        return ("Waiting…".into(), 0.35);
    }
    let unit = if d.total > 10000 { 1e6 } else { 1. };
    (
        format!(
            "{:.0} of {:.0} MB",
            d.done as f64 / unit,
            (d.total as f64 / unit).max(1.)
        ),
        (d.done as f32 / d.total as f32).min(1.),
    )
}
fn relative(at: u64) -> String {
    let n = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64;
    match n.saturating_sub(at) / 60000 {
        0 => "Just now".into(),
        m @ 1..60 => format!("{m} min ago"),
        m @ 60..1440 => format!("{} hr ago", m / 60),
        1440..2880 => "Yesterday".into(),
        m => format!("{} days ago", m / 1440),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn settings_edits_keep_concurrent_cli_words() {
        let mut a = AppStateDto::default();
        a.settings.inner.names.push("Original".into());
        let edit = Mutation::Word(Draft {
            written: "Typed".into(),
            ..Default::default()
        });
        let remove = Mutation::Remove(Word::Name("Original".into()));
        let switch = Mutation::Setting(Setting::Preview, 0);
        a.settings.inner.names.insert(0, "From CLI".into());
        a.settings.inner.fixes.push(Fix {
            heard: "sea".into(),
            written: "C".into(),
        });
        a.settings = edit.apply(a.settings.clone()).unwrap();
        a.settings = remove.apply(a.settings.clone()).unwrap();
        a.settings = switch.apply(a.settings.clone()).unwrap();
        assert_eq!(a.settings.inner.names, ["From CLI", "Typed"]);
        assert!(!a.settings.inner.preview);
        assert_eq!(a.settings.inner.fixes.len(), 1);
    }
    #[test]
    fn word_limits_and_edits() {
        let mut s = Settings {
            names: (0..200).map(|i| i.to_string()).collect(),
            ..Default::default()
        };
        let mut d = Draft {
            written: "New".into(),
            ..Default::default()
        };
        assert!(d.apply(&mut s).is_err());
        d.editing = Some(ChangeName(3));
        d.apply(&mut s).unwrap();
        assert_eq!(s.names.len(), 200);
        d.editing = None;
        d.heard = "Nue".into();
        s.fixes.resize(2000, Fix::default());
        assert!(d.apply(&mut s).is_err());
        d.editing = Some(ChangeFix(1999));
        d.apply(&mut s).unwrap();
        assert_eq!(s.fixes[1999].written, "New");
        d.heard = "字".repeat(121);
        assert!(d.apply(&mut s).is_err());
    }
    #[test]
    fn only_visible_rows_are_drawn() {
        let mut v = View {
            page: Page::History,
            history: (0..1000)
                .map(|id| EntryDto {
                    id,
                    ..Default::default()
                })
                .collect(),
            ..Default::default()
        };
        let u = v.scene();
        assert!(u.items.len() < 30);
        assert_eq!(u.hit(40., 100.), Some(Copy(0)));
        v.scroll = f32::MAX;
        let u = v.scene();
        assert_eq!(u.hit(40., 380.), Some(Copy(999)));
        assert_eq!(u.hit(28., 65.), Some(Action::Edit(Field::Search)));
    }
    #[test]
    fn languages_split_on_enabled_state_and_keep_included_pack() {
        let mut v = View {
            page: Page::Languages,
            ..Default::default()
        };
        for (name, on) in [("English", true), ("Russian", false), ("Ukrainian", false)] {
            v.state.langs.push(LangDto {
                name: name.into(),
                code: name[..2].to_lowercase(),
                pack: "en-ru-uk".into(),
                installed: true,
                on,
                ..Default::default()
            });
        }
        let u = v.scene();
        let split = u
            .items
            .iter()
            .position(|w| w.name == "Add a language")
            .unwrap();
        assert!(u.items[..split].iter().any(|w| w.name == "English"));
        for name in ["Russian", "Ukrainian"] {
            assert!(
                u.items[split..]
                    .iter()
                    .any(|w| w.name == name && w.value == "No download needed")
            )
        }
        assert!(!u.items.iter().any(|w| matches!(w.action, Some(Remove(_)))));
    }
    #[test]
    fn language_and_retention_safeguards() {
        let mut v = View {
            page: Page::Languages,
            ..Default::default()
        };
        v.state.langs.push(LangDto {
            on: true,
            installed: true,
            ..Default::default()
        });
        assert!(
            v.scene()
                .items
                .iter()
                .any(|w| w.action == Some(Language(0)) && w.disabled)
        );
        for (idx, days) in [0, 7, 10].into_iter().enumerate() {
            change(&mut v.state.settings, Setting::Days, idx, &[]);
            assert_eq!(v.state.settings.inner.keep_history_days, days)
        }
    }
    #[test]
    fn download_display() {
        let mut dl = DownloadEventDto::default();
        assert_eq!(progress(&dl).0, "Waiting…");
        dl.total = 35000000;
        dl.done = 14000000;
        assert_eq!(progress(&dl), ("14 of 35 MB".into(), 0.4));
    }
}
