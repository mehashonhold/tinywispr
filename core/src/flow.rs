//! Pure dictation state machine: events in, effects out.
//!
//! No clock, no threads, no OS calls. Wall time arrives in events as `t` (milliseconds).

use std::collections::{HashSet, VecDeque};

use serde::{Deserialize, Serialize};

pub type Id = u64;

/// How the talk shortcut behaves.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Mode {
    #[default]
    HoldOrTap,
    Hold,
    Tap,
}

/// Settings that affect the state machine's decisions.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FlowSettings {
    pub mode: Mode,
    pub lone_modifier: bool,
    pub preview: bool,
}

impl Default for FlowSettings {
    fn default() -> Self {
        Self {
            mode: Mode::HoldOrTap,
            lone_modifier: false,
            preview: false,
        }
    }
}

/// Why text was left on the clipboard instead of pasted directly.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CopyReason {
    FocusMoved,
    Elevated,
    NotRead,
}

/// Result of attempting to deliver dictated text into the target app.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PasteOutcome {
    Landed,
    Copied(CopyReason),
    Busy,
}

/// Short UI feedback sounds.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SoundKind {
    Start,
    Stop,
    Error,
}

/// Tray window pages.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Page {
    #[default]
    Home,
    History,
    Languages,
    Words,
    Settings,
}

/// Visual state of the tray icon.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum TrayState {
    #[default]
    Idle,
    Listening,
    Paused,
}

/// Indicator / caption window content.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Caption {
    Hidden,
    Listening { hands_free: bool },
    Words { settled: String, tail: String },
    Finishing,
    Message { text: String, ms: u32 },
}

/// Inputs to [`Flow::step`].
#[derive(Clone, Debug, PartialEq)]
pub enum Event {
    TalkDown {
        t: u64,
    },
    TalkUp {
        t: u64,
    },
    OtherKey,
    CancelKey,
    /// Screen locked, sleep, or session switch.
    Away,
    MicFailed {
        id: Id,
        message: String,
    },
    MicSilent {
        id: Id,
    },
    MicSound {
        id: Id,
    },
    Partial {
        id: Id,
        settled: String,
        tail: String,
    },
    Final {
        id: Id,
        text: String,
        lang: String,
        audio: Option<String>,
        secs: f32,
    },
    Failed {
        id: Id,
        message: String,
        audio: Option<String>,
        secs: f32,
    },
    Pasted {
        id: Id,
        outcome: PasteOutcome,
    },
    /// Sent every 100 ms while `Ticking(true)` is active.
    Tick {
        t: u64,
    },
    Settings(FlowSettings),
    Paused(bool),
    NoModel(bool),
}

/// Commands produced by [`Flow::step`] for the conductor to execute.
#[derive(Clone, Debug, PartialEq)]
pub enum Effect {
    Begin {
        id: Id,
    },
    EndMic {
        id: Id,
    },
    Abort {
        id: Id,
    },
    Deliver {
        id: Id,
        text: String,
    },
    Remember {
        id: Id,
        text: String,
        lang: String,
        audio: Option<String>,
        secs: f32,
        failed: bool,
    },
    /// The recording of a cancelled dictation that was written out before the cancel arrived.
    DeleteAudio(String),
    Caption(Caption),
    Tray(TrayState),
    Sound(SoundKind),
    OpenTray(Page),
    CancelKeyActive(bool),
    Ticking(bool),
}

const LONE_MOD_DELAY_MS: u64 = 160;
const TAP_WINDOW_MS: u64 = 350;
const MAX_RECORD_MS: u64 = 10 * 60 * 1000;
const HANDS_FREE_IDLE_MS: u64 = 60 * 1000;

const MSG_NOTHING_HEARD_MS: u32 = 1200;
const MSG_ERROR_MS: u32 = 4000;
const MSG_COPIED_MS: u32 = 3500;
const MSG_SILENT_MS: u32 = 3000;

#[derive(Clone, Debug)]
enum Phase {
    Idle,
    Held {
        id: Id,
        since: u64,
        shown: bool,
        last_partial: (String, String),
        mic_silent_shown: bool,
    },
    HandsFree {
        id: Id,
        since: u64,
        last_active: u64,
        last_partial: (String, String),
        mic_silent_shown: bool,
    },
    HandsFreePressed {
        id: Id,
        since: u64,
        last_active: u64,
        last_partial: (String, String),
        mic_silent_shown: bool,
    },
    Finishing,
}

#[derive(Clone, Debug)]
enum FinishedResult {
    Final {
        text: String,
        lang: String,
        audio: Option<String>,
        secs: f32,
    },
    Failed {
        audio: Option<String>,
        secs: f32,
    },
}

#[derive(Clone, Debug)]
struct InFlight {
    id: Id,
    mic_failed: bool,
    result: Option<FinishedResult>,
}

/// Pure dictation state machine.
pub struct Flow {
    next_id: Id,
    now: u64,
    settings: FlowSettings,
    paused: bool,
    no_model: bool,
    phase: Phase,
    in_flight: VecDeque<InFlight>,
    awaiting_paste: HashSet<Id>,
    msg_expires_at: Option<u64>,
    caption: Caption,
    tray: TrayState,
    cancel_active: bool,
    ticking: bool,
}

impl Flow {
    pub fn new(settings: FlowSettings) -> Self {
        Self {
            next_id: 1,
            now: 0,
            settings,
            paused: false,
            no_model: false,
            phase: Phase::Idle,
            in_flight: VecDeque::new(),
            awaiting_paste: HashSet::new(),
            msg_expires_at: None,
            caption: Caption::Hidden,
            tray: TrayState::Idle,
            cancel_active: false,
            ticking: false,
        }
    }

    pub fn is_idle(&self) -> bool {
        matches!(self.phase, Phase::Idle) && self.in_flight.is_empty()
    }

    pub fn is_recording(&self) -> bool {
        self.active_recording_id().is_some()
    }

    pub fn current_caption(&self) -> &Caption {
        &self.caption
    }

    pub fn is_cancel_active(&self) -> bool {
        self.cancel_active
    }

    pub fn is_ticking(&self) -> bool {
        self.ticking
    }

    pub fn is_paused(&self) -> bool {
        self.paused
    }

    fn active_recording_id(&self) -> Option<Id> {
        match self.phase {
            Phase::Held { id, .. }
            | Phase::HandsFree { id, .. }
            | Phase::HandsFreePressed { id, .. } => Some(id),
            Phase::Idle | Phase::Finishing => None,
        }
    }

