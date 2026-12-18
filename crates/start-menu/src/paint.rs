//! Drawing with Direct2D and DirectWrite: Windows 11's colours, type and rounded shapes, over
//! the acrylic backdrop Windows draws behind the window (or a solid colour where it cannot).

use std::sync::OnceLock;

use windows::Win32::Graphics::Direct2D::Common::{D2D_RECT_F, D2D1_COLOR_F};
use windows::Win32::Graphics::Direct2D::{
    D2D1_ANTIALIAS_MODE_ALIASED, D2D1_BITMAP_INTERPOLATION_MODE_LINEAR, D2D1_DRAW_TEXT_OPTIONS_CLIP, D2D1_DRAW_TEXT_OPTIONS_ENABLE_COLOR_FONT, D2D1_ROUNDED_RECT, ID2D1Bitmap,
    ID2D1RenderTarget, ID2D1SolidColorBrush,
};
use windows::Win32::Graphics::DirectWrite::{
    DWRITE_FACTORY_TYPE_SHARED, DWRITE_FONT_STRETCH_NORMAL, DWRITE_FONT_STYLE_NORMAL, DWRITE_FONT_WEIGHT, DWRITE_FONT_WEIGHT_NORMAL,
    DWRITE_FONT_WEIGHT_SEMI_BOLD, DWRITE_MEASURING_MODE_NATURAL, DWRITE_PARAGRAPH_ALIGNMENT_CENTER, DWRITE_TEXT_ALIGNMENT_CENTER,
    DWRITE_TEXT_METRICS, DWRITE_TRIMMING, DWRITE_TRIMMING_GRANULARITY_CHARACTER, DWRITE_WORD_WRAPPING_NO_WRAP, DWRITE_WORD_WRAPPING_WRAP, DWRITE_PARAGRAPH_ALIGNMENT_NEAR, DWriteCreateFactory,
    IDWriteFactory, IDWriteFontCollection, IDWriteTextFormat,
};
use windows::core::{BOOL, HSTRING};

use crate::layout::{Deco, FOOTER, Layout, PANEL, Rect, Row, SEARCH_BOX, Style, USER};

pub type Color = D2D1_COLOR_F;

const fn rgba(r: u8, g: u8, b: u8, a: f32) -> Color {
    Color { r: r as f32 / 255.0, g: g as f32 / 255.0, b: b as f32 / 255.0, a }
}

#[derive(Debug, Clone, Copy)]
pub struct Palette {
    pub dark: bool,
    /// The window's colour where there is no backdrop.
    pub solid: Color,
    /// Laid over the backdrop.
    pub tint: Color,
    pub text: Color,
    pub secondary: Color,
    pub hover: Color,
    pub pressed: Color,
    pub divider: Color,
    pub panel: Color,
    pub footer: Color,
    pub search_fill: Color,
    pub search_border: Color,
    pub accent: Color,
    pub on_accent: Color,
}

