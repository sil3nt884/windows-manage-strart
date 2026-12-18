//! Look and feel: light and dark palettes in the Windows 11 style, the fonts, the Mica backdrop
//! (title bar and navigation pane), and theming of the standard controls.
//!
//! The theme lives in a thread-local, apart from the application state, because controls ask
//! for colours (WM_CTLCOLOR*, WM_DRAWITEM) while that state may be busy (a dialog is open).

use std::cell::RefCell;
use std::collections::HashSet;

use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::Graphics::Dwm::{DWMSBT_MAINWINDOW, DWMWA_SYSTEMBACKDROP_TYPE, DWMWA_USE_IMMERSIVE_DARK_MODE, DwmExtendFrameIntoClientArea, DwmSetWindowAttribute};
use windows::Win32::Graphics::Gdi::{
    CreateFontW, CreateSolidBrush, DeleteObject, GetDC, GetTextFaceW, HBRUSH, HDC, HFONT, HGDIOBJ, ReleaseDC, SelectObject,
    SetBkColor, SetTextColor, CLEARTYPE_QUALITY, CLIP_DEFAULT_PRECIS, DEFAULT_CHARSET, DEFAULT_PITCH, FF_DONTCARE,
    FONT_CHARSET, FONT_CLIP_PRECISION, FONT_OUTPUT_PRECISION, FONT_QUALITY, OUT_DEFAULT_PRECIS,
};
use windows::Win32::System::Registry::{HKEY_CURRENT_USER, RRF_RT_REG_DWORD, RegGetValueW};
use windows::Win32::UI::Controls::{LVM_GETHEADER, LVM_SETBKCOLOR, LVM_SETTEXTBKCOLOR, LVM_SETTEXTCOLOR, MARGINS, SetWindowTheme};
use windows::Win32::Graphics::Gdi::{InvalidateRect, RDW_ALLCHILDREN, RDW_ERASE, RDW_FRAME, RDW_INVALIDATE, RedrawWindow};
use windows::Win32::UI::WindowsAndMessaging::{EnumChildWindows, GetClassNameW};
use windows::core::{BOOL, PCWSTR, w};

use crate::gui::{self, scale, wide};

/// Builds a COLORREF (0x00BBGGRR) from red, green and blue.
pub const fn rgb(r: u8, g: u8, b: u8) -> COLORREF {
    COLORREF((r as u32) | ((g as u32) << 8) | ((b as u32) << 16))
}

pub const fn red(c: COLORREF) -> u8 {
    (c.0 & 0xFF) as u8
}
pub const fn green(c: COLORREF) -> u8 {
    ((c.0 >> 8) & 0xFF) as u8
}
pub const fn blue(c: COLORREF) -> u8 {
    ((c.0 >> 16) & 0xFF) as u8
}

/// Mixes `a` towards `b` by `t` (0 = a, 1 = b).
pub fn mix(a: COLORREF, b: COLORREF, t: f32) -> COLORREF {
    let m = |x: u8, y: u8| (f32::from(x) + (f32::from(y) - f32::from(x)) * t).round().clamp(0.0, 255.0) as u8;
    rgb(m(red(a), red(b)), m(green(a), green(b)), m(blue(a), blue(b)))
}

/// Relative luminance (WCAG 2).
pub fn luminance(c: COLORREF) -> f32 {
    let lin = |v: u8| {
        let s = f32::from(v) / 255.0;
        if s <= 0.03928 { s / 12.92 } else { ((s + 0.055) / 1.055).powf(2.4) }
    };
    0.2126 * lin(red(c)) + 0.7152 * lin(green(c)) + 0.0722 * lin(blue(c))
}

/// Contrast ratio between two colours (1 to 21).
pub fn contrast(a: COLORREF, b: COLORREF) -> f32 {
    let (x, y) = (luminance(a), luminance(b));
    let (hi, lo) = if x > y { (x, y) } else { (y, x) };
    (hi + 0.05) / (lo + 0.05)
}

/// Black or white, whichever reads better on `background`.
pub fn text_on(background: COLORREF) -> COLORREF {
    let (white, black) = (rgb(255, 255, 255), rgb(0, 0, 0));
    if contrast(white, background) >= contrast(black, background) { white } else { black }
}

