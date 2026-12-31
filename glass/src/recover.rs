//! A repaint that fails (a lost graphics device, mostly) is answered by building the pictures again.

use super::*;
use windows::Foundation::IClosable;

/// After this many failures in a row the glass is given up for the solid look.
const SOLID_AFTER: u32 = 3;

#[derive(Default)]
pub struct Paints {
    failed: u32,
    broken: bool,
}
impl Paints {
    pub fn note(&mut self, result: Result<()>) -> Result<()> {
        match &result {
            Ok(()) => self.failed = 0,
            Err(_) => {
                self.failed += 1;
                self.broken = true;
            }
        }
        result
    }
    fn solid(&self) -> bool {
        self.failed >= SOLID_AFTER
    }
    pub fn test_hook(&self, left: &mut u32) -> Result<()> {
        if *left == 0 {
            return Ok(());
        }
        *left -= 1;
        Err(Error::from_hresult(E_FAIL))
    }
}

impl Runtime {
    /// Rebuild after a failed repaint. Gives up after a few tries until something else asks for a repaint.
    pub(super) fn recover(&mut self) {
        for _ in 0..=SOLID_AFTER {
            if !std::mem::take(&mut self.paints.broken) {
                return;
            }
            if self.paints.solid() {
                self.opt.solid = true;
                self.policy.solid = true;
            }
            if let Err(e) = self.rebuild() {
                log(&e);
                let _ = self.paints.note(Err(e));
            }
        }
    }
    fn rebuild(&mut self) -> Result<()> {
        self.editor = None;
        self.panel = None;
        let caption = self.caption.take().map(|c| c.kept());
        let g = Graphics::new()?;
        // A window can have one composition target, so the old one has to go first.
        let _ = self.target.cast::<IClosable>().and_then(|t| t.Close());
        self.target = g.target(self.h, &g.c.CreateContainerVisual()?)?;
        self.g = g;
        let panel = self.render();
        // The words must not be lost with a panel that fails again.
        let caption = caption.map_or(Ok(()), |kept| self.restore_caption(kept));
        if let (Err(_), Err(e)) = (&panel, &caption) {
            // Only the first one is returned.
            log(e);
        }
        panel.and(caption)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn three_failures_in_a_row_give_up_the_glass() {
        let mut p = Paints::default();
        let fail = || Err(Error::from_hresult(E_FAIL));
        for _ in 0..2 {
            assert!(p.note(fail()).is_err());
            assert!(!p.solid());
        }
        assert!(p.note(Ok(())).is_ok());
        for _ in 0..3 {
            assert!(!p.solid());
            let _ = p.note(fail());
        }
        assert!(p.solid());
        let mut left = 1;
        assert!(p.test_hook(&mut left).is_err());
        assert!(p.test_hook(&mut left).is_ok());
    }
}