pub fn palette(dark: bool, accent: (u8, u8, u8)) -> Palette {
    let a = rgba(accent.0, accent.1, accent.2, 1.0);
    // Windows lightens the accent for text and lines on dark backgrounds.
    let accent_text = if dark { Color { r: (a.r + 1.0) / 2.0, g: (a.g + 1.0) / 2.0, b: (a.b + 1.0) / 2.0, a: 1.0 } } else { a };
    let lum = 0.2126 * a.r + 0.7152 * a.g + 0.0722 * a.b;
    let on_accent = if lum > 0.5 { rgba(0, 0, 0, 1.0) } else { rgba(255, 255, 255, 1.0) };
    if dark {
        Palette {
            dark,
            solid: rgba(32, 32, 32, 1.0),
            tint: rgba(32, 32, 32, 0.80),
            text: rgba(255, 255, 255, 1.0),
            secondary: rgba(255, 255, 255, 0.70),
            hover: rgba(255, 255, 255, 0.07),
            pressed: rgba(255, 255, 255, 0.11),
            divider: rgba(255, 255, 255, 0.09),
            panel: Color { a: 0.16, ..a },
            footer: rgba(0, 0, 0, 0.22),
            search_fill: rgba(255, 255, 255, 0.06),
            search_border: rgba(255, 255, 255, 0.10),
            accent: accent_text,
            on_accent,
        }
    } else {
        Palette {
            dark,
            solid: rgba(243, 243, 243, 1.0),
            tint: rgba(243, 243, 243, 0.78),
            text: rgba(27, 27, 27, 1.0),
            secondary: rgba(0, 0, 0, 0.60),
            hover: rgba(0, 0, 0, 0.05),
            pressed: rgba(0, 0, 0, 0.09),
            divider: rgba(0, 0, 0, 0.09),
            panel: Color { a: 0.10, ..a },
            footer: rgba(0, 0, 0, 0.04),
            search_fill: rgba(255, 255, 255, 0.85),
            search_border: rgba(0, 0, 0, 0.10),
            accent: accent_text,
            on_accent,
        }
    }
}

fn family_exists(factory: &IDWriteFactory, name: &str) -> bool {
    let mut collection: Option<IDWriteFontCollection> = None;
    // SAFETY: out-parameters valid for the calls.
    unsafe {
        if factory.GetSystemFontCollection(&mut collection, false).is_err() {
            return false;
        }
        let Some(c) = collection else { return false };
        let (mut index, mut exists) = (0u32, BOOL(0));
        c.FindFamilyName(&HSTRING::from(name), &mut index, &mut exists).is_ok() && exists.as_bool()
    }
}

fn dwrite() -> Option<IDWriteFactory> {
    // SAFETY: plain factory creation.
    unsafe { DWriteCreateFactory::<IDWriteFactory>(DWRITE_FACTORY_TYPE_SHARED) }.ok()
}

/// Windows 11's icon font, or Windows 10's.
pub fn glyph_face() -> &'static str {
    static FACE: OnceLock<&'static str> = OnceLock::new();
    FACE.get_or_init(|| match dwrite() {
        Some(f) if family_exists(&f, "Segoe Fluent Icons") => "Segoe Fluent Icons",
        _ => "Segoe MDL2 Assets",
    })
}

fn text_face(factory: &IDWriteFactory) -> &'static str {
    if family_exists(factory, "Segoe UI Variable Text") { "Segoe UI Variable Text" } else { "Segoe UI" }
}

#[derive(Debug)]
pub struct Fonts {
    factory: IDWriteFactory,
    pub title: IDWriteTextFormat,
    pub body: IDWriteTextFormat,
    pub strong: IDWriteTextFormat,
    pub small: IDWriteTextFormat,
    pub header: IDWriteTextFormat,
    pub search: IDWriteTextFormat,
    pub glyph: IDWriteTextFormat,
    pub glyph_small: IDWriteTextFormat,
    pub initial: IDWriteTextFormat,
    /// Wraps over several lines (notes).
    pub note: IDWriteTextFormat,
}