/// The accent colour stored by Windows (`HKCU\Software\Microsoft\Windows\DWM\AccentColor`, a
/// 0xAABBGGRR value) as a COLORREF.
pub fn accent_from_dword(value: u32) -> COLORREF {
    COLORREF(value & 0x00FF_FFFF)
}

/// The theme the user picked: follow Windows, or always light or dark.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Mode {
    #[default]
    System,
    Light,
    Dark,
}

impl Mode {
    pub const SETTING: &'static str = "ui.theme";

    pub fn parse(s: &str) -> Self {
        match s {
            "light" => Self::Light,
            "dark" => Self::Dark,
            _ => Self::System,
        }
    }

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::System => "system",
            Self::Light => "light",
            Self::Dark => "dark",
        }
    }

    /// The next mode for the theme button: System, Light, Dark, System…
    pub const fn next(self) -> Self {
        match self {
            Self::System => Self::Light,
            Self::Light => Self::Dark,
            Self::Dark => Self::System,
        }
    }

    pub const fn label(self) -> &'static str {
        match self {
            Self::System => "Theme: as Windows",
            Self::Light => "Theme: light",
            Self::Dark => "Theme: dark",
        }
    }

    pub const fn glyph(self) -> char {
        match self {
            Self::System => '\u{E790}',
            Self::Light => '\u{E706}',
            Self::Dark => '\u{E708}',
        }
    }

    pub fn is_dark(self, system_dark: bool) -> bool {
        match self {
            Self::System => system_dark,
            Self::Light => false,
            Self::Dark => true,
        }
    }
}

/// Every colour the interface uses.
#[derive(Debug, Clone, Copy)]
pub struct Palette {
    pub dark: bool,
    /// Page background.
    pub content: COLORREF,
    /// Navigation pane when Mica is unavailable.
    pub sidebar: COLORREF,
    /// Lists, edit boxes and other surfaces.
    pub surface: COLORREF,
    pub border: COLORREF,
    pub text: COLORREF,
    pub text_secondary: COLORREF,
    pub text_disabled: COLORREF,
    pub button: COLORREF,
    pub button_hover: COLORREF,
    pub button_pressed: COLORREF,
    pub button_border: COLORREF,
    /// Translucent fill for navigation items: the colour and its opacity for hover and selection.
    pub subtle: COLORREF,
    pub subtle_hover: f32,
    pub subtle_selected: f32,
    pub accent: COLORREF,
    pub accent_text: COLORREF,
    pub danger: COLORREF,
    pub danger_text: COLORREF,
    pub success: COLORREF,
}

impl Palette {
    pub fn new(dark: bool, system_accent: COLORREF) -> Self {
        if dark {
            // Dark surfaces need a lighter accent to keep contrast for filled buttons.
            let accent = if luminance(system_accent) < 0.25 { mix(system_accent, rgb(255, 255, 255), 0.45) } else { system_accent };
            let danger = rgb(255, 153, 164);
            Self {
                dark,
                content: rgb(32, 32, 32),
                sidebar: rgb(32, 32, 32),
                surface: rgb(43, 43, 43),
                border: rgb(60, 60, 60),
                text: rgb(255, 255, 255),
                text_secondary: rgb(200, 200, 200),
                text_disabled: rgb(120, 120, 120),
                button: rgb(55, 55, 55),
                button_hover: rgb(62, 62, 62),
                button_pressed: rgb(48, 48, 48),
                button_border: rgb(70, 70, 70),
                subtle: rgb(255, 255, 255),
                subtle_hover: 0.06,
                subtle_selected: 0.09,
                accent,
                accent_text: text_on(accent),
                danger,
                danger_text: text_on(danger),
                success: rgb(108, 203, 95),
            }
        } else {
            // Light surfaces need a dark enough accent for white text.
            let accent = if contrast(system_accent, rgb(255, 255, 255)) < 4.5 { mix(system_accent, rgb(0, 0, 0), 0.35) } else { system_accent };
            let danger = rgb(196, 43, 28);
            Self {
                dark,
                content: rgb(249, 249, 249),
                sidebar: rgb(240, 240, 240),
                surface: rgb(255, 255, 255),
                border: rgb(229, 229, 229),
                text: rgb(26, 26, 26),
                text_secondary: rgb(96, 96, 96),
                text_disabled: rgb(160, 160, 160),
                button: rgb(254, 254, 254),
                button_hover: rgb(246, 246, 246),
                button_pressed: rgb(240, 240, 240),
                button_border: rgb(214, 214, 214),
                subtle: rgb(0, 0, 0),
                subtle_hover: 0.04,
                subtle_selected: 0.06,
                accent,
                accent_text: text_on(accent),
                danger,
                danger_text: text_on(danger),
                success: rgb(15, 123, 15),
            }
        }
    }
}

