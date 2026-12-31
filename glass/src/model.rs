//! What the window shows. Settings and the other shared types are core's own.

pub use tinywispr_core::{
    flow::{Mode, Page, TrayState},
    history::EntryState,
    packs::DownloadState,
    settings::{Settings, Shortcut, Theme},
    text::Fix,
};

#[derive(Clone, Debug, Default, PartialEq)]
pub struct SettingsDto {
    pub inner: Settings,
    pub autostart: bool,
}
#[derive(Clone, Debug, Default, PartialEq)]
pub struct LangDto {
    pub code: String,
    pub name: String,
    pub native: String,
    pub pack: String,
    pub mb: u32,
    pub installed: bool,
    pub on: bool,
    pub pack_langs: Vec<String>,
}
#[derive(Clone, Debug, Default, PartialEq)]
pub struct EntryDto {
    pub id: u64,
    pub at: u64,
    pub text: String,
    pub lang: String,
    pub lang_name: String,
    pub secs: f32,
    pub has_audio: bool,
    pub retrying: bool,
    pub state: EntryState,
}
#[derive(Clone, Debug, Default, PartialEq)]
pub struct AppStateDto {
    pub version: String,
    pub settings: SettingsDto,
    pub paused: bool,
    pub mics: Vec<String>,
    pub langs: Vec<LangDto>,
    pub recent: Vec<EntryDto>,
    pub suggested: Vec<String>,
    pub problem: Option<String>,
    pub shortcut_label: String,
    pub preparing: bool,
}
#[derive(Clone, Debug, Default, PartialEq)]
pub struct CaptionEventDto {
    pub kind: String,
    pub hands_free: bool,
    pub settled: String,
    pub tail: String,
    pub text: String,
    pub lang: Option<String>,
    pub key: u64,
}
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ShortcutEventDto {
    pub label: String,
    pub ok: bool,
    pub ended: bool,
    pub message: String,
}
#[derive(Clone, Debug, Default, PartialEq)]
pub struct DownloadEventDto {
    pub pack: String,
    pub done: u64,
    pub total: u64,
    pub state: DownloadState,
    pub message: Option<String>,
}