    fn active_recording_shown(&self) -> bool {
        match self.phase {
            Phase::Held { shown, .. } => shown,
            Phase::HandsFree { .. } | Phase::HandsFreePressed { .. } => true,
            Phase::Idle | Phase::Finishing => false,
        }
    }

    /// Process one event and return all resulting effects in order.
    pub fn step(&mut self, event: Event) -> Vec<Effect> {
        let mut out = Vec::new();

        // Update monotonic time whenever an event carries it.
        match &event {
            Event::TalkDown { t } | Event::TalkUp { t } | Event::Tick { t } if *t >= self.now => {
                self.now = *t;
            }
            _ => {}
        }

        // Too late: the dictation was cancelled, and cancelled audio is not kept.
        if let Event::Final { id, audio, .. } | Event::Failed { id, audio, .. } = &event
            && !self.in_flight.iter().any(|item| item.id == *id)
        {
            out.extend(audio.clone().map(Effect::DeleteAudio));
            return out;
        }

        // Settings, NoModel, and Paused are processed even while paused.
        match event {
            Event::Settings(s) => {
                self.settings = s;
                return out;
            }
            Event::NoModel(v) => {
                self.no_model = v;
                return out;
            }
            Event::Paused(p) => {
                self.handle_paused(p, &mut out);
                return out;
            }
            _ if self.paused => {
                // Rule 12: when paused, everything else is ignored.
                return out;
            }
            _ => {}
        }

        match event {
            Event::TalkDown { t } => self.handle_talk_down(t, &mut out),
            Event::TalkUp { t } => self.handle_talk_up(t, &mut out),
            Event::OtherKey => self.handle_other_key(&mut out),
            Event::CancelKey => self.handle_cancel_key(&mut out),
            Event::Away => self.handle_away(&mut out),
            Event::MicFailed { id, message } => self.handle_mic_failed(id, message, &mut out),
            Event::MicSilent { id } => self.handle_mic_silent(id, &mut out),
            Event::MicSound { id } => self.handle_mic_sound(id, &mut out),
            Event::Partial { id, settled, tail } => {
                self.handle_partial(id, settled, tail, &mut out)
            }
            Event::Final {
                id,
                text,
                lang,
                audio,
                secs,
            } => self.handle_result(
                id,
                FinishedResult::Final {
                    text,
                    lang,
                    audio,
                    secs,
                },
                &mut out,
            ),
            Event::Failed {
                id,
                message: _,
                audio,
                secs,
            } => self.handle_result(id, FinishedResult::Failed { audio, secs }, &mut out),
            Event::Pasted { id, outcome } => self.handle_pasted(id, outcome, &mut out),
            Event::Tick { t } => self.handle_tick(t, &mut out),
            Event::Settings(_) | Event::NoModel(_) | Event::Paused(_) => unreachable!(),
        }

        self.sync_flags(&mut out);
        out
    }

    fn handle_paused(&mut self, p: bool, out: &mut Vec<Effect>) {
        if self.paused == p {
            return;
        }
        self.paused = p;
        if p {
            // Abort any active recording or finishing dictation cleanly so no work leaks.
            if let Some(id) = self.active_recording_id() {
                out.push(Effect::Abort { id });
            }
            while let Some(item) = self.in_flight.pop_front() {
                out.push(Effect::Abort { id: item.id });
            }
            self.awaiting_paste.clear();
            self.phase = Phase::Idle;
            self.msg_expires_at = None;
            self.set_caption(Caption::Hidden, out);
            self.set_tray(TrayState::Paused, out);
            self.sync_flags(out);
        } else {
            self.set_tray(TrayState::Idle, out);
            self.sync_flags(out);
        }
    }

    fn handle_talk_down(&mut self, t: u64, out: &mut Vec<Effect>) {
        match self.phase {
            Phase::Idle | Phase::Finishing => {
                // Rule 11: if no model is installed, open languages page instead of recording.
                if self.no_model {
                    out.push(Effect::OpenTray(Page::Languages));
                    return;
                }
                let id = self.next_id;
                self.next_id += 1;
                self.msg_expires_at = None;
                // Rule 1: Begin immediately so the first word is never lost.
                out.push(Effect::Begin { id });

                let shown = !self.settings.lone_modifier;
                self.phase = Phase::Held {
                    id,
                    since: t,
                    shown,
                    last_partial: (String::new(), String::new()),
                    mic_silent_shown: false,
                };
                if shown {
                    self.set_caption(Caption::Listening { hands_free: false }, out);
                    self.set_tray(TrayState::Listening, out);
                    out.push(Effect::Sound(SoundKind::Start));
                }
            }
            Phase::HandsFree {
                id,
                since,
                last_active,
                ref last_partial,
                mic_silent_shown,
            } => {
                // Rule 4: wait for a clean release before finishing hands-free.
                self.phase = Phase::HandsFreePressed {
                    id,
                    since,
                    last_active,
                    last_partial: last_partial.clone(),
                    mic_silent_shown,
                };
            }
            Phase::Held { .. } | Phase::HandsFreePressed { .. } => {
                // Ignore duplicate press while already held.
            }
        }
    }

    fn handle_talk_up(&mut self, t: u64, out: &mut Vec<Effect>) {
        let phase = std::mem::replace(&mut self.phase, Phase::Idle);
        match phase {
            Phase::Held {
                id,
                since,
                shown,
                last_partial,
                mic_silent_shown,
            } => {
                let held_ms = t.saturating_sub(since);
                // Rule 2: within 350 ms vs after 350 ms.
                if held_ms <= TAP_WINDOW_MS {
                    match self.settings.mode {
                        Mode::HoldOrTap | Mode::Tap => {
                            self.phase = Phase::HandsFree {
                                id,
                                since,
                                last_active: t,
                                last_partial,
                                mic_silent_shown,
                            };
                            if !shown {
                                self.set_tray(TrayState::Listening, out);
                                out.push(Effect::Sound(SoundKind::Start));
                            }
                            if matches!(
                                self.caption,
                                Caption::Hidden
                                    | Caption::Listening { .. }
                                    | Caption::Finishing
                                    | Caption::Message { .. }
                            ) {
                                self.set_caption(Caption::Listening { hands_free: true }, out);
                            }
                        }
                        Mode::Hold => {
                            // Short tap in Hold-only mode cancels silently.
                            out.push(Effect::Abort { id });
                            self.return_to_idle_or_finishing(out);
                        }
                    }
                } else {
                    match self.settings.mode {
                        Mode::HoldOrTap | Mode::Hold => {
                            self.finish_recording(id, false, true, out);
                        }
                        Mode::Tap => {
                            self.phase = Phase::HandsFree {
                                id,
                                since,
                                last_active: t,
                                last_partial,
                                mic_silent_shown,
                            };
                            if !shown {
                                self.set_tray(TrayState::Listening, out);
                                out.push(Effect::Sound(SoundKind::Start));
                            }
                            if matches!(
                                self.caption,
                                Caption::Hidden
                                    | Caption::Listening { .. }
                                    | Caption::Finishing
                                    | Caption::Message { .. }
                            ) {
                                self.set_caption(Caption::Listening { hands_free: true }, out);
                            }
                        }
                    }
                }
            }
            Phase::HandsFreePressed { id, .. } => {
                // Rule 4: clean tap release finishes hands-free recording.
                self.finish_recording(id, false, true, out);
            }
            other => {
                self.phase = other;
            }
        }
    }