impl Fonts {
    pub fn new() -> Result<Self, String> {
        let factory = dwrite().ok_or("DirectWrite is unavailable")?;
        let face = text_face(&factory);
        let make = |family: &str, weight: DWRITE_FONT_WEIGHT, size: f32, centered: bool| -> Result<IDWriteTextFormat, String> {
            // SAFETY: COM calls on DirectWrite objects created here.
            unsafe {
                let f = factory
                    .CreateTextFormat(&HSTRING::from(family), None, weight, DWRITE_FONT_STYLE_NORMAL, DWRITE_FONT_STRETCH_NORMAL, size, &HSTRING::from("en-us"))
                    .map_err(|e| e.message())?;
                let _ = f.SetWordWrapping(DWRITE_WORD_WRAPPING_NO_WRAP);
                let _ = f.SetParagraphAlignment(DWRITE_PARAGRAPH_ALIGNMENT_CENTER);
                if centered {
                    let _ = f.SetTextAlignment(DWRITE_TEXT_ALIGNMENT_CENTER);
                }
                if let Ok(sign) = factory.CreateEllipsisTrimmingSign(&f) {
                    let trimming = DWRITE_TRIMMING { granularity: DWRITE_TRIMMING_GRANULARITY_CHARACTER, delimiter: 0, delimiterCount: 0 };
                    let _ = f.SetTrimming(&trimming, &sign);
                }
                Ok(f)
            }
        };
        let glyphs = glyph_face();
        Ok(Self {
            title: make(face, DWRITE_FONT_WEIGHT_SEMI_BOLD, 14.0, false)?,
            body: make(face, DWRITE_FONT_WEIGHT_NORMAL, 14.0, false)?,
            strong: make(face, DWRITE_FONT_WEIGHT_SEMI_BOLD, 13.5, false)?,
            small: make(face, DWRITE_FONT_WEIGHT_NORMAL, 12.0, false)?,
            header: make(face, DWRITE_FONT_WEIGHT_SEMI_BOLD, 12.0, false)?,
            search: make(face, DWRITE_FONT_WEIGHT_NORMAL, 14.0, false)?,
            glyph: make(glyphs, DWRITE_FONT_WEIGHT_NORMAL, 16.0, true)?,
            glyph_small: make(glyphs, DWRITE_FONT_WEIGHT_NORMAL, 10.0, true)?,
            initial: make(face, DWRITE_FONT_WEIGHT_SEMI_BOLD, 15.0, true)?,
            note: {
                let f = make(face, DWRITE_FONT_WEIGHT_NORMAL, 13.0, false)?;
                // SAFETY: setting options on a format created here.
                unsafe {
                    let _ = f.SetWordWrapping(DWRITE_WORD_WRAPPING_WRAP);
                    let _ = f.SetParagraphAlignment(DWRITE_PARAGRAPH_ALIGNMENT_NEAR);
                }
                f
            },
            factory,
        })
    }

    /// Width of `text` in DIPs.
    pub fn width(&self, text: &str, format: &IDWriteTextFormat) -> f32 {
        let w: Vec<u16> = text.encode_utf16().collect();
        // SAFETY: COM calls on DirectWrite objects.
        unsafe {
            let Ok(layout) = self.factory.CreateTextLayout(&w, format, 10_000.0, 100.0) else { return 0.0 };
            let mut m = DWRITE_TEXT_METRICS::default();
            if layout.GetMetrics(&mut m).is_ok() { m.widthIncludingTrailingWhitespace } else { 0.0 }
        }
    }
}

/// What changes between frames.
#[derive(Debug, Clone, Copy)]
pub struct Frame<'a> {
    pub layout: &'a Layout,
    pub hover: Option<usize>,
    pub selected: Option<usize>,
    pub pressed: Option<usize>,
    pub query: &'a str,
    pub caret: bool,
    pub user_name: &'a str,
    pub picture: Option<&'a ID2D1Bitmap>,
    /// Windows draws an acrylic backdrop behind the window.
    pub backdrop: bool,
    /// The pointer is over the list's scroll bar (drawn wider) or dragging it.
    pub scrollbar_hot: bool,
}

fn d2(r: Rect) -> D2D_RECT_F {
    D2D_RECT_F { left: r.l, top: r.t, right: r.r, bottom: r.b }
}

struct Pen<'a> {
    rt: &'a ID2D1RenderTarget,
    brush: ID2D1SolidColorBrush,
}

