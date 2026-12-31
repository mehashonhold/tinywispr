use super::*;
use windows::{
    Foundation::TypedEventHandler,
    UI::Composition::*,
    Win32::{System::Power::*, UI::Accessibility::*},
};
pub struct Power(Option<HPOWERNOTIFY>);
impl Power {
    pub fn new(h: HWND) -> Self {
        unsafe {
            const SAVER: GUID = GUID::from_u128(0xe00958c0_c213_4ace_ac77_fecced2eeea5);
            Self(
                RegisterPowerSettingNotification(HANDLE(h.0), &SAVER, DEVICE_NOTIFY_WINDOW_HANDLE)
                    .ok(),
            )
        }
    }
}
impl Drop for Power {
    fn drop(&mut self) {
        if let Some(h) = self.0 {
            unsafe {
                let _ = UnregisterPowerSettingNotification(h);
            }
        }
    }
}
#[derive(Clone, Copy)]
pub struct Policy {
    pub solid: bool,
    pub animate: bool,
    pub light: bool,
}
impl Policy {
    pub fn read(opt: &Options) -> Self {
        unsafe {
            let mut contrast = HIGHCONTRASTW {
                cbSize: size_of::<HIGHCONTRASTW>() as _,
                ..Default::default()
            };
            let high = SystemParametersInfoW(
                SPI_GETHIGHCONTRAST,
                contrast.cbSize,
                Some((&mut contrast as *mut HIGHCONTRASTW).cast()),
                Default::default(),
            )
            .is_ok()
                && contrast.dwFlags.contains(HCF_HIGHCONTRASTON);
            let mut status = SYSTEM_POWER_STATUS::default();
            let saver = GetSystemPowerStatus(&mut status).is_ok() && status.SystemStatusFlag != 0;
            let mut motion = BOOL(1);
            let enabled = SystemParametersInfoW(
                SPI_GETCLIENTAREAANIMATION,
                0,
                Some((&mut motion as *mut BOOL).cast()),
                Default::default(),
            )
            .is_ok()
                && motion.as_bool();
            Self {
                solid: opt.solid
                    || high
                    || saver
                    || !tray::personalization(w!("EnableTransparency"), true),
                animate: !opt.reduce_motion && enabled,
                light: tray::personalization(w!("AppsUseLightTheme"), true),
            }
        }
    }
    pub fn light(self, theme: Theme) -> bool {
        match theme {
            Theme::Light => true,
            Theme::Dark => false,
            Theme::System => self.light,
        }
    }
}
impl Runtime {
    pub(super) fn settings_changed(&mut self) -> Result<()> {
        self.policy = Policy::read(&self.opt);
        if let Some(t) = &mut self.tray {
            t.install(false)?;
            shortcuts::follow_theme();
        }
        self.paint_caption()
    }
    pub(super) fn region(&self, collapsed: bool) {
        unsafe {
            let s = self.scale;
            let y = if collapsed { (H - SMALL) * s } else { 0. };
            let diameter = (34. * s).round() as i32;
            let r = CreateRoundRectRgn(
                -1,
                y.round() as i32 - 1,
                (W * s).round() as i32 + 2,
                (H * s).round() as i32 + 2,
                diameter,
                diameter,
            );
            if !r.is_invalid() && SetWindowRgn(self.h, Some(r), true) == 0 {
                let _ = DeleteObject(r.into());
            }
        }
    }
    /// Grow the input region before opening and shrink it only after the compositor finishes.
    pub(super) fn begin_region(
        &mut self,
        page: Page,
        animate: bool,
    ) -> Result<Option<CompositionScopedBatch>> {
        self.generation = self.generation.wrapping_add(1);
        if page != Page::Home || !animate {
            self.region(page == Page::Home);
            return Ok(None);
        }
        let ui = self.ui.clone();
        let n = self.generation;
        let batch = self
            .g
            .c
            .CreateScopedBatch(CompositionBatchTypes::Animation)?;
        batch.Completed(&TypedEventHandler::new(move |_, _| {
            ui.post(api::Event::Collapsed(n));
            Ok(())
        }))?;
        Ok(Some(batch))
    }
}
