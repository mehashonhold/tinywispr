mod access;
mod api;
mod caption;
mod caret;
mod controls;
mod draw;
mod editor;
mod font;
mod front;
mod input;
pub mod model;
mod panel;
mod pill;
pub mod placement;
mod recover;
mod shortcuts;
mod system;
mod tray;
mod view;
pub use api::*;
use controls::*;
use draw::*;
use editor::Editor;
use front::Front;
use model::*;
use panel::*;
use placement::*;
use std::cell::RefCell;
use std::sync::{
    Arc,
    mpsc::{Receiver, channel},
};
use view::*;
use windows::{
    UI::Composition::Desktop::DesktopWindowTarget,
    Win32::{
        Foundation::*,
        Graphics::Gdi::*,
        System::{LibraryLoader::*, WinRT::*},
        UI::{HiDpi::*, WindowsAndMessaging::*},
    },
    core::*,
};
const INPUT: u32 = WM_APP + 2;
const TASKBAR_READY: u32 = WM_APP + 605;
thread_local! {
    /// For the one call that has to happen inside the window procedure.
    static SESSION_END: RefCell<Option<Arc<dyn Backend>>> = const { RefCell::new(None) };
}
extern "system" fn proc(h: HWND, m: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    unsafe {
        match m {
            n if n >= 0xc000 && n == tray::created_message() => {
                let _ = PostMessageW(Some(h), TASKBAR_READY, WPARAM(0), LPARAM(0));
                LRESULT(0)
            }
            tray::TRAY => {
                let _ = PostMessageW(Some(h), INPUT + tray::TRAY, w, l);
                LRESULT(0)
            }
            // Windows may end the process as soon as this returns, so it cannot be posted.
            WM_ENDSESSION => {
                if w.0 != 0
                    && let Some(backend) = SESSION_END.with(|b| b.borrow_mut().take())
                {
                    backend.end_session();
                    PostQuitMessage(0);
                }
                LRESULT(0)
            }
            WM_DISPLAYCHANGE | WM_COMMAND | WM_CLOSE | WM_ACTIVATE | WM_DPICHANGED
            | WM_SETTINGCHANGE | WM_POWERBROADCAST => {
                let _ = PostMessageW(Some(h), INPUT + m, w, l);
                if m == WM_ACTIVATE {
                    DefWindowProcW(h, m, w, l)
                } else {
                    LRESULT(0)
                }
            }
            WM_NCHITTEST if GetWindowLongW(h, GWL_EXSTYLE) & WS_EX_TRANSPARENT.0 as i32 != 0 => {
                LRESULT(HTTRANSPARENT as _)
            }
            WM_GETOBJECT => access::get(h, w, l).unwrap_or_else(|| DefWindowProcW(h, m, w, l)),
            WM_QUERYENDSESSION => LRESULT(1),
            _ => DefWindowProcW(h, m, w, l),
        }
    }
}
pub struct Ui;
struct Runtime {
    generation: u64,
    policy: system::Policy,
    tray: Option<tray::Tray>,
    caption: Option<caption::Caption>,
    ui: UiHandle,
    opt: Options,
    h: HWND,
    g: Graphics,
    target: DesktopWindowTarget,
    /// Repaints that failed in a row, and whether the pictures need rebuilding.
    paints: recover::Paints,
    panel: Option<Panel>,
    view: View,
    visible: bool,
    scale: f32,
    scene: Scene,
    editor: Option<Editor>,
    drag: Option<f32>,
    front: Option<Front>,
    worker: Worker,
    anchor: Option<PhysRect>,
    blur: bool,
}
impl Ui {
    pub fn run(backend: Arc<dyn Backend>, mut opt: Options) -> Result<()> {
        unsafe {
            let _ = SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
            let inst = GetModuleHandleW(None)?;
            let cn = w!("TinyWisprGlass");
            let wc = WNDCLASSW {
                lpfnWndProc: Some(proc),
                hInstance: inst.into(),
                lpszClassName: cn,
                hCursor: LoadCursorW(None, IDC_ARROW)?,
                ..Default::default()
            };
            if RegisterClassW(&wc) == 0 && GetLastError() != ERROR_CLASS_ALREADY_EXISTS {
                return Err(Error::from_thread());
            }
            let ex = WS_EX_TOPMOST
                | WS_EX_TOOLWINDOW
                | WS_EX_NOREDIRECTIONBITMAP
                | if opt.quiet {
                    WS_EX_NOACTIVATE | WS_EX_TRANSPARENT
                } else {
                    WINDOW_EX_STYLE(0)
                };
            let h = CreateWindowExW(
                ex,
                cn,
                w!("TinyWispr"),
                WS_POPUP,
                0,
                0,
                364,
                452,
                None,
                None,
                Some(inst.into()),
                None,
            )?;
            let _queue = CreateDispatcherQueueController(DispatcherQueueOptions {
                dwSize: size_of::<DispatcherQueueOptions>() as u32,
                threadType: DQTYPE_THREAD_CURRENT,
                apartmentType: DQTAT_COM_STA,
            })?;
            let blur = backdrop(h);
            let g = Graphics::new()?;
            let target = g.target(h, &g.c.CreateContainerVisual()?)?;
            let (tx, rx) = channel();
            let ui = UiHandle { hwnd: h.0 as _, tx };
            SESSION_END.set(Some(backend.clone()));
            let worker = Worker::new(backend, ui.clone()).map_err(|_| Error::empty())?;
            let ready = std::mem::replace(&mut opt.ready, Box::new(|_| {}));
            let _power = system::Power::new(h);
            let mut rt = Runtime {
                generation: 0,
                policy: system::Policy::read(&opt),
                tray: if opt.tray {
                    shortcuts::follow_theme();
                    Some(tray::Tray::new(h)?)
                } else {
                    None
                },
                ui: ui.clone(),
                caption: None,
                opt,
                h,
                g,
                target,
                panel: None,
                view: View::default(),
                scene: Scene::default(),
                editor: None,
                drag: None,
                front: None,
                paints: recover::Paints::default(),
                scale: 1.,
                visible: false,
                worker,
                anchor: None,
                blur,
            };
            rt.worker
                .run(|b| b.get_state().map(Box::new).map(api::Event::State));
            access::init(Some(ui.clone()));
            ready(ui);
            let mut m = MSG::default();
            loop {
                match GetMessageW(&mut m, None, 0, 0).0 {
                    -1 => return Err(Error::from_thread()),
                    0 => break,
                    _ => {}
                }
                // A failed call costs one message, never the app.
                if let Err(e) = rt.dispatch(&m, &rx) {
                    log(&e);
                }
                rt.recover();
            }
            SESSION_END.set(None);
            access::init(None);
            drop(rt);
            let _ = DestroyWindow(h);
            Ok(())
        }
    }
}
fn log(e: &Error) {
    tinywispr_core::log_error(&format!("window: 0x{:08X}", e.code().0));
}
impl Runtime {
    fn dispatch(&mut self, m: &MSG, rx: &Receiver<api::Event>) -> Result<()> {
        unsafe {
            if m.hwnd == self.h && m.message == WAKE {
                for ev in rx.try_iter() {
                    if let Err(e) = self.event(ev) {
                        log(&e);
                    }
                }
                return Ok(());
            }
            if let Some(e) = &self.editor
                && m.hwnd == e.h
                && m.message == WM_KEYDOWN
            {
                if matches!(m.wParam.0, 9 | 13 | 27) {
                    self.key(m.wParam.0)?;
                    return self.render();
                }
                if m.wParam.0 == 65 && input::unsafe_ctrl() {
                    SendMessageW(
                        e.h,
                        windows::Win32::UI::Controls::EM_SETSEL,
                        Some(WPARAM(0)),
                        Some(LPARAM(-1)),
                    );
                    return Ok(());
                }
            }
            if m.hwnd == self.h && self.input(m.message, m.wParam, m.lParam)? {
                return Ok(());
            }
            let _ = TranslateMessage(m);
            DispatchMessageW(m);
            Ok(())
        }
    }
    fn render(&mut self) -> Result<()> {
        if !self.visible {
            return Ok(());
        }
        let drawn = self.draw();
        self.paints.note(drawn)
    }
    fn draw(&mut self) -> Result<()> {
        self.paints.test_hook(&mut self.opt.fail_paints)?;
        self.scene = self.view.scene();
        self.view.scroll = self.scene.scroll;
        let p = Palette::new(self.policy.light(self.view.state.settings.inner.theme));
        let solid = self.policy.solid || !self.blur;
        if self
            .panel
            .as_ref()
            .is_none_or(|x| x.s != self.scale || x.p != p || x.solid != solid)
        {
            let panel = Panel::new(&self.g, p, self.scale, solid)?;
            self.target.SetRoot(&panel.root)?;
            self.panel = Some(panel);
        }
        let old = self.panel.as_ref().and_then(Panel::page);
        let animate = old.is_some() && self.policy.animate;
        let batch = if old != Some(self.view.page) {
            self.begin_region(self.view.page, animate)?
        } else {
            None
        };
        let v = &self.view;
        if let Some(panel) = &mut self.panel {
            panel.update(&self.g, v.page, animate, &self.scene, v.input)?;
            if panel.moving() {
                unsafe { SetTimer(Some(self.h), 7, 15, None) };
            }
        }
        if let Some(batch) = batch {
            batch.End()?;
        }
        access::update(self);
        Ok(())
    }
    fn show(&mut self, a: Option<PhysRect>, page: Page) -> Result<()> {
        unsafe {
            self.anchor = a.or(self.anchor);
            let (mon, work, dpi) = monitor(self.anchor);
            let scale = self
                .opt
                .scale
                .unwrap_or(dpi)
                .clamp(0.5, 4.)
                .min(work.height() as f32 / H)
                .min(work.width() as f32 / W);
            let (x, y, w, h) = place_tray_window(self.anchor, mon, work, scale as f64);
            self.scale = scale;
            self.visible = true;
            self.go(page);
            let _ = KillTimer(Some(self.h), 1);
            SetWindowPos(
                self.h,
                Some(HWND_TOPMOST),
                x,
                y,
                w as _,
                h as _,
                SWP_NOACTIVATE,
            )?;
            // Shown even if this repaint fails: the rebuild that follows draws into it.
            let drawn = self.render();
            let _ = ShowWindow(self.h, SW_SHOWNOACTIVATE);
            if !self.opt.quiet {
                let _ = SetForegroundWindow(self.h);
                access::focus(true)
            }
            drawn
        }
    }
    fn hide(&mut self) {
        if !self.visible {
            return;
        }
        self.visible = false;
        self.go(Page::Home);
        self.worker.run(|b| b.hide_tray().map(|_| api::Event::Done));
        unsafe {
            access::focus(false);
            let _ = ShowWindow(self.h, SW_HIDE);
            SetTimer(Some(self.h), 1, 30000, None);
        }
    }
    fn event(&mut self, e: api::Event) -> Result<()> {
        use api::Event::*;
        match e {
            Collapsed(n) => {
                if n == self.generation && self.view.page == Page::Home {
                    self.region(true)
                }
                return Ok(());
            }
            Accessible(a, id) => return self.accessible(a, id),
            Refresh => {
                access::update(self);
                return Ok(());
            }
            Tray(s, p, c) => {
                if let Some(t) = &mut self.tray {
                    t.update(s, p, c)?
                }
                return Ok(());
            }
            Caption(d) => return self.caption(d),
            Level(l) => {
                self.level(l);
                return Ok(());
            }
            Caret(n, h, c) => return self.caret_result(n, h, c),
            State(s) => {
                self.view.state = *s;
                if self.view.page == Page::History {
                    self.search()
                }
            }
            History(serial, rows) => {
                if self.view.serial != serial {
                    return Ok(());
                }
                self.view.history = rows;
            }
            Shortcut(s) => {
                if s.ok {
                    self.view.state.shortcut_label = s.label
                }
                self.view.capture = !(s.ok || s.ended);
                self.view.error = s.message;
            }
            Download(d) => {
                if matches!(d.state, DownloadState::Done | DownloadState::Cancelled) {
                    self.view.downloads.remove(&d.pack);
                } else {
                    self.view.downloads.insert(d.pack.clone(), d);
                }
                if !matches!(self.view.page, Page::Home | Page::Languages) {
                    return Ok(());
                }
            }
            Show(a, p) => return self.show(a, p),
            Hide => self.hide(),
            Front => return self.front_changed(),
            Quit => unsafe { PostQuitMessage(0) },
            Copied(id) => {
                self.view.copied = Some(id);
                unsafe {
                    SetTimer(Some(self.h), 2, 1200, None);
                }
            }
            Error(msg) => {
                self.view.error = msg;
                self.view.capture = false;
            }
            _ => return Ok(()),
        }
        self.render()
    }
}
fn monitor(anchor: Option<PhysRect>) -> (PhysRect, PhysRect, f32) {
    unsafe {
        let pt = anchor
            .map(|a| POINT {
                x: a.center_x(),
                y: a.center_y(),
            })
            .unwrap_or_default();
        let m = MonitorFromPoint(pt, MONITOR_DEFAULTTONEAREST);
        let mut info = MONITORINFO {
            cbSize: size_of::<MONITORINFO>() as _,
            ..Default::default()
        };
        if !GetMonitorInfoW(m, &mut info).as_bool() {
            info.rcMonitor = RECT {
                left: 0,
                top: 0,
                right: 1920,
                bottom: 1080,
            };
            info.rcWork = info.rcMonitor;
        }
        let (mut x, mut y) = (96, 96);
        if GetDpiForMonitor(m, MDT_EFFECTIVE_DPI, &mut x, &mut y).is_err() {
            x = 96;
        }
        (phys(info.rcMonitor), phys(info.rcWork), x as f32 / 96.)
    }
}
fn phys(r: RECT) -> PhysRect {
    PhysRect {
        left: r.left,
        top: r.top,
        right: r.right,
        bottom: r.bottom,
    }
}