impl Pen<'_> {
    fn fill(&self, r: Rect, c: Color) {
        // SAFETY: drawing calls on a render target between BeginDraw and EndDraw.
        unsafe {
            self.brush.SetColor(&c);
            self.rt.FillRectangle(&d2(r), &self.brush);
        }
    }
    fn round(&self, r: Rect, radius: f32, c: Color) {
        // SAFETY: as above.
        unsafe {
            self.brush.SetColor(&c);
            self.rt.FillRoundedRectangle(&D2D1_ROUNDED_RECT { rect: d2(r), radiusX: radius, radiusY: radius }, &self.brush);
        }
    }
    fn outline(&self, r: Rect, radius: f32, c: Color) {
        // SAFETY: as above.
        unsafe {
            self.brush.SetColor(&c);
            self.rt.DrawRoundedRectangle(&D2D1_ROUNDED_RECT { rect: d2(r), radiusX: radius, radiusY: radius }, &self.brush, 1.0, None);
        }
    }
    fn text(&self, s: &str, format: &IDWriteTextFormat, r: Rect, c: Color) {
        let w: Vec<u16> = s.encode_utf16().collect();
        // SAFETY: as above.
        unsafe {
            self.brush.SetColor(&c);
            self.rt.DrawText(
                &w,
                format,
                &d2(r),
                &self.brush,
                D2D1_DRAW_TEXT_OPTIONS_CLIP | D2D1_DRAW_TEXT_OPTIONS_ENABLE_COLOR_FONT,
                DWRITE_MEASURING_MODE_NATURAL,
            );
        }
    }
    fn bitmap(&self, b: &ID2D1Bitmap, r: Rect) {
        // SAFETY: as above.
        unsafe { self.rt.DrawBitmap(b, Some(&d2(r)), 1.0, D2D1_BITMAP_INTERPOLATION_MODE_LINEAR, None) };
    }
}