/// Fonts at the window's DPI.
#[derive(Debug, Clone, Copy, Default)]
pub struct Fonts {
    pub body: HFONT,
    pub strong: HFONT,
    pub small: HFONT,
    pub title: HFONT,
    pub icons: HFONT,
    pub icons_large: HFONT,
}

#[derive(Debug)]
pub struct Theme {
    pub mode: Mode,
    pub palette: Palette,
    pub fonts: Fonts,
    pub dpi: u32,
    /// Mica is drawn behind the navigation pane (Windows 11).
    pub mica: bool,
    content_brush: HBRUSH,
    surface_brush: HBRUSH,
    secondary_labels: HashSet<isize>,
    title_labels: HashSet<isize>,
    strong_labels: HashSet<isize>,
    /// Rectangles (client coordinates of the main window) drawn as bordered cards.
    pub cards: Vec<RECT>,
}

thread_local! {
    static THEME: RefCell<Option<Theme>> = const { RefCell::new(None) };
}

/// Width of the navigation pane at 96 DPI.
pub const SIDEBAR: i32 = 240;

/// The current palette (a light default before the window exists).
pub fn palette() -> Palette {
    THEME.with(|t| t.borrow().as_ref().map(|t| t.palette)).unwrap_or_else(|| Palette::new(false, default_accent()))
}

pub fn fonts() -> Fonts {
    THEME.with(|t| t.borrow().as_ref().map(|t| t.fonts)).unwrap_or_default()
}

pub fn mica() -> bool {
    THEME.with(|t| t.borrow().as_ref().is_some_and(|t| t.mica))
}

pub fn mode() -> Mode {
    THEME.with(|t| t.borrow().as_ref().map_or(Mode::System, |t| t.mode))
}

pub fn dpi() -> u32 {
    THEME.with(|t| t.borrow().as_ref().map_or(96, |t| t.dpi))
}

pub fn set_cards(cards: Vec<RECT>) {
    THEME.with(|t| {
        if let Some(t) = t.borrow_mut().as_mut() {
            t.cards = cards;
        }
    });
}

pub fn cards() -> Vec<RECT> {
    THEME.with(|t| t.borrow().as_ref().map(|t| t.cards.clone()).unwrap_or_default())
}

/// Marks a label as secondary text (status lines).
pub fn mark_secondary(h: HWND) {
    THEME.with(|t| {
        if let Some(t) = t.borrow_mut().as_mut() {
            t.secondary_labels.insert(h.0 as isize);
        }
    });
}

/// Marks a label as a page title.
pub fn mark_title(h: HWND) {
    THEME.with(|t| {
        if let Some(t) = t.borrow_mut().as_mut() {
            t.title_labels.insert(h.0 as isize);
        }
    });
}

/// Marks a label as a section heading (semibold).
pub fn mark_strong(h: HWND) {
    THEME.with(|t| {
        if let Some(t) = t.borrow_mut().as_mut() {
            t.strong_labels.insert(h.0 as isize);
        }
    });
}

fn is_strong(h: HWND) -> bool {
    THEME.with(|t| t.borrow().as_ref().is_some_and(|t| t.strong_labels.contains(&(h.0 as isize))))
}

pub fn is_title(h: HWND) -> bool {
    THEME.with(|t| t.borrow().as_ref().is_some_and(|t| t.title_labels.contains(&(h.0 as isize))))
}

const DEFAULT_ACCENT: COLORREF = rgb(0, 95, 184);

fn default_accent() -> COLORREF {
    DEFAULT_ACCENT
}

fn read_dword(key: PCWSTR, value: PCWSTR) -> Option<u32> {
    let mut data = 0u32;
    let mut size = size_of::<u32>() as u32;
    // SAFETY: a DWORD-sized out-parameter with its size.
    let r = unsafe { RegGetValueW(HKEY_CURRENT_USER, key, value, RRF_RT_REG_DWORD, None, Some((&mut data as *mut u32).cast()), Some(&mut size)) };
    r.is_ok().then_some(data)
}