    fn handle_other_key(&mut self, out: &mut Vec<Effect>) {
        let phase = std::mem::replace(&mut self.phase, Phase::Idle);
        match phase {
            Phase::Held { id, .. } if self.settings.lone_modifier => {
                // Rule 3: lone modifier + another key was someone else's shortcut; abort silently.
                out.push(Effect::Abort { id });
                self.return_to_idle_or_finishing(out);
            }
            Phase::HandsFreePressed {
                id,
                since,
                last_active,
                last_partial,
                mic_silent_shown,
            } => {
                // Rule 3: another key while tapping to stop returns to hands-free.
                self.phase = Phase::HandsFree {
                    id,
                    since,
                    last_active,
                    last_partial,
                    mic_silent_shown,
                };
            }
            other => {
                self.phase = other;
            }
        }
    }

    fn handle_cancel_key(&mut self, out: &mut Vec<Effect>) {
        let phase = std::mem::replace(&mut self.phase, Phase::Idle);
        match phase {
            Phase::Held { id, .. }
            | Phase::HandsFree { id, .. }
            | Phase::HandsFreePressed { id, .. } => {
                // Rule 5: abort active recording.
                out.push(Effect::Abort { id });
                self.return_to_idle_or_finishing(out);
            }
            Phase::Finishing => {
                // Rule 5: abort all in-flight finishing dictations; late Finals are dropped.
                while let Some(item) = self.in_flight.pop_front() {
                    out.push(Effect::Abort { id: item.id });
                }
                self.phase = Phase::Idle;
                self.msg_expires_at = None;
                self.set_caption(Caption::Hidden, out);
                self.set_tray(TrayState::Idle, out);
            }
            Phase::Idle => {
                self.phase = Phase::Idle;
            }
        }
    }

    fn handle_away(&mut self, out: &mut Vec<Effect>) {
        // Rule 6: Away finishes an active recording normally.
        if let Some(id) = self.active_recording_id() {
            let play_stop = self.active_recording_shown();
            self.finish_recording(id, false, play_stop, out);
        }
    }

    fn handle_mic_failed(&mut self, id: Id, message: String, out: &mut Vec<Effect>) {
        if self.active_recording_id() != Some(id) {
            return;
        }
        // Finish the mic so anything already heard is still transcribed, and show the error.
        self.finish_recording(id, true, false, out);
        out.push(Effect::Sound(SoundKind::Error));
        self.show_message(message, MSG_ERROR_MS, out);
    }

    fn handle_mic_silent(&mut self, id: Id, out: &mut Vec<Effect>) {
        match &mut self.phase {
            Phase::Held {
                id: cur,
                shown,
                mic_silent_shown,
                ..
            } if *cur == id && *shown && !*mic_silent_shown => {
                *mic_silent_shown = true;
                self.set_caption(
                    Caption::Message {
                        text: "No sound from microphone.".to_string(),
                        ms: MSG_SILENT_MS,
                    },
                    out,
                );
            }
            Phase::HandsFree {
                id: cur,
                mic_silent_shown,
                ..
            }
            | Phase::HandsFreePressed {
                id: cur,
                mic_silent_shown,
                ..
            } if *cur == id && !*mic_silent_shown => {
                *mic_silent_shown = true;
                self.set_caption(
                    Caption::Message {
                        text: "No sound from microphone.".to_string(),
                        ms: MSG_SILENT_MS,
                    },
                    out,
                );
            }
            _ => {}
        }
    }

    fn handle_mic_sound(&mut self, id: Id, out: &mut Vec<Effect>) {
        let now = self.now;
        match &mut self.phase {
            Phase::Held {
                id: cur,
                shown,
                mic_silent_shown,
                ..
            } if *cur == id => {
                if *mic_silent_shown && *shown {
                    *mic_silent_shown = false;
                    self.set_caption(Caption::Listening { hands_free: false }, out);
                }
            }
            Phase::HandsFree {
                id: cur,
                last_active,
                mic_silent_shown,
                ..
            }
            | Phase::HandsFreePressed {
                id: cur,
                last_active,
                mic_silent_shown,
                ..
            } if *cur == id => {
                *last_active = now;
                if *mic_silent_shown {
                    *mic_silent_shown = false;
                    self.set_caption(Caption::Listening { hands_free: true }, out);
                }
            }
            _ => {}
        }
    }

    fn handle_partial(&mut self, id: Id, settled: String, tail: String, out: &mut Vec<Effect>) {
        let now = self.now;
        let mut caption_update: Option<Caption> = None;

        match &mut self.phase {
            Phase::Held {
                id: cur,
                shown,
                last_partial,
                mic_silent_shown,
                ..
            } if *cur == id => {
                let changed = last_partial.0 != settled || last_partial.1 != tail;
                if changed {
                    *last_partial = (settled.clone(), tail.clone());
                }
                if *shown {
                    *mic_silent_shown = false;
                    if settled.is_empty() && tail.is_empty() {
                        // Live session dropped (e.g. slow CPU / panic): revert caption to Listening.
                        caption_update = Some(Caption::Listening { hands_free: false });
                    } else if changed {
                        caption_update = Some(Caption::Words { settled, tail });
                    }
                }
            }
            Phase::HandsFree {
                id: cur,
                last_active,
                last_partial,
                mic_silent_shown,
                ..
            }
            | Phase::HandsFreePressed {
                id: cur,
                last_active,
                last_partial,
                mic_silent_shown,
                ..
            } if *cur == id => {
                let changed = last_partial.0 != settled || last_partial.1 != tail;
                if changed {
                    *last_partial = (settled.clone(), tail.clone());
                    if !settled.is_empty() || !tail.is_empty() {
                        *last_active = now;
                    }
                }
                *mic_silent_shown = false;
                if settled.is_empty() && tail.is_empty() {
                    caption_update = Some(Caption::Listening { hands_free: true });
                } else if changed {
                    caption_update = Some(Caption::Words { settled, tail });
                }
            }
            _ => {}
        }

        if let Some(cap) = caption_update {
            self.set_caption(cap, out);
        }
    }