/// Draws one frame. `icon(target, dips)` supplies icons that are ready (others are drawn on a
/// later frame).
pub fn paint(rt: &ID2D1RenderTarget, fonts: &Fonts, pal: &Palette, f: &Frame, icon: &mut dyn FnMut(&str, f32) -> Option<ID2D1Bitmap>) -> Result<(), String> {
    // SAFETY: creating a brush on the target being drawn.
    let brush = unsafe { rt.CreateSolidColorBrush(&pal.text, None) }.map_err(|e| e.message())?;
    let pen = Pen { rt, brush };
    let full = Rect::new(0.0, 0.0, crate::layout::WIDTH, crate::layout::HEIGHT);
    // SAFETY: as in Pen.
    unsafe {
        if f.backdrop {
            rt.Clear(Some(&rgba(0, 0, 0, 0.0)));
        } else {
            rt.Clear(Some(&pal.solid));
        }
    }
    if f.backdrop {
        pen.fill(full, pal.tint);
    }

    // The places column, tinted with the accent colour as Windows XP's was blue.
    pen.round(PANEL, 8.0, pal.panel);
    // The footer band.
    pen.fill(FOOTER, pal.footer);
    pen.fill(Rect::new(FOOTER.l, FOOTER.t, FOOTER.r, FOOTER.t + 1.0), pal.divider);

    // Search box.
    pen.round(SEARCH_BOX, SEARCH_BOX.height() / 2.0, pal.search_fill);
    pen.outline(Rect::new(SEARCH_BOX.l + 0.5, SEARCH_BOX.t + 0.5, SEARCH_BOX.r - 0.5, SEARCH_BOX.b - 0.5), SEARCH_BOX.height() / 2.0, pal.search_border);
    pen.text("\u{E721}", &fonts.glyph, Rect::new(SEARCH_BOX.l + 10.0, SEARCH_BOX.t, SEARCH_BOX.l + 38.0, SEARCH_BOX.b), pal.secondary);
    let text_left = SEARCH_BOX.l + 42.0;
    let text_rect = Rect::new(text_left, SEARCH_BOX.t, SEARCH_BOX.r - 18.0, SEARCH_BOX.b);
    if f.query.is_empty() {
        pen.text("Search programs and files", &fonts.search, text_rect, pal.secondary);
    } else {
        pen.text(f.query, &fonts.search, text_rect, pal.text);
        pen.fill(Rect::new(SEARCH_BOX.l + 18.0, SEARCH_BOX.b - 2.0, SEARCH_BOX.r - 18.0, SEARCH_BOX.b), pal.accent);
    }
    if f.caret {
        let x = (text_left + fonts.width(f.query, &fonts.search)).min(text_rect.r);
        pen.fill(Rect::new(x, SEARCH_BOX.t + 10.0, x + 1.5, SEARCH_BOX.b - 10.0), pal.text);
    }

    let deco = |d: &Deco| match d {
        Deco::Separator(r) => pen.fill(*r, pal.divider),
        Deco::Header { text, rect } => pen.text(text, &fonts.header, *rect, pal.secondary),
        Deco::Note { text, rect } => pen.text(text, &fonts.note, *rect, pal.secondary),
    };
    for d in &f.layout.decos {
        deco(d);
    }
    let rows = &f.layout.rows;
    for (i, row) in rows.iter().enumerate().filter(|(_, r)| !r.scrolls) {
        draw_row(&pen, fonts, pal, f, icon, i, row);
    }
    if let Some(s) = f.layout.scroll {
        // SAFETY: a clip pushed and popped within this frame.
        unsafe { rt.PushAxisAlignedClip(&d2(s.view), D2D1_ANTIALIAS_MODE_ALIASED) };
        for d in &f.layout.list_decos {
            deco(d);
        }
        for (i, row) in rows.iter().enumerate().filter(|&(i, r)| r.scrolls && f.layout.visible(i)) {
            draw_row(&pen, fonts, pal, f, icon, i, row);
        }
        // SAFETY: as above.
        unsafe { rt.PopAxisAlignedClip() };
        // Windows 11's thin scroll bar, wider under the pointer.
        if let Some(t) = s.thumb() {
            let w = if f.scrollbar_hot { 6.0 } else { 3.0 };
            let c = Color { a: if f.scrollbar_hot { 0.55 } else { 0.35 }, ..pal.text };
            pen.round(Rect::new(t.r - 2.0 - w, t.t + 2.0, t.r - 2.0, t.b - 2.0), w / 2.0, c);
        }
    }

    // The user, as Windows 11 shows them at the foot of Start.
    let pic = Rect::new(USER.l, (USER.t + USER.b) / 2.0 - 16.0, USER.l + 32.0, (USER.t + USER.b) / 2.0 + 16.0);
    match f.picture {
        Some(b) => pen.bitmap(b, pic),
        None => {
            pen.round(pic, 16.0, pal.accent);
            let initial = f.user_name.chars().next().map(|c| c.to_uppercase().to_string()).unwrap_or_default();
            pen.text(&initial, &fonts.initial, pic, pal.on_accent);
        }
    }
    pen.text(f.user_name, &fonts.strong, Rect::new(pic.r + 12.0, USER.t, USER.r, USER.b), pal.text);

    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn draw_row(pen: &Pen, fonts: &Fonts, pal: &Palette, f: &Frame, icon: &mut dyn FnMut(&str, f32) -> Option<ID2D1Bitmap>, i: usize, row: &Row) {
    let r = row.rect;
    let highlight = if f.pressed == Some(i) {
        Some(pal.pressed)
    } else if f.hover == Some(i) || f.selected == Some(i) {
        Some(pal.hover)
    } else {
        None
    };
    if let Some(c) = highlight {
        pen.round(Rect::new(r.l, r.t + 1.0, r.r, r.b - 1.0), 4.0, c);
    }
    if f.selected == Some(i) && f.hover != Some(i) {
        // Keyboard focus: Windows 11 marks it with an accent bar.
        pen.round(Rect::new(r.l, r.t + r.height() / 2.0 - 8.0, r.l + 3.0, r.t + r.height() / 2.0 + 8.0), 1.5, pal.accent);
    }
    let pad = if matches!(row.style, Style::Place { .. }) { 10.0 } else { 12.0 } + row.indent;
    let icon_rect = Rect::new(r.l + pad, (r.t + r.b - row.icon_size) / 2.0, r.l + pad + row.icon_size, (r.t + r.b + row.icon_size) / 2.0);
    if let Some(g) = row.glyph {
        let (format, c) = if row.style == Style::Back { (&fonts.glyph_small, pal.accent) } else { (&fonts.glyph, pal.text) };
        pen.text(&g.to_string(), format, icon_rect, c);
    } else if let Some(target) = &row.icon
        && let Some(b) = icon(target, row.icon_size)
    {
        pen.bitmap(&b, icon_rect);
    }
    let text_l = if row.icon_size > 0.0 { icon_rect.r + 12.0 } else { r.l + 14.0 };
    let text_r = if row.chevron || row.expand.is_some() { r.r - 30.0 } else { r.r - 8.0 };
    let (format, color) = match row.style {
        Style::Pinned | Style::AllPrograms | Style::Back => (&fonts.title, pal.text),
        Style::Place { strong: true } => (&fonts.strong, pal.text),
        _ => (&fonts.body, pal.text),
    };
    match &row.subtitle {
        Some(sub) => {
            let mid = (r.t + r.b) / 2.0;
            pen.text(&row.title, format, Rect::new(text_l, mid - 19.0, text_r, mid + 1.0), color);
            pen.text(sub, &fonts.small, Rect::new(text_l, mid, text_r, mid + 17.0), pal.secondary);
        }
        None => pen.text(&row.title, format, Rect::new(text_l, r.t, text_r, r.b), color),
    }
    let marker = match row.expand {
        Some(true) => Some(("\u{E70D}", pal.secondary)),
        Some(false) => Some(("\u{E76C}", pal.secondary)),
        None if row.chevron => Some(("\u{E76C}", if row.style == Style::AllPrograms { pal.accent } else { pal.secondary })),
        None => None,
    };
    if let Some((g, c)) = marker {
        pen.text(g, &fonts.glyph_small, Rect::new(r.r - 30.0, r.t, r.r - 8.0, r.b), c);
    }
}

/// Makes pixels round, with a soft edge (the account picture).
pub fn round_mask(p: &mut crate::system::Pixels) {
    let (w, h) = (p.width as f32, p.height as f32);
    let (cx, cy, radius) = (w / 2.0, h / 2.0, w.min(h) / 2.0);
    for y in 0..p.height {
        for x in 0..p.width {
            let d = ((x as f32 + 0.5 - cx).powi(2) + (y as f32 + 0.5 - cy).powi(2)).sqrt();
            let k = (radius - d + 0.5).clamp(0.0, 1.0);
            if k < 1.0 {
                let i = ((y * p.width + x) * 4) as usize;
                for c in &mut p.data[i..i + 4] {
                    *c = (f32::from(*c) * k).round() as u8;
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn text_on_the_accent_stays_readable() {
        assert_eq!(palette(false, (255, 220, 0)).on_accent.r, 0.0);
        assert_eq!(palette(false, (0, 60, 140)).on_accent.r, 1.0);
        // Dark mode lightens accent text.
        assert!(palette(true, (0, 60, 140)).accent.b > palette(false, (0, 60, 140)).accent.b);
    }

    #[test]
    fn the_picture_mask_keeps_the_centre_and_clears_the_corners() {
        let mut p = crate::system::Pixels { width: 8, height: 8, data: vec![255; 8 * 8 * 4] };
        round_mask(&mut p);
        assert_eq!(&p.data[..4], &[0, 0, 0, 0]);
        let centre = ((4 * 8 + 4) * 4) as usize;
        assert_eq!(&p.data[centre..centre + 4], &[255, 255, 255, 255]);
    }
}