/// Whether Windows is set to dark mode for applications.
pub fn system_prefers_dark() -> bool {
    read_dword(w!(r"Software\Microsoft\Windows\CurrentVersion\Themes\Personalize"), w!("AppsUseLightTheme")) == Some(0)
}

fn system_accent() -> COLORREF {
    read_dword(w!(r"Software\Microsoft\Windows\DWM"), w!("AccentColor")).map_or(DEFAULT_ACCENT, accent_from_dword)
}

fn face_available(face: &str) -> bool {
    let f = make_font(face, 12, 400);
    if f.is_invalid() {
        return false;
    }
    // SAFETY: a screen DC, released below; the font is deleted after use.
    unsafe {
        let dc = GetDC(None);
        let old = SelectObject(dc, HGDIOBJ(f.0));
        let mut buf = [0u16; 64];
        let n = GetTextFaceW(dc, Some(&mut buf));
        SelectObject(dc, old);
        ReleaseDC(None, dc);
        let _ = DeleteObject(HGDIOBJ(f.0));
        n > 0 && String::from_utf16_lossy(&buf[..(n as usize).saturating_sub(1)]).eq_ignore_ascii_case(face)
    }
}

fn make_font(face: &str, pixel_height: i32, weight: i32) -> HFONT {
    let face = wide(face);
    // SAFETY: plain font creation; the name outlives the call.
    unsafe {
        CreateFontW(
            -pixel_height,
            0,
            0,
            0,
            weight,
            0,
            0,
            0,
            FONT_CHARSET(DEFAULT_CHARSET.0),
            FONT_OUTPUT_PRECISION(OUT_DEFAULT_PRECIS.0),
            FONT_CLIP_PRECISION(CLIP_DEFAULT_PRECIS.0),
            FONT_QUALITY(CLEARTYPE_QUALITY.0),
            (DEFAULT_PITCH.0 | FF_DONTCARE.0) as u32,
            PCWSTR(face.as_ptr()),
        )
    }
}

fn build_fonts(dpi: u32) -> Fonts {
    let text = if face_available("Segoe UI Variable Text") { "Segoe UI Variable Text" } else { "Segoe UI" };
    let display = if face_available("Segoe UI Variable Display") { "Segoe UI Variable Display" } else { "Segoe UI" };
    let icons = if face_available("Segoe Fluent Icons") { "Segoe Fluent Icons" } else { "Segoe MDL2 Assets" };
    let s = |v: i32| scale(v, dpi);
    Fonts {
        body: make_font(text, s(14), 400),
        strong: make_font(text, s(14), 600),
        small: make_font(text, s(12), 400),
        title: make_font(display, s(28), 600),
        icons: make_font(icons, s(16), 400),
        icons_large: make_font(icons, s(20), 400),
    }
}

fn delete_fonts(f: &Fonts) {
    for h in [f.body, f.strong, f.small, f.title, f.icons, f.icons_large] {
        if !h.is_invalid() {
            // SAFETY: fonts this module created; controls were switched to new fonts first.
            unsafe {
                let _ = DeleteObject(HGDIOBJ(h.0));
            }
        }
    }
}

/// Creates (or rebuilds) the theme for `main` and applies it to the window and its controls.
pub fn apply(main: HWND, mode: Mode, dpi: u32) {
    let palette = Palette::new(mode.is_dark(system_prefers_dark()), system_accent());
    let fonts = build_fonts(dpi);
    let mica = enable_mica(main, palette.dark, dpi);
    // SAFETY: brushes owned by the theme, deleted when replaced.
    let (content_brush, surface_brush) = unsafe { (CreateSolidBrush(palette.content), CreateSolidBrush(palette.surface)) };
    let old = THEME.with(|t| {
        let mut slot = t.borrow_mut();
        let (secondary_labels, title_labels, strong_labels, cards) = slot
            .as_mut()
            .map(|o| {
                (std::mem::take(&mut o.secondary_labels), std::mem::take(&mut o.title_labels), std::mem::take(&mut o.strong_labels), std::mem::take(&mut o.cards))
            })
            .unwrap_or_default();
        slot.replace(Theme { mode, palette, fonts, dpi, mica, content_brush, surface_brush, secondary_labels, title_labels, strong_labels, cards })
    });
    restyle(main);
    if let Some(old) = old {
        delete_fonts(&old.fonts);
        // SAFETY: the old brushes are no longer handed out.
        unsafe {
            let _ = DeleteObject(HGDIOBJ(old.content_brush.0));
            let _ = DeleteObject(HGDIOBJ(old.surface_brush.0));
        }
    }
}