    fn handle_result(&mut self, id: Id, result: FinishedResult, out: &mut Vec<Effect>) {
        // Only accept results for dictations still in_flight; aborted or unknown ids are dropped.
        let Some(slot) = self.in_flight.iter_mut().find(|item| item.id == id) else {
            return;
        };
        slot.result = Some(result);

        // Drain from the front so fast consecutive dictations always deliver in order (Rule 7).
        while self
            .in_flight
            .front()
            .is_some_and(|item| item.result.is_some())
        {
            let Some(item) = self.in_flight.pop_front() else {
                break;
            };
            let Some(res) = item.result else {
                break;
            };
            let recording = self.is_recording();

            match res {
                FinishedResult::Final {
                    text,
                    lang,
                    audio,
                    secs,
                } => {
                    if text.trim().is_empty() {
                        // Rule 8: empty text shows "Nothing heard" for 1.2 s, no history entry.
                        if !recording && !item.mic_failed {
                            self.show_message(
                                "Nothing heard".to_string(),
                                MSG_NOTHING_HEARD_MS,
                                out,
                            );
                        }
                    } else {
                        out.push(Effect::Remember {
                            id: item.id,
                            text: text.clone(),
                            lang,
                            audio,
                            secs,
                            failed: false,
                        });
                        out.push(Effect::Deliver { id: item.id, text });
                        self.awaiting_paste.insert(item.id);
                    }
                }
                FinishedResult::Failed { audio, secs } => {
                    // Rule 9: failed recognition stores recording in History and notifies user.
                    out.push(Effect::Remember {
                        id: item.id,
                        text: String::new(),
                        lang: String::new(),
                        audio,
                        secs,
                        failed: true,
                    });
                    out.push(Effect::Sound(SoundKind::Error));
                    if !recording {
                        self.show_message(
                            "Could not write that. The recording is in History.".to_string(),
                            MSG_ERROR_MS,
                            out,
                        );
                    }
                }
            }
        }

        // If we were in Finishing and nothing remains in-flight, transition to Idle.
        if matches!(self.phase, Phase::Finishing) && self.in_flight.is_empty() {
            self.phase = Phase::Idle;
            if self.msg_expires_at.is_none() {
                self.set_caption(Caption::Hidden, out);
            }
        }
    }

    fn handle_pasted(&mut self, id: Id, outcome: PasteOutcome, out: &mut Vec<Effect>) {
        if !self.awaiting_paste.remove(&id) {
            return;
        }
        // Do not clobber an active recording indicator with a paste notification from an earlier dictation.
        if self.is_recording() {
            return;
        }
        // Rule 10: paste outcomes.
        match outcome {
            PasteOutcome::Landed => {}
            PasteOutcome::Copied(CopyReason::FocusMoved)
            | PasteOutcome::Copied(CopyReason::NotRead) => {
                self.show_message(
                    "Copied. Press Ctrl+V to paste.".to_string(),
                    MSG_COPIED_MS,
                    out,
                );
            }
            PasteOutcome::Copied(CopyReason::Elevated) => {
                self.show_message(
                    "This app runs as administrator. Copied, press Ctrl+V.".to_string(),
                    MSG_ERROR_MS,
                    out,
                );
            }
            PasteOutcome::Busy => {
                out.push(Effect::Sound(SoundKind::Error));
                self.show_message(
                    "The clipboard is busy. The text is in History.".to_string(),
                    MSG_ERROR_MS,
                    out,
                );
            }
        }
    }

    fn handle_tick(&mut self, t: u64, out: &mut Vec<Effect>) {
        // Expire any timed message when not actively recording.
        if let Some(exp) = self.msg_expires_at
            && t >= exp
        {
            self.msg_expires_at = None;
            if matches!(self.phase, Phase::Idle) {
                self.set_caption(Caption::Hidden, out);
            } else if matches!(self.phase, Phase::Finishing) {
                self.set_caption(Caption::Finishing, out);
            }
        }

        match self.phase {
            Phase::Held {
                id,
                since,
                ref mut shown,
                ..
            } => {
                // Rule 1: reveal delayed indicator/sound/tray after 160 ms for lone modifiers.
                if !*shown && t.saturating_sub(since) >= LONE_MOD_DELAY_MS {
                    *shown = true;
                    self.set_caption(Caption::Listening { hands_free: false }, out);
                    self.set_tray(TrayState::Listening, out);
                    out.push(Effect::Sound(SoundKind::Start));
                }
                // Rule 6: 10-minute cap finishes normally.
                if t.saturating_sub(since) >= MAX_RECORD_MS {
                    self.finish_recording(id, false, true, out);
                }
            }
            Phase::HandsFree {
                id,
                since,
                last_active,
                ..
            }
            | Phase::HandsFreePressed {
                id,
                since,
                last_active,
                ..
            } => {
                // Rule 6: 10-minute cap OR 60 s hands-free silence finishes normally.
                if t.saturating_sub(since) >= MAX_RECORD_MS
                    || t.saturating_sub(last_active) >= HANDS_FREE_IDLE_MS
                {
                    self.finish_recording(id, false, true, out);
                }
            }
            Phase::Idle | Phase::Finishing => {}
        }
    }

    fn finish_recording(
        &mut self,
        id: Id,
        mic_failed: bool,
        play_stop: bool,
        out: &mut Vec<Effect>,
    ) {
        out.push(Effect::EndMic { id });
        self.in_flight.push_back(InFlight {
            id,
            mic_failed,
            result: None,
        });
        self.phase = Phase::Finishing;
        self.set_tray(TrayState::Idle, out);
        if play_stop {
            out.push(Effect::Sound(SoundKind::Stop));
        }
        if !mic_failed {
            self.msg_expires_at = None;
            self.set_caption(Caption::Finishing, out);
        }
    }

