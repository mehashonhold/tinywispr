#![windows_subsystem = "windows"]
use std::{
    sync::{Arc, Mutex},
    thread,
    time::{Duration, SystemTime, UNIX_EPOCH},
};
use tinywispr_glass::{model::*, *};
struct Demo(Mutex<AppStateDto>, std::sync::OnceLock<UiHandle>);
impl Backend for Demo {
    fn get_state(&self) -> Reply<AppStateDto> {
        Ok(self.0.lock().unwrap_or_else(|e| e.into_inner()).clone())
    }
    fn change_settings(&self, edit: Edit) -> Reply<AppStateDto> {
        let mut a = self.0.lock().unwrap_or_else(|e| e.into_inner());
        a.settings = edit(a.settings.clone())?;
        let on = a.settings.inner.langs_on.clone();
        for l in &mut a.langs {
            l.on = on.contains(&l.code);
        }
        Ok(a.clone())
    }
    fn history(&self, q: String, offset: usize, limit: usize) -> Reply<Vec<EntryDto>> {
        Ok(self
            .get_state()?
            .recent
            .into_iter()
            .filter(|e| e.text.to_lowercase().contains(&q.to_lowercase()))
            .skip(offset)
            .take(limit)
            .collect())
    }
    fn copy_entry(&self, _: u64) -> Reply {
        Ok(())
    }
    fn delete_entry(&self, id: u64) -> Reply {
        self.0
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .recent
            .retain(|e| e.id != id);
        Ok(())
    }
    fn retry_entry(&self, id: u64) -> Reply {
        if let Some(e) = self
            .0
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .recent
            .iter_mut()
            .find(|e| e.id == id)
        {
            e.state = EntryState::Ok;
            e.text = "Recovered words".into()
        }
        Ok(())
    }
    fn clear_history(&self) -> Reply {
        self.0
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .recent
            .clear();
        Ok(())
    }
    fn get_language(&self, code: String) -> Reply {
        let mut a = self.0.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(l) = a.langs.iter_mut().find(|l| l.code == code) {
            l.installed = true;
            l.on = true;
            a.settings.inner.langs_on.push(code);
        }
        Ok(())
    }
    fn cancel_download(&self, pack: String) -> Reply {
        if let Some(ui) = self.1.get() {
            ui.set_download(DownloadEventDto {
                pack,
                state: DownloadState::Cancelled,
                ..Default::default()
            })
        }
        Ok(())
    }
    fn remove_pack(&self, pack: String) -> Reply {
        for l in &mut self.0.lock().unwrap_or_else(|e| e.into_inner()).langs {
            if l.pack == pack {
                l.installed = false
            }
        }
        Ok(())
    }
    fn capture_shortcut(&self, _: bool) -> Reply {
        Ok(())
    }
    fn reset_shortcut(&self) -> Reply<AppStateDto> {
        self.get_state()
    }
    fn hide_tray(&self) -> Reply {
        Ok(())
    }
    fn tray_action(&self, action: TrayAction) -> Reply {
        if let Some(ui) = self.1.get() {
            match action {
                TrayAction::Quit => ui.quit(),
                TrayAction::TogglePause => {
                    let mut a = self.0.lock().unwrap_or_else(|e| e.into_inner());
                    a.paused = !a.paused;
                    ui.set_state(a.clone())
                }
                TrayAction::CopyLast => {}
            }
        }
        Ok(())
    }
}
/// The live words as they come while somebody speaks, for recordings.
fn speak(ui: &UiHandle) {
    let words: Vec<&str> = "Can we move the meeting to Thursday? The report needs one more day, and I want to read it before we talk."
        .split(' ')
        .collect();
    let level = |step: usize| ui.set_level(0.45 + 0.4 * (step as f32 * 1.7).sin());
    let show = |kind: &str, settled: String, tail: String| {
        ui.set_caption(CaptionEventDto {
            kind: kind.into(),
            settled,
            tail,
            ..Default::default()
        })
    };
    show("listening", String::new(), String::new());
    for step in 0..9 {
        level(step);
        thread::sleep(Duration::from_millis(100));
    }
    for n in 1..=words.len() {
        // The last few words can still change.
        let sure = n.saturating_sub(3);
        show("words", words[..sure].join(" "), words[sure..n].join(" "));
        for step in 0..2 {
            level(n * 2 + step);
            thread::sleep(Duration::from_millis(105));
        }
    }
    show("words", words.join(" "), String::new());
    thread::sleep(Duration::from_millis(500));
    show("hidden", String::new(), String::new());
    thread::sleep(Duration::from_millis(1500));
}
fn main() -> windows::core::Result<()> {
    let args: Vec<_> = std::env::args().skip(1).collect();
    let arg = |k: &str| {
        args.windows(2)
            .find(|a| a[0] == k)
            .map(|a| a[1].as_str())
            .unwrap_or("")
    };
    let flag = |k: &str| args.iter().any(|a| a == k);
    let page = match arg("--page") {
        "history" => Page::History,
        "words" => Page::Words,
        "settings" => Page::Settings,
        "languages" => Page::Languages,
        _ => Page::Home,
    };
    let mut a = AppStateDto {
        version: "0.2.0".into(),
        shortcut_label: "Ctrl + Space".into(),
        ..Default::default()
    };
    a.settings.inner.theme = if arg("--theme") == "light" {
        Theme::Light
    } else {
        Theme::Dark
    };
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64;
    for (i, (t, m)) in [
        ("Can we move the meeting to Thursday?", 2),
        ("I looked at the report this morning.", 18),
        ("Remind me to send the invoice.", 60),
        ("The second section needs work.", 180),
        ("Copper Hollow, chapter four.", 1500),
    ]
    .into_iter()
    .enumerate()
    {
        a.recent.push(EntryDto {
            id: i as u64 + 1,
            text: t.into(),
            at: now - m * 60000,
            ..Default::default()
        });
    }
    a.settings.inner.preview = true;
    a.settings.autostart = true;
    a.mics = vec!["Studio microphone".into(), "Headset".into()];
    for (name, heard) in [
        ("Gemini", "Jemini"),
        ("Copper Hollow", "Cooper Hollow"),
        ("Three.js", "Three J's"),
        ("Vercel", "versal"),
        ("FluidSynth", "fluid synth"),
    ] {
        a.settings.inner.fixes.push(Fix {
            heard: heard.into(),
            written: name.into(),
        });
    }
    for (code, name, native, installed) in [
        ("en", "English", "English", true),
        ("ru", "Russian", "Русский", true),
        ("uk", "Ukrainian", "Українська", true),
        ("bn", "Bengali", "বাংলা", true),
        ("ar", "Arabic", "العربية", false),
        ("zh", "Chinese", "中文", false),
        ("fr", "French", "Français", false),
        ("ja", "Japanese", "日本語", false),
        ("de", "German", "Deutsch", false),
    ] {
        a.langs.push(LangDto {
            code: code.into(),
            name: name.into(),
            native: native.into(),
            installed,
            on: code == "en",
            mb: 78,
            pack: if matches!(code, "en" | "ru" | "uk") {
                "en-ru-uk".into()
            } else {
                code.into()
            },
            pack_langs: vec![code.into()],
        });
    }
    if flag("--empty") {
        a.recent.clear()
    }
    if flag("--many") {
        for i in 6..=1000 {
            a.recent.push(EntryDto {
                id: i,
                at: now - i * 60000,
                text: format!("Example number {i}"),
                ..Default::default()
            });
        }
    }
    a.preparing = flag("--preparing");
    if flag("--problem") {
        a.problem = Some("Choose an installed language to continue.".into());
    }
    let tour = flag("--tour");
    let secs = arg("--seconds").parse().unwrap_or(6);
    let caption = arg("--caption").to_string();
    let demo_words = caption == "speak";
    // The point the panel opens at, as if the tray icon were there.
    let anchor = arg("--anchor").split_once(',').and_then(|(x, y)| {
        let (left, top) = (x.parse().ok()?, y.parse().ok()?);
        Some(placement::PhysRect {
            left,
            top,
            right: left + 1,
            bottom: top + 1,
        })
    });
    let initial = a.clone();
    let download = flag("--download");
    let demo = Arc::new(Demo(Mutex::new(a), Default::default()));
    let shared = demo.clone();
    let tray_state = match arg("--tray-state") {
        "paused" => TrayState::Paused,
        "listening" => TrayState::Listening,
        _ => TrayState::Idle,
    };
    let options = Options {
        // Looks for the real text cursor of the program in front. Takes no focus.
        quiet: !flag("--real-cursor"),
        fail_paints: arg("--fail-paints").parse().unwrap_or(0),
        tray: flag("--tray"),
        scale: (!flag("--real-cursor"))
            .then(|| arg("--scale").parse::<f32>().unwrap_or(100.) / 100.),
        solid: flag("--solid"),
        reduce_motion: flag("--still"),
        ready: Box::new(move |ui| {
            let _ = shared.1.set(ui.clone());
            ui.set_state(initial);
            ui.set_tray(tray_state, tray_state == TrayState::Paused, true);
            if download {
                ui.set_download(DownloadEventDto {
                    pack: "ar".into(),
                    done: 32,
                    total: 78,
                    ..Default::default()
                });
            }
            if caption.is_empty() {
                ui.show(anchor, page);
            } else if !demo_words {
                let mut d = CaptionEventDto {
                    kind: caption.clone(),
                    ..Default::default()
                };
                match caption.as_str() {
                    "words" => {
                        d.settled = "can we move the meeting to".into();
                        d.tail = "Thursday".into()
                    }
                    "long" => {
                        d.kind = "words".into();
                        d.settled = "can we move the meeting to Thursday because the report".into();
                        d.tail = "is not ready".into()
                    }
                    "rtl" => {
                        d.kind = "words".into();
                        d.settled = "هل يمكننا نقل الموعد إلى يوم الخميس لأن التقرير".into();
                        d.tail = "غير جاهز بعد".into()
                    }
                    "message" => d.text = "Copied to clipboard".into(),
                    _ => {}
                }
                ui.set_caption(d);
                ui.set_level(0.75);
            }
            thread::spawn(move || {
                if demo_words {
                    speak(&ui);
                    ui.quit();
                    return;
                }
                if tour {
                    for page in [
                        Page::History,
                        Page::Words,
                        Page::Settings,
                        Page::Languages,
                        Page::Home,
                    ] {
                        thread::sleep(Duration::from_millis(850));
                        ui.show(anchor, page);
                    }
                }
                thread::sleep(Duration::from_secs(secs));
                ui.quit();
            });
        }),
    };
    Ui::run(demo, options)
}