/// Applies the current theme to every control of `main` and repaints it.
pub fn restyle(main: HWND) {
    theme_children(main, &palette(), &fonts());
    // SAFETY: valid window.
    unsafe {
        let _ = RedrawWindow(Some(main), None, None, RDW_INVALIDATE | RDW_ERASE | RDW_FRAME | RDW_ALLCHILDREN);
    }
}

/// Dark title bar when dark; Mica behind the title bar and navigation pane where Windows offers
/// it (Windows 11 22H2 and later). Returns whether Mica is on.
fn enable_mica(hwnd: HWND, dark: bool, dpi: u32) -> bool {
    let dark_flag = BOOL::from(dark);
    let backdrop = DWMSBT_MAINWINDOW;
    // SAFETY: documented attributes with correctly sized values.
    unsafe {
        let _ = DwmSetWindowAttribute(hwnd, DWMWA_USE_IMMERSIVE_DARK_MODE, (&dark_flag as *const BOOL).cast(), size_of::<BOOL>() as u32);
        let mica = DwmSetWindowAttribute(hwnd, DWMWA_SYSTEMBACKDROP_TYPE, &backdrop as *const _ as *const core::ffi::c_void, size_of_val(&backdrop) as u32).is_ok();
        let margins = MARGINS { cxLeftWidth: if mica { scale(SIDEBAR, dpi) } else { 0 }, ..Default::default() };
        let _ = DwmExtendFrameIntoClientArea(hwnd, &margins);
        mica
    }
}

/// Keeps the Mica area in step with a DPI change.
pub fn update_frame(hwnd: HWND) {
    if mica() {
        let margins = MARGINS { cxLeftWidth: scale(SIDEBAR, dpi()), ..Default::default() };
        // SAFETY: valid window.
        unsafe {
            let _ = DwmExtendFrameIntoClientArea(hwnd, &margins);
        }
    }
}

fn class_of(h: HWND) -> String {
    let mut buf = [0u16; 64];
    // SAFETY: buffer with its length.
    let n = unsafe { GetClassNameW(h, &mut buf) };
    String::from_utf16_lossy(&buf[..n.max(0) as usize])
}

struct ThemeArgs {
    palette: Palette,
    fonts: Fonts,
}

unsafe extern "system" fn theme_child(h: HWND, lparam: LPARAM) -> BOOL {
    // SAFETY: lparam is the ThemeArgs passed by theme_children, alive for the enumeration.
    let args = unsafe { &*(lparam.0 as *const ThemeArgs) };
    let p = &args.palette;
    let set = |app: PCWSTR| {
        // SAFETY: valid window; static theme names.
        unsafe {
            let _ = SetWindowTheme(h, app, PCWSTR::null());
        }
    };
    match class_of(h).as_str() {
        "SysListView32" => {
            set(if p.dark { w!("DarkMode_Explorer") } else { w!("Explorer") });
            gui::send(h, LVM_SETBKCOLOR, 0, p.surface.0 as isize);
            gui::send(h, LVM_SETTEXTBKCOLOR, 0, p.surface.0 as isize);
            gui::send(h, LVM_SETTEXTCOLOR, 0, p.text.0 as isize);
            let header = HWND(gui::send(h, LVM_GETHEADER, 0, 0).0 as *mut _);
            if !header.is_invalid() {
                // SAFETY: the ListView's own header.
                unsafe {
                    let _ = SetWindowTheme(header, if p.dark { w!("DarkMode_ItemsView") } else { w!("ItemsView") }, PCWSTR::null());
                }
                gui::set_font(header, args.fonts.body);
            }
            gui::set_font(h, args.fonts.body);
        }
        "Edit" | "ComboBox" => {
            set(if p.dark { w!("DarkMode_CFD") } else { PCWSTR::null() });
            gui::set_font(h, args.fonts.body);
        }
        "Static" => {
            let f = if is_title(h) {
                args.fonts.title
            } else if is_strong(h) {
                args.fonts.strong
            } else {
                args.fonts.body
            };
            gui::set_font(h, f);
        }
        "Button" => gui::set_font(h, args.fonts.body),
        _ => {}
    }
    // SAFETY: valid window.
    unsafe {
        let _ = InvalidateRect(Some(h), None, true);
    }
    BOOL(1)
}

