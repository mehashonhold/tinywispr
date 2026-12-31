use super::*;
use api::Event;
use windows::Win32::UI::Input::KeyboardAndMouse::*;
pub(super) fn unsafe_ctrl() -> bool {
    unsafe { GetKeyState(VK_CONTROL.0 as _) < 0 }
}
impl Runtime {
    pub(super) fn go(&mut self, p: Page) {
        self.stop_capture();
        self.editor = None;
        let v = &mut self.view;
        v.page = p;
        v.menu = None;
        v.draft = None;
        v.confirm = false;
        v.error.clear();
        v.input = Interaction::default();
        v.scroll = 0.;
        if p == Page::History {
            self.search()
        }
    }
    fn stop_capture(&mut self) {
        if std::mem::take(&mut self.view.capture) {
            self.worker
                .run(|b| b.capture_shortcut(false).map(|_| Event::Done));
        }
    }
    pub(super) fn search(&mut self) {
        self.view.serial = self.view.serial.wrapping_add(1);
        let n = self.view.serial;
        let q = self.view.query.clone();
        self.worker.run(move |b| {
            let mut rows = vec![];
            while rows.len() < 1000 {
                let page = b.history(q.clone(), rows.len(), 200)?;
                let full = page.len() == 200;
                rows.extend(page);
                if !full {
                    break;
                }
            }
            Ok(Event::History(n, rows))
        })
    }
    fn refresh(&self, job: impl FnOnce(&dyn Backend) -> Reply + Send + 'static) {
        self.worker.run(move |b| {
            job(b)?;
            Ok(Event::State(Box::new(b.get_state()?)))
        })
    }
    fn save(&self, edit: Mutation) {
        self.worker.run(move |b| {
            b.change_settings(Box::new(move |s| edit.apply(s)))
                .map(Box::new)
                .map(Event::State)
        })
    }
    fn edit(&mut self, f: Field) -> Result<()> {
        if let Some(w) = self
            .scene
            .items
            .iter()
            .find(|w| w.action == Some(Action::Edit(f)))
        {
            self.editor = Some(Editor::open(
                self.h,
                f,
                w.r,
                &w.value,
                self.scale,
                self.opt.quiet,
                self.policy.light(self.view.state.settings.inner.theme),
            )?);
        }
        Ok(())
    }
    fn changed(&mut self) {
        if let Some(e) = &self.editor {
            let t = e.read();
            let v = &mut self.view;
            match e.field {
                Field::Search => {
                    v.query = t;
                    v.scroll = 0.;
                    unsafe {
                        SetTimer(Some(self.h), 3, 120, None);
                    }
                }
                Field::Find => {
                    v.find = t;
                    v.scroll = 0.;
                }
                Field::Written | Field::Heard => {
                    if let Some(d) = &mut v.draft {
                        if e.field == Field::Written {
                            d.written = t
                        } else {
                            d.heard = t
                        }
                    }
                }
            }
        }
    }
    pub(super) fn activate(&mut self, a: Action) -> Result<()> {
        use Action::*;
        self.editor = None;
        self.view.error.clear();
        match a {
            Tab(p) => self.go(if tab(p) == tab(self.view.page) {
                Page::Home
            } else {
                p
            }),
            Go(p) => self.go(p),
            Copy(id) => self
                .worker
                .run(move |b| b.copy_entry(id).map(|_| Event::Copied(id))),
            Delete(id) => self.refresh(move |b| b.delete_entry(id)),
            Retry(id) => self.refresh(move |b| b.retry_entry(id)),
            Clear => {
                self.view.confirm = true;
                self.view.input.focus = Some(No)
            }
            No => {
                self.view.confirm = false;
                self.view.input.focus = Some(Clear)
            }
            Yes => {
                self.view.confirm = false;
                self.refresh(|b| b.clear_history())
            }
            Add | ChangeName(_) | ChangeFix(_) => {
                let mut d = Draft::default();
                let s = &self.view.state.settings.inner;
                match a {
                    ChangeName(i) => {
                        if let Some(t) = s.names.get(i) {
                            d.original = Some(Word::Name(t.clone()));
                            d.written = t.clone();
                            d.editing = Some(a)
                        }
                    }
                    ChangeFix(i) => {
                        if let Some(f) = s.fixes.get(i) {
                            d.original = Some(Word::Fix(f.clone()));
                            d.written = f.written.clone();
                            d.heard = f.heard.clone();
                            d.editing = Some(a)
                        }
                    }
                    _ => {}
                }
                self.view.draft = Some(d);
                self.view.input.focus = Some(Edit(Field::Written));
                self.scene = self.view.scene();
                self.edit(Field::Written)?;
            }
            Save => {
                if let Some(d) = &self.view.draft {
                    let mut s = self.view.state.settings.clone();
                    match d.apply(&mut s.inner) {
                        Err(e) => self.view.error = e,
                        Ok(()) => {
                            self.save(Mutation::Word(d.clone()));
                            self.view.draft = None;
                        }
                    }
                }
            }
            Cancel => {
                self.view.draft = None;
                self.view.input.focus = self.view.menu.take().map(Set);
            }
            RemoveName(i) | RemoveFix(i) => {
                let s = &self.view.state.settings.inner;
                let word = if matches!(a, RemoveName(_)) {
                    s.names.get(i).cloned().map(Word::Name)
                } else {
                    s.fixes.get(i).cloned().map(Word::Fix)
                };
                if let Some(word) = word {
                    self.save(Mutation::Remove(word))
                }
            }
            Edit(f) => self.edit(f)?,
            Capture => {
                if self.view.capture {
                    self.stop_capture()
                } else {
                    self.view.capture = true;
                    self.worker
                        .run(|b| b.capture_shortcut(true).map(|_| Event::Done));
                }
            }
            Reset => self
                .worker
                .run(|b| b.reset_shortcut().map(Box::new).map(Event::State)),
            Set(k) if !options(k, &self.view.state).is_empty() => {
                self.view.menu = Some(k);
                let choices = options(k, &self.view.state);
                if choices.len() > 8 {
                    self.view.scroll = 0.;
                }
                let selected = self
                    .scene
                    .items
                    .iter()
                    .find(|w| w.action == Some(Set(k)))
                    .and_then(|w| choices.iter().position(|c| *c == w.value))
                    .unwrap_or(0);
                self.view.input.focus = Some(Choose(k, selected));
            }
            Set(k) | Choose(k, _) => {
                let i = if let Choose(_, i) = a { i } else { 0 };
                self.view.menu = None;
                self.view.input.focus = Some(Set(k));
                if k == Setting::Keep || k == Setting::Days {
                    self.view.scroll = f32::MAX;
                }
                if k == Setting::Mic {
                    self.save(Mutation::Mic(
                        i.checked_sub(1)
                            .and_then(|i| self.view.state.mics.get(i))
                            .cloned()
                            .unwrap_or_default(),
                    ))
                } else {
                    self.save(Mutation::Setting(k, i))
                }
            }
            Language(i) | Get(i) | Stop(i) | Remove(i) => {
                if let Some(l) = self.view.state.langs.get(i) {
                    let code = l.code.clone();
                    let pack = l.pack.clone();
                    match a {
                        Language(_) => self.save(Mutation::Language(code, !l.on)),
                        Get(_) => self.refresh(move |b| b.get_language(code)),
                        Stop(_) => self.refresh(move |b| b.cancel_download(pack)),
                        _ => self.refresh(move |b| b.remove_pack(pack)),
                    }
                }
            }
        }
        Ok(())
    }
    fn scroll(&mut self, dy: f32) {
        self.view.scroll = (self.view.scroll + dy).clamp(0., self.scene.max)
    }
    fn tab(&mut self, back: bool) -> Result<()> {
        self.editor = None;
        let focus = self.view.input.focus;
        let mut choices = self
            .scene
            .items
            .iter()
            .filter(|w| !w.disabled && w.action.is_some())
            .collect::<Vec<_>>();
        if back {
            choices.reverse()
        }
        let mut next = choices.first().copied();
        if let Some(i) = choices.iter().position(|w| w.action == focus) {
            next = choices.get(i + 1).copied().or(next);
            if choices[i].list
                && next.is_some_and(|w| !w.list)
                && if back {
                    self.view.scroll > 0.
                } else {
                    self.view.scroll < self.scene.max
                }
            {
                self.scroll(if back { -55. } else { 55. });
                self.scene = self.view.scene();
                return self.tab(back);
            }
        }
        let Some(w) = next else { return Ok(()) };
        let a = w.action;
        let r = w.r;
        if w.list {
            if r.1 < self.scene.start {
                self.scroll(r.1 - self.scene.start)
            } else if r.1 + r.3 > self.scene.end {
                self.scroll(r.1 + r.3 - self.scene.end)
            }
        }
        self.view.input.focus = a;
        if let Some(Action::Edit(f)) = a {
            self.edit(f)?
        }
        Ok(())
    }
    pub(super) fn key(&mut self, key: usize) -> Result<()> {
        use Action::*;
        match key {
            27 => {
                if self.view.confirm {
                    self.activate(No)?
                } else if self.view.capture {
                    self.stop_capture()
                } else if self.view.menu.is_some() || self.view.draft.is_some() {
                    self.activate(Cancel)?
                } else if self.view.page == Page::Home {
                    self.hide()
                } else {
                    self.go(Page::Home)
                }
            }
            9 | 37..=40 => self.tab(
                key == 37 || key == 38 || key == 9 && unsafe { GetKeyState(VK_SHIFT.0 as _) < 0 },
            )?,
            13 if self.view.draft.is_some() && self.editor.is_some() => self.activate(Save)?,
            13 | 32 => {
                if let Some(a) = self.view.input.focus
                    && self
                        .scene
                        .items
                        .iter()
                        .any(|w| w.action == Some(a) && !w.disabled)
                {
                    self.activate(a)?
                }
            }
            46 => {
                if let Some(Copy(id) | Retry(id)) = self.view.input.focus {
                    self.activate(Delete(id))?
                }
            }
            33 => self.scroll(-245.),
            34 => self.scroll(245.),
            35 => self.scroll(self.scene.max),
            36 => self.scroll(-self.scene.max),
            _ => {}
        }
        Ok(())
    }
    pub(super) fn input(&mut self, m: u32, w: WPARAM, l: LPARAM) -> Result<bool> {
        let x = l.0 as i16 as f32 / self.scale;
        let y = (l.0 >> 16) as i16 as f32 / self.scale - top(self.view.page);
        match m {
            n if n == INPUT + WM_SETTINGCHANGE || n == INPUT + WM_POWERBROADCAST => {
                self.settings_changed()?
            }
            n if n == INPUT + WM_DPICHANGED || n == INPUT + WM_DISPLAYCHANGE => {
                if self.visible {
                    self.show(self.anchor, self.view.page)?;
                }
                return Ok(true);
            }
            n if n == tray::TRAY || n == INPUT + tray::TRAY => {
                self.tray_message(w, l)?;
                return Ok(true);
            }
            n if n == TASKBAR_READY || n >= 0xc000 && n == tray::created_message() => {
                if let Some(t) = &mut self.tray {
                    t.install(true)?
                }
                return Ok(true);
            }
            WM_MOUSEMOVE => {
                if let Some(start) = self.drag {
                    let t = self.scene.thumb();
                    self.scroll(
                        (y - start - t.1) * self.scene.max
                            / (self.scene.end - self.scene.start - t.3).max(1.),
                    );
                } else {
                    let hover = self.scene.hit(x, y);
                    if hover == self.view.input.hover {
                        return Ok(true);
                    }
                    self.view.input.hover = hover;
                    // A gallery is moved by messages; the real pointer is somewhere else.
                    if !self.opt.quiet {
                        unsafe {
                            let _ = TrackMouseEvent(&mut TRACKMOUSEEVENT {
                                cbSize: size_of::<TRACKMOUSEEVENT>() as _,
                                dwFlags: TME_LEAVE,
                                hwndTrack: self.h,
                                ..Default::default()
                            });
                        }
                    }
                }
            }
            0x02a3 => self.view.input.hover = None,
            WM_LBUTTONDOWN => {
                self.editor = None;
                let a = self
                    .scene
                    .hit(x, y)
                    .or_else(|| self.view.menu.map(|_| Action::Cancel));
                if a == Some(Action::Cancel) && self.view.menu.is_some() {
                    self.activate(Action::Cancel)?;
                    self.render()?;
                    return Ok(true);
                }
                self.view.input = Interaction {
                    pressed: a,
                    hover: a,
                    focus: None,
                };
                if self.scene.max > 0. && self.scene.thumb().inset(-5.).inside(x, y) {
                    self.drag = Some(y - self.scene.thumb().1)
                }
                if !self.opt.quiet {
                    unsafe {
                        let _ = SetCapture(self.h);
                        let _ = SetFocus(Some(self.h));
                    }
                }
            }
            WM_LBUTTONUP => {
                if !self.opt.quiet {
                    unsafe {
                        let _ = ReleaseCapture();
                    }
                }
                self.drag = None;
                if let Some(a) = self.view.input.pressed.take()
                    && self.scene.hit(x, y) == Some(a)
                {
                    self.activate(a)?;
                }
            }
            WM_MOUSEWHEEL
                if self
                    .view
                    .menu
                    .is_some_and(|k| options(k, &self.view.state).len() <= 8) =>
            {
                return Ok(true);
            }
            WM_MOUSEWHEEL => self.scroll(-((w.0 >> 16) as i16 as f32) * 0.75),
            WM_TIMER if matches!(w.0, 4..=6) => {
                self.caption_timer(w.0)?;
                return Ok(true);
            }
            WM_TIMER => {
                unsafe {
                    let _ = KillTimer(Some(self.h), w.0);
                }
                match w.0 {
                    1 if !self.visible => {
                        self.target.SetRoot(&self.g.c.CreateContainerVisual()?)?;
                        self.panel = None;
                    }
                    6 => {
                        if let Some(t) = &mut self.tray {
                            t.install(true)?;
                        }
                    }
                    2 => self.view.copied = None,
                    3 if self.view.page == Page::History => self.search(),
                    _ => {}
                }
            }
            WM_KEYDOWN => self.key(w.0)?,
            n if n == INPUT + WM_COMMAND => {
                if w.0 >> 16 == EN_CHANGE as usize
                    && self.editor.as_ref().is_some_and(|e| e.h.0 as isize == l.0)
                {
                    self.changed()
                } else {
                    return Ok(true);
                }
            }
            n if n == INPUT + WM_CLOSE => self.hide(),
            n if n == INPUT + WM_ACTIVATE && w.0 & 65535 == 0 && !self.opt.quiet => unsafe {
                let fg = GetForegroundWindow();
                if fg != self.h && GetAncestor(fg, GA_ROOTOWNER) != self.h {
                    self.blur_hide()
                }
            },
            _ => return Ok(false),
        }
        self.render()?;
        Ok(true)
    }
}