    fn return_to_idle_or_finishing(&mut self, out: &mut Vec<Effect>) {
        self.set_tray(TrayState::Idle, out);
        if self.in_flight.is_empty() {
            self.phase = Phase::Idle;
            if self.msg_expires_at.is_none() {
                self.set_caption(Caption::Hidden, out);
            }
        } else {
            self.phase = Phase::Finishing;
            if self.msg_expires_at.is_none() {
                self.set_caption(Caption::Finishing, out);
            }
        }
    }

    fn show_message(&mut self, text: String, ms: u32, out: &mut Vec<Effect>) {
        self.msg_expires_at = Some(self.now.saturating_add(ms as u64));
        let cap = Caption::Message { text, ms };
        self.caption = cap.clone();
        out.push(Effect::Caption(cap));
    }

    fn set_caption(&mut self, cap: Caption, out: &mut Vec<Effect>) {
        if self.caption != cap {
            self.caption = cap.clone();
            out.push(Effect::Caption(cap));
        }
    }

    fn set_tray(&mut self, tray: TrayState, out: &mut Vec<Effect>) {
        if self.tray != tray {
            self.tray = tray;
            out.push(Effect::Tray(tray));
        }
    }

    fn sync_flags(&mut self, out: &mut Vec<Effect>) {
        // Cancel key is active only while something visible/finishing can be cancelled.
        let want_cancel =
            !self.paused && (self.active_recording_shown() || !self.in_flight.is_empty());
        if self.cancel_active != want_cancel {
            self.cancel_active = want_cancel;
            out.push(Effect::CancelKeyActive(want_cancel));
        }

        // Tick only while recording or waiting for a timed message to hide.
        let want_ticking = !self.paused && (self.is_recording() || self.msg_expires_at.is_some());
        if self.ticking != want_ticking {
            self.ticking = want_ticking;
            out.push(Effect::Ticking(want_ticking));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    fn run(flow: &mut Flow, events: Vec<Event>) -> Vec<Effect> {
        let mut all = Vec::new();
        for ev in events {
            all.extend(flow.step(ev));
        }
        all
    }

    #[test]
    fn rule1_combo_shows_immediately() {
        let mut f = Flow::new(FlowSettings {
            mode: Mode::HoldOrTap,
            lone_modifier: false,
            preview: false,
        });
        let eff = f.step(Event::TalkDown { t: 100 });
        assert_eq!(
            eff,
            vec![
                Effect::Begin { id: 1 },
                Effect::Caption(Caption::Listening { hands_free: false }),
                Effect::Tray(TrayState::Listening),
                Effect::Sound(SoundKind::Start),
                Effect::CancelKeyActive(true),
                Effect::Ticking(true),
            ]
        );
    }

    #[test]
    fn rule1_and_3_lone_modifier_delays_ui_and_aborts_silently_on_other_key() {
        let mut f = Flow::new(FlowSettings {
            mode: Mode::HoldOrTap,
            lone_modifier: true,
            preview: false,
        });
        // Press Right Ctrl: Begin starts immediately, no UI flash yet.
        let eff = f.step(Event::TalkDown { t: 1000 });
        assert_eq!(eff, vec![Effect::Begin { id: 1 }, Effect::Ticking(true)]);
        assert!(!f.is_cancel_active());

        // Tick at 1100 ms (< 160 ms): still nothing shown.
        assert!(f.step(Event::Tick { t: 1100 }).is_empty());

        // User hits 'C' (Right Ctrl + C): silent abort, no sound, no caption ever shown.
        let eff = f.step(Event::OtherKey);
        assert_eq!(eff, vec![Effect::Abort { id: 1 }, Effect::Ticking(false)]);
        assert!(f.is_idle());
        assert_eq!(f.current_caption(), &Caption::Hidden);

        // Next press held past 160 ms reveals indicator, tray, sound, and cancel key.
        let _ = f.step(Event::TalkDown { t: 2000 });
        let eff = f.step(Event::Tick { t: 2160 });
        assert_eq!(
            eff,
            vec![
                Effect::Caption(Caption::Listening { hands_free: false }),
                Effect::Tray(TrayState::Listening),
                Effect::Sound(SoundKind::Start),
                Effect::CancelKeyActive(true),
            ]
        );
    }

    #[test]
    fn rule2_hold_or_tap_hold_and_tap_modes() {
        // HoldOrTap: <= 350 ms -> hands-free; > 350 ms -> finish.
        let mut f = Flow::new(FlowSettings {
            mode: Mode::HoldOrTap,
            lone_modifier: false,
            preview: false,
        });
        let _ = f.step(Event::TalkDown { t: 0 });
        let eff = f.step(Event::TalkUp { t: 350 });
        assert_eq!(
            eff,
            vec![Effect::Caption(Caption::Listening { hands_free: true })]
        );
        assert!(f.is_recording());

        // HoldOrTap > 350 ms finishes.
        let mut f2 = Flow::new(FlowSettings {
            mode: Mode::HoldOrTap,
            lone_modifier: false,
            preview: false,
        });
        let _ = f2.step(Event::TalkDown { t: 0 });
        let eff = f2.step(Event::TalkUp { t: 351 });
        assert!(eff.contains(&Effect::EndMic { id: 1 }));
        assert!(eff.contains(&Effect::Caption(Caption::Finishing)));
        assert!(eff.contains(&Effect::Sound(SoundKind::Stop)));

        // Hold mode: <= 350 ms cancels; > 350 ms finishes.
        let mut fh = Flow::new(FlowSettings {
            mode: Mode::Hold,
            lone_modifier: false,
            preview: false,
        });
        let _ = fh.step(Event::TalkDown { t: 0 });
        let eff = fh.step(Event::TalkUp { t: 200 });
        assert!(eff.contains(&Effect::Abort { id: 1 }));
        assert!(fh.is_idle());

        let _ = fh.step(Event::TalkDown { t: 1000 });
        let eff = fh.step(Event::TalkUp { t: 1500 });
        assert!(eff.contains(&Effect::EndMic { id: 2 }));

        // Tap mode: both <= 350 ms and > 350 ms go hands-free.
        let mut ft = Flow::new(FlowSettings {
            mode: Mode::Tap,
            lone_modifier: false,
            preview: false,
        });
        let _ = ft.step(Event::TalkDown { t: 0 });
        let eff = ft.step(Event::TalkUp { t: 1000 });
        assert_eq!(
            eff,
            vec![Effect::Caption(Caption::Listening { hands_free: true })]
        );
        assert!(ft.is_recording());
    }

    #[test]
    fn rule3_and_4_hands_free_typing_and_clean_tap_finish() {
        let mut f = Flow::new(FlowSettings {
            mode: Mode::HoldOrTap,
            lone_modifier: true,
            preview: false,
        });
        // Quick tap on lone modifier (< 160 ms) enters hands-free and starts UI/sound.
        let _ = f.step(Event::TalkDown { t: 0 });
        let eff = f.step(Event::TalkUp { t: 80 });
        assert!(eff.contains(&Effect::Tray(TrayState::Listening)));
        assert!(eff.contains(&Effect::Sound(SoundKind::Start)));
        assert!(eff.contains(&Effect::Caption(Caption::Listening { hands_free: true })));

        // Typing other keys in HandsFree is ignored.
        assert!(f.step(Event::OtherKey).is_empty());
        assert!(f.is_recording());

        // Press talk key, then press another key (e.g. Right Ctrl + C): stays in HandsFree on release!
        assert!(f.step(Event::TalkDown { t: 500 }).is_empty());
        assert!(f.step(Event::OtherKey).is_empty());
        assert!(f.step(Event::TalkUp { t: 600 }).is_empty());
        assert!(f.is_recording());

        // Clean tap (TalkDown then TalkUp with no OtherKey) finishes on release!
        assert!(f.step(Event::TalkDown { t: 700 }).is_empty());
        let eff = f.step(Event::TalkUp { t: 780 });
        assert!(eff.contains(&Effect::EndMic { id: 1 }));
        assert!(eff.contains(&Effect::Caption(Caption::Finishing)));
    }

    #[test]
    fn rule5_cancel_recording_and_finishing_drops_late_final() {
        // Cancel while recording.
        let mut f = Flow::new(FlowSettings::default());
        let _ = f.step(Event::TalkDown { t: 0 });
        let eff = f.step(Event::CancelKey);
        assert!(eff.contains(&Effect::Abort { id: 1 }));
        assert!(eff.contains(&Effect::Caption(Caption::Hidden)));
        assert!(eff.contains(&Effect::CancelKeyActive(false)));
        assert!(f.is_idle());

        // Late Final for aborted id 1 is ignored.
        let eff = f.step(Event::Final {
            id: 1,
            text: "ghost".into(),
            lang: "en".into(),
            audio: None,
            secs: 1.0,
        });
        assert!(eff.is_empty());

        // Cancel while finishing.
        let _ = run(
            &mut f,
            vec![Event::TalkDown { t: 100 }, Event::TalkUp { t: 600 }],
        );
        assert!(f.is_cancel_active());
        let eff = f.step(Event::CancelKey);
        assert!(eff.contains(&Effect::Abort { id: 2 }));
        assert!(eff.contains(&Effect::CancelKeyActive(false)));
        assert!(f.is_idle());

        // Late Final for id 2 is dropped.
        assert!(
            f.step(Event::Final {
                id: 2,
                text: "too late".into(),
                lang: "en".into(),
                audio: None,
                secs: 1.0,
            })
            .is_empty()
        );
        assert_eq!(
            f.step(Event::Final {
                id: 2,
                text: "too late".into(),
                lang: "en".into(),
                audio: Some("2.wav".into()),
                secs: 1.0,
            }),
            vec![Effect::DeleteAudio("2.wav".into())]
        );
    }

    #[test]
    fn rule6_away_ten_minute_cap_and_hands_free_silence_timeout() {
        // Away finishes recording normally.
        let mut f = Flow::new(FlowSettings::default());
        let _ = f.step(Event::TalkDown { t: 0 });
        let eff = f.step(Event::Away);
        assert!(eff.contains(&Effect::EndMic { id: 1 }));
        assert!(eff.contains(&Effect::Caption(Caption::Finishing)));

        // 10-minute cap finishes held recording.
        let mut f2 = Flow::new(FlowSettings::default());
        let _ = f2.step(Event::TalkDown { t: 1000 });
        assert!(
            f2.step(Event::Tick {
                t: 1000 + MAX_RECORD_MS - 1
            })
            .is_empty()
        );
        let eff = f2.step(Event::Tick {
            t: 1000 + MAX_RECORD_MS,
        });
        assert!(eff.contains(&Effect::EndMic { id: 1 }));

        // Hands-free 60 s inactivity timeout resets on MicSound and Partial change.
        let mut f3 = Flow::new(FlowSettings::default());
        let _ = run(
            &mut f3,
            vec![Event::TalkDown { t: 0 }, Event::TalkUp { t: 100 }],
        );
        assert!(f3.step(Event::Tick { t: 50_000 }).is_empty());
        // Sound resets inactivity timer to 50_000.
        assert!(f3.step(Event::MicSound { id: 1 }).is_empty());
        assert!(f3.step(Event::Tick { t: 100_000 }).is_empty());
        // Partial change resets inactivity timer to 100_000.
        let eff = f3.step(Event::Partial {
            id: 1,
            settled: "hello".into(),
            tail: String::new(),
        });
        assert_eq!(
            eff,
            vec![Effect::Caption(Caption::Words {
                settled: "hello".into(),
                tail: String::new(),
            })]
        );
        // Same partial does NOT reset timer.
        assert!(f3.step(Event::Tick { t: 159_000 }).is_empty());
        assert!(
            f3.step(Event::Partial {
                id: 1,
                settled: "hello".into(),
                tail: String::new(),
            })
            .is_empty()
        );
        let eff = f3.step(Event::Tick { t: 160_000 });
        assert!(eff.contains(&Effect::EndMic { id: 1 }));
    }

    #[test]
    fn rule7_fast_second_dictation_delivers_in_order() {
        let mut f = Flow::new(FlowSettings::default());
        // Dictation 1 finishes mic -> Finishing.
        let _ = run(
            &mut f,
            vec![Event::TalkDown { t: 0 }, Event::TalkUp { t: 500 }],
        );

        // Immediately start dictation 2 while 1 is finishing.
        let eff = f.step(Event::TalkDown { t: 550 });
        assert!(eff.contains(&Effect::Begin { id: 2 }));
        assert!(eff.contains(&Effect::Caption(Caption::Listening { hands_free: false })));

        // Dictation 2 finishes mic too before either Final arrives.
        let eff = f.step(Event::TalkUp { t: 1000 });
        assert!(eff.contains(&Effect::EndMic { id: 2 }));

        // Even if Final(2) arrives before Final(1), delivery waits for 1 and preserves order!
        let eff = f.step(Event::Final {
            id: 2,
            text: "second".into(),
            lang: "en".into(),
            audio: None,
            secs: 0.45,
        });
        assert!(eff.is_empty());

        let eff = f.step(Event::Final {
            id: 1,
            text: "first".into(),
            lang: "en".into(),
            audio: None,
            secs: 0.5,
        });
        let delivered: Vec<(Id, String)> = eff
            .iter()
            .filter_map(|e| match e {
                Effect::Deliver { id, text } => Some((*id, text.clone())),
                _ => None,
            })
            .collect();
        assert_eq!(delivered, vec![(1, "first".into()), (2, "second".into())]);
        assert!(f.is_idle());
        assert_eq!(f.current_caption(), &Caption::Hidden);
    }

    #[test]
    fn rule8_empty_final_shows_nothing_heard_and_times_out() {
        let mut f = Flow::new(FlowSettings::default());
        let _ = run(
            &mut f,
            vec![Event::TalkDown { t: 0 }, Event::TalkUp { t: 500 }],
        );
        let eff = f.step(Event::Final {
            id: 1,
            text: "   ".into(),
            lang: "en".into(),
            audio: None,
            secs: 0.5,
        });
        assert!(
            !eff.iter()
                .any(|e| matches!(e, Effect::Remember { .. } | Effect::Deliver { .. }))
        );
        assert!(eff.contains(&Effect::Caption(Caption::Message {
            text: "Nothing heard".into(),
            ms: 1200,
        })));
        assert!(f.is_ticking());

        // After 1200 ms, caption hides and ticking stops.
        let eff = f.step(Event::Tick { t: 1700 });
        assert_eq!(
            eff,
            vec![Effect::Caption(Caption::Hidden), Effect::Ticking(false)]
        );
    }

    #[test]
    fn rule9_failed_remembers_recording_and_shows_message() {
        let mut f = Flow::new(FlowSettings::default());
        let _ = run(
            &mut f,
            vec![Event::TalkDown { t: 0 }, Event::TalkUp { t: 500 }],
        );
        let eff = f.step(Event::Failed {
            id: 1,
            message: "panic".into(),
            audio: Some("rec.wav".into()),
            secs: 0.5,
        });
        assert!(eff.contains(&Effect::Remember {
            id: 1,
            text: String::new(),
            lang: String::new(),
            audio: Some("rec.wav".into()),
            secs: 0.5,
            failed: true,
        }));
        assert!(eff.contains(&Effect::Sound(SoundKind::Error)));
        assert!(eff.contains(&Effect::Caption(Caption::Message {
            text: "Could not write that. The recording is in History.".into(),
            ms: MSG_ERROR_MS,
        })));
    }

    #[test]
    fn rule10_paste_outcomes() {
        let cases = [
            (PasteOutcome::Landed, None),
            (
                PasteOutcome::Copied(CopyReason::FocusMoved),
                Some("Copied. Press Ctrl+V to paste."),
            ),
            (
                PasteOutcome::Copied(CopyReason::Elevated),
                Some("This app runs as administrator. Copied, press Ctrl+V."),
            ),
            (
                PasteOutcome::Copied(CopyReason::NotRead),
                Some("Copied. Press Ctrl+V to paste."),
            ),
            (
                PasteOutcome::Busy,
                Some("The clipboard is busy. The text is in History."),
            ),
        ];

        for (outcome, expected_msg) in cases {
            let mut f = Flow::new(FlowSettings::default());
            let _ = run(
                &mut f,
                vec![
                    Event::TalkDown { t: 0 },
                    Event::TalkUp { t: 500 },
                    Event::Final {
                        id: 1,
                        text: "hello".into(),
                        lang: "en".into(),
                        audio: None,
                        secs: 0.5,
                    },
                ],
            );
            let eff = f.step(Event::Pasted { id: 1, outcome });
            match expected_msg {
                None => assert!(eff.is_empty(), "Landed should emit no message"),
                Some(msg) => assert!(
                    eff.iter().any(|e| matches!(e, Effect::Caption(Caption::Message { text, .. }) if text == msg)),
                    "expected {msg:?}, got {eff:?}"
                ),
            }
        }
    }

    #[test]
    fn rule11_and_12_no_model_and_paused() {
        let mut f = Flow::new(FlowSettings::default());
        let _ = f.step(Event::NoModel(true));
        assert_eq!(
            f.step(Event::TalkDown { t: 0 }),
            vec![Effect::OpenTray(Page::Languages)]
        );
        assert!(!f.is_recording());

        let _ = f.step(Event::NoModel(false));
        let eff = f.step(Event::Paused(true));
        assert_eq!(eff, vec![Effect::Tray(TrayState::Paused)]);
        assert!(f.step(Event::TalkDown { t: 100 }).is_empty());
        assert!(f.step(Event::CancelKey).is_empty());
        let eff = f.step(Event::Paused(false));
        assert_eq!(eff, vec![Effect::Tray(TrayState::Idle)]);
    }

    #[test]
    fn random_100k_steps_invariants() {
        // Deterministic xorshift64 PRNG.
        struct Rng(u64);
        impl Rng {
            fn next(&mut self) -> u64 {
                let mut x = self.0;
                x ^= x << 13;
                x ^= x >> 7;
                x ^= x << 17;
                self.0 = x;
                x
            }
            fn range(&mut self, n: u64) -> u64 {
                self.next() % n
            }
        }

        let mut rng = Rng(0x5457_5350_CAFE_BABEu64);
        let mut flow = Flow::new(FlowSettings::default());
        let mut t: u64 = 0;

        // Track lifecycle of every Begin'd id.
        #[derive(Clone, Copy, PartialEq, Eq, Debug)]
        enum RecState {
            Recording,
            Finishing,
            Done,
        }
        let mut states: HashMap<Id, RecState> = HashMap::new();
        let mut known_ids: Vec<Id> = Vec::new();
        let mut active_recordings = 0usize;
        let mut cancel_active = false;
        let mut caption = Caption::Hidden;
        let mut ticking = false;

        for step_idx in 0..100_000 {
            t += rng.range(250);
            let pick_id = |rng: &mut Rng, ids: &[Id]| -> Id {
                if ids.is_empty() {
                    999
                } else {
                    ids[rng.range(ids.len() as u64) as usize]
                }
            };

            let ev = match rng.range(18) {
                0 | 1 => Event::TalkDown { t },
                2 | 3 => Event::TalkUp { t },
                4 => Event::OtherKey,
                5 => Event::CancelKey,
                6 => Event::Away,
                7 => Event::MicFailed {
                    id: pick_id(&mut rng, &known_ids),
                    message: "No microphone found.".into(),
                },
                8 => Event::MicSilent {
                    id: pick_id(&mut rng, &known_ids),
                },
                9 => Event::MicSound {
                    id: pick_id(&mut rng, &known_ids),
                },
                10 => Event::Partial {
                    id: pick_id(&mut rng, &known_ids),
                    settled: format!("w{}", rng.range(4)),
                    tail: String::new(),
                },
                11 => Event::Final {
                    id: pick_id(&mut rng, &known_ids),
                    text: if rng.range(3) == 0 {
                        String::new()
                    } else {
                        "hello".into()
                    },
                    lang: "en".into(),
                    audio: None,
                    secs: 1.0,
                },
                12 => Event::Failed {
                    id: pick_id(&mut rng, &known_ids),
                    message: "err".into(),
                    audio: Some("a.wav".into()),
                    secs: 1.0,
                },
                13 => Event::Pasted {
                    id: pick_id(&mut rng, &known_ids),
                    outcome: match rng.range(5) {
                        0 => PasteOutcome::Landed,
                        1 => PasteOutcome::Copied(CopyReason::FocusMoved),
                        2 => PasteOutcome::Copied(CopyReason::Elevated),
                        3 => PasteOutcome::Copied(CopyReason::NotRead),
                        _ => PasteOutcome::Busy,
                    },
                },
                14 | 15 => Event::Tick { t },
                16 => Event::Settings(FlowSettings {
                    mode: match rng.range(3) {
                        0 => Mode::HoldOrTap,
                        1 => Mode::Hold,
                        _ => Mode::Tap,
                    },
                    lone_modifier: rng.range(2) == 0,
                    preview: rng.range(2) == 0,
                }),
                _ => match rng.range(3) {
                    0 => Event::Paused(rng.range(4) == 0),
                    1 => Event::NoModel(rng.range(8) == 0),
                    _ => Event::Tick { t: t + 70_000 },
                },
            };

            let effects = flow.step(ev);
            for eff in effects {
                match eff {
                    Effect::Begin { id } => {
                        assert!(
                            !states.contains_key(&id),
                            "step {step_idx}: duplicate Begin for id {id}"
                        );
                        states.insert(id, RecState::Recording);
                        known_ids.push(id);
                        if known_ids.len() > 8 {
                            known_ids.remove(0);
                        }
                        active_recordings += 1;
                        assert!(
                            active_recordings <= 1,
                            "step {step_idx}: more than one active recording"
                        );
                    }
                    Effect::EndMic { id } => {
                        assert_eq!(
                            states.get(&id),
                            Some(&RecState::Recording),
                            "step {step_idx}: EndMic for non-recording id {id}"
                        );
                        states.insert(id, RecState::Finishing);
                        active_recordings -= 1;
                    }
                    Effect::Abort { id } => {
                        let prev = states.get(&id).copied();
                        assert!(
                            matches!(prev, Some(RecState::Recording | RecState::Finishing)),
                            "step {step_idx}: Abort for invalid state {prev:?} of id {id}"
                        );
                        if prev == Some(RecState::Recording) {
                            active_recordings -= 1;
                        }
                        states.insert(id, RecState::Done);
                    }
                    Effect::Caption(c) => caption = c,
                    Effect::CancelKeyActive(v) => cancel_active = v,
                    Effect::Ticking(v) => ticking = v,
                    _ => {}
                }
            }

            // Invariant 1: at most one recording at a time.
            assert!(active_recordings <= 1);
            assert_eq!(active_recordings == 1, flow.is_recording());

            // Invariant 3: in Idle, caption is either Hidden or a Message with Ticking(true) so it times out.
            if flow.is_idle() {
                match &caption {
                    Caption::Hidden => {}
                    Caption::Message { .. } => assert!(
                        ticking,
                        "step {step_idx}: Idle has Message caption without Ticking(true)"
                    ),
                    other => panic!("step {step_idx}: Idle has non-hidden caption {other:?}"),
                }
            }

            // Invariant 4: CancelKeyActive is true only when something can be cancelled.
            if flow.is_idle() || flow.is_paused() {
                assert!(
                    !cancel_active,
                    "step {step_idx}: CancelKeyActive true while idle/paused"
                );
            }
        }

        // After unpausing, cancelling everything, and ticking past any message timeout:
        let _ = flow.step(Event::Paused(false));
        let effs = flow.step(Event::CancelKey);
        for eff in effs {
            match eff {
                Effect::Abort { id } => {
                    if states.get(&id) == Some(&RecState::Recording) {
                        active_recordings -= 1;
                    }
                    states.insert(id, RecState::Done);
                }
                Effect::Caption(c) => caption = c,
                Effect::CancelKeyActive(v) => cancel_active = v,
                Effect::Ticking(v) => ticking = v,
                _ => {}
            }
        }
        let effs = flow.step(Event::CancelKey);
        for eff in effs {
            match eff {
                Effect::Abort { id } => {
                    states.insert(id, RecState::Done);
                }
                Effect::Caption(c) => caption = c,
                Effect::CancelKeyActive(v) => cancel_active = v,
                Effect::Ticking(v) => ticking = v,
                _ => {}
            }
        }
        let effs = flow.step(Event::Tick { t: t + 10_000 });
        for eff in effs {
            match eff {
                Effect::Caption(c) => caption = c,
                Effect::CancelKeyActive(v) => cancel_active = v,
                Effect::Ticking(v) => ticking = v,
                _ => {}
            }
        }

        // Every Begin ended cleanly (EndMic or Abort).
        assert_eq!(active_recordings, 0);
        assert!(states.values().all(|s| *s != RecState::Recording));
        assert!(flow.is_idle());
        assert_eq!(caption, Caption::Hidden);
        assert!(!cancel_active);
        assert!(!ticking);
    }
}