fn theme_children(main: HWND, palette: &Palette, fonts: &Fonts) {
    let args = ThemeArgs { palette: *palette, fonts: *fonts };
    // SAFETY: the callback only uses `args` during the call.
    unsafe {
        let _ = EnumChildWindows(Some(main), Some(theme_child), LPARAM(&args as *const ThemeArgs as isize));
    }
}

/// Answers WM_CTLCOLORSTATIC / WM_CTLCOLOREDIT / WM_CTLCOLORLISTBOX.
pub fn control_color(msg: u32, wparam: WPARAM, lparam: LPARAM) -> Option<LRESULT> {
    use windows::Win32::UI::WindowsAndMessaging::{WM_CTLCOLOREDIT, WM_CTLCOLORLISTBOX, WM_CTLCOLORSTATIC};
    let dc = HDC(wparam.0 as *mut _);
    let control = HWND(lparam.0 as *mut _);
    THEME.with(|t| {
        let t = t.borrow();
        let t = t.as_ref()?;
        let p = &t.palette;
        // SAFETY: the DC the control is painting with.
        unsafe {
            match msg {
                WM_CTLCOLORSTATIC => {
                    let secondary = t.secondary_labels.contains(&(control.0 as isize));
                    SetTextColor(dc, if secondary { p.text_secondary } else { p.text });
                    SetBkColor(dc, p.content);
                    Some(LRESULT(t.content_brush.0 as isize))
                }
                WM_CTLCOLOREDIT | WM_CTLCOLORLISTBOX => {
                    SetTextColor(dc, p.text);
                    SetBkColor(dc, p.surface);
                    Some(LRESULT(t.surface_brush.0 as isize))
                }
                _ => None,
            }
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn colours_round_trip_and_mix() {
        let c = rgb(10, 20, 30);
        assert_eq!((red(c), green(c), blue(c)), (10, 20, 30));
        assert_eq!(mix(rgb(0, 0, 0), rgb(255, 255, 255), 0.5), rgb(128, 128, 128));
        assert_eq!(accent_from_dword(0xFF_B8_5F_00), rgb(0x00, 0x5F, 0xB8));
    }

    #[test]
    fn text_is_readable_on_every_palette_and_accent() {
        let accents = [rgb(0, 95, 184), rgb(255, 185, 0), rgb(16, 124, 16), rgb(232, 17, 35), rgb(0, 0, 0), rgb(255, 255, 255), rgb(136, 23, 152)];
        for dark in [false, true] {
            for a in accents {
                let p = Palette::new(dark, a);
                assert!(contrast(p.text, p.content) >= 7.0, "body text, dark={dark}");
                assert!(contrast(p.text, p.surface) >= 7.0, "list text, dark={dark}");
                assert!(contrast(p.text_secondary, p.content) >= 4.5, "secondary text, dark={dark}");
                assert!(contrast(p.accent_text, p.accent) >= 4.5, "primary button, dark={dark}, accent={a:?}");
                assert!(contrast(p.danger_text, p.danger) >= 4.5, "danger button, dark={dark}");
                assert!(contrast(p.text, p.button) >= 7.0, "button text, dark={dark}");
            }
        }
    }

    #[test]
    fn theme_modes_cycle_and_persist() {
        let mut m = Mode::System;
        let mut seen = Vec::new();
        for _ in 0..3 {
            seen.push(m);
            assert_eq!(Mode::parse(m.as_str()), m);
            m = m.next();
        }
        assert_eq!(m, Mode::System);
        assert_eq!(seen, [Mode::System, Mode::Light, Mode::Dark]);
        assert_eq!(Mode::parse("anything else"), Mode::System);
        assert!(Mode::System.is_dark(true) && !Mode::System.is_dark(false));
        assert!(Mode::Dark.is_dark(false) && !Mode::Light.is_dark(true));
    }
}
