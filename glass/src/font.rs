use windows::{
    Win32::{
        Foundation::HANDLE,
        Graphics::{DirectWrite::*, Gdi::*},
    },
    core::*,
};
static FONT: &[u8] = include_bytes!("../assets/LexendDeca.ttf");

pub struct Fonts {
    pub dw: IDWriteFactory,
    lexend: Option<Lexend>,
}
struct Loader(IDWriteFactory, IDWriteInMemoryFontFileLoader);
impl Drop for Loader {
    fn drop(&mut self) {
        unsafe {
            let _ = self.0.UnregisterFontFileLoader(&self.1);
        }
    }
}
struct Lexend {
    collection: IDWriteFontCollection,
    fallback: IDWriteFontFallback,
    _loader: Loader,
    edit_font: HANDLE,
}
impl Drop for Lexend {
    fn drop(&mut self) {
        unsafe {
            if !self.edit_font.is_invalid() {
                let _ = RemoveFontMemResourceEx(self.edit_font);
            }
        }
    }
}
impl Lexend {
    fn new(dw: &IDWriteFactory) -> Result<Self> {
        unsafe {
            let factory = dw.cast::<IDWriteFactory5>()?;
            let loader = factory.CreateInMemoryFontFileLoader()?;
            dw.RegisterFontFileLoader(&loader)?;
            let loader = Loader(dw.clone(), loader);
            let file = loader.1.CreateInMemoryFontFileReference(
                dw,
                FONT.as_ptr().cast(),
                FONT.len() as u32,
                None,
            )?;
            let builder = factory.CreateFontSetBuilder()?;
            builder.AddFontFile(&file)?;
            let set = builder.CreateFontSet()?;
            let collection: IDWriteFontCollection =
                factory.CreateFontCollectionFromFontSet(&set)?.cast()?;
            let fallback = factory.CreateFontFallbackBuilder()?;
            // Keep platform script and color emoji mappings, even with a private collection.
            fallback.AddMapping(
                &[DWRITE_UNICODE_RANGE {
                    first: 0x20,
                    last: 0x024f,
                }],
                &[w!("Lexend Deca").0],
                &collection,
                None,
                None,
                1.,
            )?;
            fallback.AddMappings(&factory.GetSystemFontFallback()?)?;
            let fallback = fallback.CreateFontFallback()?;
            // Standard EDIT uses GDI. This resource is process-private and never installed.
            let mut count = 0;
            let edit_font = AddFontMemResourceEx(
                FONT.as_ptr().cast(),
                FONT.len() as u32,
                None,
                &raw mut count,
            );
            Ok(Self {
                collection,
                fallback,
                _loader: loader,
                edit_font,
            })
        }
    }
}
impl Fonts {
    pub fn new() -> Result<Self> {
        let dw = unsafe { DWriteCreateFactory(DWRITE_FACTORY_TYPE_SHARED)? };
        let lexend = Lexend::new(&dw).ok();
        Ok(Self { dw, lexend })
    }
    pub fn format(&self, size: f32, weight: i32) -> Result<IDWriteTextFormat> {
        unsafe {
            let w = DWRITE_FONT_WEIGHT(weight);
            if let Some(f) = &self.lexend {
                let format = self.dw.CreateTextFormat(
                    w!("Lexend Deca"),
                    &f.collection,
                    w,
                    DWRITE_FONT_STYLE_NORMAL,
                    DWRITE_FONT_STRETCH_NORMAL,
                    size,
                    w!("en-us"),
                )?;
                let fmt = format.cast::<IDWriteTextFormat3>()?;
                fmt.SetFontFallback(&f.fallback)?;
                fmt.SetFontAxisValues(&[DWRITE_FONT_AXIS_VALUE {
                    axisTag: DWRITE_FONT_AXIS_TAG_WEIGHT,
                    value: weight as f32,
                }])?;
                format.SetLineSpacing(
                    DWRITE_LINE_SPACING_METHOD_UNIFORM,
                    size * 1.36,
                    size * 1.04,
                )?;
                return Ok(format);
            }
            self.dw.CreateTextFormat(
                w!("Segoe UI"),
                None,
                w,
                DWRITE_FONT_STYLE_NORMAL,
                DWRITE_FONT_STRETCH_NORMAL,
                size,
                w!("en-us"),
            )
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn variable_weights_and_system_fallback() {
        let f = Fonts::new().unwrap();
        assert!(f.lexend.is_some());
        for n in [400, 500, 600] {
            let fmt = f.format(14., n).unwrap();
            unsafe {
                let fmt = fmt.cast::<IDWriteTextFormat3>().unwrap();
                assert!(fmt.GetFontAxisValueCount() > 0);
                let mut axis = [DWRITE_FONT_AXIS_VALUE::default()];
                fmt.GetFontAxisValues(&mut axis).unwrap();
                assert_eq!(axis[0].value, n as f32);
            }
        }
        for t in ["বাংলা", "العربية", "中文", "日本語", "Ελλάδα", "Привет", "🌍"]
        {
            let l = crate::draw::layout(&f, t, 14., false, 332., 24.).unwrap();
            assert!(crate::draw::width(&l).unwrap() > 0.)
        }
    }
}
