//! Owner-drawn buttons in the Windows 11 style: command buttons with an icon, filled primary and
//! danger buttons, navigation items, on/off switches and the scope badge.
//!
//! They stay real BUTTON controls (keyboard, focus, BN_CLICKED and screen readers keep working);
//! only the drawing is ours. Drawing goes through a 32-bit buffer with correct alpha, so the
//! navigation items look right on the Mica backdrop.

use std::cell::RefCell;
use std::collections::HashMap;

use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, RECT, SIZE, WPARAM};
use windows::Win32::Graphics::Gdi::{
    DT_END_ELLIPSIS, DT_LEFT, DT_PATH_ELLIPSIS, DT_NOPREFIX, DT_SINGLELINE, DT_VCENTER, DT_CENTER, DRAW_TEXT_FORMAT, GetDC, GetTextExtentPoint32W,
    HDC, HFONT, HGDIOBJ, InvalidateRect, RGBQUAD, ReleaseDC, SelectObject,
};
use windows::Win32::UI::Controls::{
    BP_BUFFERFORMAT, BPBF_TOPDOWNDIB, BeginBufferedPaint, CloseThemeData, DRAWITEMSTRUCT, DTT_COMPOSITED, DTT_TEXTCOLOR,
    DTTOPTS, DrawThemeTextEx, EndBufferedPaint, GetBufferedPaintBits, ODS_DISABLED, ODS_FOCUS, ODS_NOFOCUSRECT, ODS_SELECTED,
    OpenThemeData, BP_PAINTPARAMS,
};
use windows::Win32::UI::Input::KeyboardAndMouse::{TME_LEAVE, TRACKMOUSEEVENT, TrackMouseEvent};
use windows::Win32::UI::Shell::{DefSubclassProc, RemoveWindowSubclass, SetWindowSubclass};
use windows::Win32::UI::WindowsAndMessaging::{
    BS_OWNERDRAW, WM_ERASEBKGND, WM_MOUSEMOVE, WM_NCDESTROY, WINDOW_STYLE, WS_TABSTOP,
};
use windows::core::w;

use crate::gui::{self, scale};
use crate::theme::{self, Palette};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Style {
    /// Neutral command button with a border.
    Normal,
    /// Filled with the accent colour: the main action of a page.
    Primary,
    /// Filled red: an action that removes something.
    Danger,
    /// Navigation item on the side pane.
    Nav,
    /// Borderless item on the side pane (scope badge, theme).
    Subtle,
    /// On/off switch with a label.
    Switch,
}

#[derive(Debug, Clone)]
struct Widget {
    glyph: Option<char>,
    style: Style,
    selected: bool,
    hover: bool,
}

thread_local! {
    static WIDGETS: RefCell<HashMap<isize, Widget>> = RefCell::new(HashMap::new());
}

const SUBCLASS_ID: usize = 0x574D_4254; // "WMBT"
const WM_MOUSELEAVE: u32 = 0x02A3;

/// Creates an owner-drawn button.
pub fn button(parent: HWND, text: &str, id: u16, glyph: Option<char>, style: Style) -> HWND {
    let h = gui::create_control(parent, windows::Win32::UI::Controls::WC_BUTTONW, text, WS_TABSTOP | WINDOW_STYLE(BS_OWNERDRAW as u32), id);
    WIDGETS.with(|w| w.borrow_mut().insert(h.0 as isize, Widget { glyph, style, selected: false, hover: false }));
    // SAFETY: subclassing our own control; removed on WM_NCDESTROY.
    unsafe {
        let _ = SetWindowSubclass(h, Some(subclass_proc), SUBCLASS_ID, 0);
    }
    h
}

fn with_widget<R>(h: HWND, f: impl FnOnce(&mut Widget) -> R) -> Option<R> {
    WIDGETS.with(|w| w.borrow_mut().get_mut(&(h.0 as isize)).map(f))
}

pub fn is_widget(h: HWND) -> bool {
    WIDGETS.with(|w| w.borrow().contains_key(&(h.0 as isize)))
}

/// Selected state: the current page for navigation items, "on" for switches.
pub fn set_selected(h: HWND, on: bool) {
    if with_widget(h, |w| std::mem::replace(&mut w.selected, on) != on) == Some(true) {
        invalidate(h);
    }
}

pub fn is_selected(h: HWND) -> Option<bool> {
    with_widget(h, |w| w.selected)
}

pub fn set_glyph(h: HWND, glyph: Option<char>) {
    with_widget(h, |w| w.glyph = glyph);
    invalidate(h);
}

/// Flips a switch when it is clicked. Returns whether `h` is a switch.
pub fn clicked(h: HWND) -> bool {
    let flipped = with_widget(h, |w| {
        if w.style == Style::Switch {
            w.selected = !w.selected;
            true
        } else {
            false
        }
    }) == Some(true);
    if flipped {
        invalidate(h);
    }
    flipped
}

fn invalidate(h: HWND) {
    // SAFETY: valid window.
    unsafe {
        let _ = InvalidateRect(Some(h), None, false);
    }
}

unsafe extern "system" fn subclass_proc(h: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM, _id: usize, _data: usize) -> LRESULT {
    match msg {
        WM_MOUSEMOVE => {
            if with_widget(h, |w| !std::mem::replace(&mut w.hover, true)) == Some(true) {
                let mut tme = TRACKMOUSEEVENT { cbSize: size_of::<TRACKMOUSEEVENT>() as u32, dwFlags: TME_LEAVE, hwndTrack: h, dwHoverTime: 0 };
                // SAFETY: a correctly sized structure for our own window.
                unsafe {
                    let _ = TrackMouseEvent(&mut tme);
                }
                invalidate(h);
            }
        }
        WM_MOUSELEAVE => {
            with_widget(h, |w| w.hover = false);
            invalidate(h);
        }
        WM_ERASEBKGND => return LRESULT(1),
        WM_NCDESTROY => {
            WIDGETS.with(|w| w.borrow_mut().remove(&(h.0 as isize)));
            // SAFETY: removing the subclass installed in `button`.
            unsafe {
                let _ = RemoveWindowSubclass(h, Some(subclass_proc), SUBCLASS_ID);
            }
        }
        _ => {}
    }
    // SAFETY: default processing for the subclassed control.
    unsafe { DefSubclassProc(h, msg, wparam, lparam) }
}

/// The width a button needs for its text and icon, in pixels.
pub fn preferred_width(h: HWND) -> i32 {
    let dpi = theme::dpi();
    let s = |v: i32| scale(v, dpi);
    let text = gui::text(h);
    let (glyph, style) = with_widget(h, |w| (w.glyph, w.style)).unwrap_or((None, Style::Normal));
    let fonts = theme::fonts();
    let mut width = measure(h, fonts.body, &text) + s(24);
    if glyph.is_some() && !text.is_empty() {
        width += s(16 + 8);
    } else if glyph.is_some() {
        width = s(36);
    }
    if style == Style::Switch {
        width += s(40 + 10);
    }
    width
}

fn measure(h: HWND, font: HFONT, text: &str) -> i32 {
    let w: Vec<u16> = text.encode_utf16().collect();
    // SAFETY: a window DC, released below.
    unsafe {
        let dc = GetDC(Some(h));
        let old = SelectObject(dc, HGDIOBJ(font.0));
        let mut size = SIZE::default();
        let _ = GetTextExtentPoint32W(dc, &w, &mut size);
        SelectObject(dc, old);
        ReleaseDC(Some(h), dc);
        size.cx
    }
}

/// Places items of the given widths left to right, wrapping to a new line when the next one does
/// not fit in `max_width`. Returns each item's position and the bottom of the last line.
pub fn flow(widths: &[i32], x: i32, y: i32, max_width: i32, height: i32, gap: i32) -> (Vec<(i32, i32)>, i32) {
    let mut out = Vec::with_capacity(widths.len());
    let (mut cx, mut cy) = (x, y);
    for &w in widths {
        if cx > x && cx + w > x + max_width {
            cx = x;
            cy += height + gap;
        }
        out.push((cx, cy));
        cx += w + gap;
    }
    let bottom = if widths.is_empty() { y } else { cy + height };
    (out, bottom)
}

// ---------------------------------------------------------------------------------------------
// Pixels

/// How much of the pixel at (`px`, `py`) (its centre at +0.5) a rounded rectangle covers, 0 to 1.
pub fn round_rect_coverage(px: i32, py: i32, left: f32, top: f32, right: f32, bottom: f32, radius: f32) -> f32 {
    let (x, y) = (px as f32 + 0.5, py as f32 + 0.5);
    let r = radius.min((right - left) / 2.0).min((bottom - top) / 2.0).max(0.0);
    // Distance outside the shape, using the corner circle where it applies.
    let cx = x.clamp(left + r, right - r);
    let cy = y.clamp(top + r, bottom - r);
    let (dx, dy) = (x - cx, y - cy);
    let outside = if r > 0.0 && (dx != 0.0 || dy != 0.0) {
        (dx * dx + dy * dy).sqrt() - r
    } else {
        // Inside the straight parts: distance to the nearest edge, negative inside.
        let d = [left - x, x - right, top - y, y - bottom];
        d.into_iter().fold(f32::MIN, f32::max)
    };
    (0.5 - outside).clamp(0.0, 1.0)
}

/// Blends `color` at `alpha` over a premultiplied BGRA pixel.
pub fn blend(px: &mut RGBQUAD, color: COLORREF, alpha: f32) {
    if alpha <= 0.0 {
        return;
    }
    let a = alpha.min(1.0);
    let keep = 1.0 - a;
    let mixc = |src: u8, dst: u8| (f32::from(src) * a + f32::from(dst) * keep).round().min(255.0) as u8;
    px.rgbRed = mixc(theme::red(color), px.rgbRed);
    px.rgbGreen = mixc(theme::green(color), px.rgbGreen);
    px.rgbBlue = mixc(theme::blue(color), px.rgbBlue);
    px.rgbReserved = (255.0 * a + f32::from(px.rgbReserved) * keep).round().min(255.0) as u8;
}

struct Canvas<'a> {
    px: &'a mut [RGBQUAD],
    stride: usize,
    w: i32,
    h: i32,
}

impl Canvas<'_> {
    fn fill_all(&mut self, color: COLORREF) {
        for y in 0..self.h {
            for x in 0..self.w {
                let p = &mut self.px[y as usize * self.stride + x as usize];
                *p = RGBQUAD { rgbBlue: theme::blue(color), rgbGreen: theme::green(color), rgbRed: theme::red(color), rgbReserved: 255 };
            }
        }
    }

    fn clear(&mut self) {
        for y in 0..self.h {
            for x in 0..self.w {
                self.px[y as usize * self.stride + x as usize] = RGBQUAD::default();
            }
        }
    }

    /// A rounded rectangle; with `ring`, only a band of that width inside its edge.
    fn round_rect(&mut self, r: (f32, f32, f32, f32), radius: f32, color: COLORREF, alpha: f32, ring: Option<f32>) {
        let (l, t, rt, b) = r;
        let (x0, y0) = ((l.floor() as i32).max(0), (t.floor() as i32).max(0));
        let (x1, y1) = ((rt.ceil() as i32).min(self.w), (b.ceil() as i32).min(self.h));
        for y in y0..y1 {
            for x in x0..x1 {
                let mut c = round_rect_coverage(x, y, l, t, rt, b, radius);
                if let Some(width) = ring {
                    c -= round_rect_coverage(x, y, l + width, t + width, rt - width, b - width, (radius - width).max(0.0));
                }
                if c > 0.0 {
                    blend(&mut self.px[y as usize * self.stride + x as usize], color, c * alpha);
                }
            }
        }
    }
}

// ---------------------------------------------------------------------------------------------
// Drawing

/// Whether a control sits on the navigation pane (whose background is Mica or the pane colour).
fn in_side_pane(h: HWND) -> bool {
    use windows::Win32::Foundation::POINT;
    use windows::Win32::Graphics::Gdi::MapWindowPoints;
    use windows::Win32::UI::WindowsAndMessaging::{GetParent, GetWindowRect};
    let mut r = RECT::default();
    // SAFETY: plain queries on our own control; the point is mapped from screen to parent.
    unsafe {
        let Ok(parent) = GetParent(h) else { return false };
        if GetWindowRect(h, &mut r).is_err() {
            return false;
        }
        let mut pts = [POINT { x: r.left, y: r.top }];
        MapWindowPoints(None, Some(parent), &mut pts);
        pts[0].x < gui::scale(theme::SIDEBAR, theme::dpi())
    }
}

/// Draws an owner-drawn button for WM_DRAWITEM. Returns false for controls that are not ours.
///
/// # Safety
/// `dis` must be the DRAWITEMSTRUCT the system passed with WM_DRAWITEM.
pub unsafe fn draw(dis: &DRAWITEMSTRUCT) -> bool {
    let h = dis.hwndItem;
    let Some(widget) = with_widget(h, |w| w.clone()) else { return false };
    let p = theme::palette();
    let fonts = theme::fonts();
    let dpi = theme::dpi();
    let s = |v: f32| v * dpi as f32 / 96.0;
    let rc = dis.rcItem;
    let (w, hgt) = (rc.right - rc.left, rc.bottom - rc.top);
    if w <= 0 || hgt <= 0 {
        return true;
    }
    let pressed = dis.itemState.0 & ODS_SELECTED.0 != 0;
    let disabled = dis.itemState.0 & ODS_DISABLED.0 != 0;
    let focused = dis.itemState.0 & ODS_FOCUS.0 != 0 && dis.itemState.0 & ODS_NOFOCUSRECT.0 == 0;
    let on_pane = matches!(widget.style, Style::Nav | Style::Subtle) || in_side_pane(h);
    let text = gui::text(h);

    let params = BP_PAINTPARAMS { cbSize: size_of::<BP_PAINTPARAMS>() as u32, ..Default::default() };
    let mut mem = HDC::default();
    // SAFETY: buffered painting into the DC the system gave us; ended below.
    let buffer = unsafe { BeginBufferedPaint(dis.hDC, &rc, BP_BUFFERFORMAT(BPBF_TOPDOWNDIB.0), Some(&params), &mut mem) };
    if buffer == 0 {
        return true;
    }
    let mut bits: *mut RGBQUAD = std::ptr::null_mut();
    let mut row = 0i32;
    // SAFETY: the buffer's own pixels; valid until EndBufferedPaint.
    let ok = unsafe { GetBufferedPaintBits(buffer, &mut bits, &mut row) }.is_ok() && !bits.is_null();
    if ok {
        // SAFETY: the buffer holds `row` pixels per line for at least the item's height.
        let px = unsafe { std::slice::from_raw_parts_mut(bits, row as usize * hgt as usize) };
        let mut c = Canvas { px, stride: row as usize, w, h: hgt };
        if on_pane && theme::mica() {
            c.clear();
        } else if on_pane {
            c.fill_all(p.sidebar);
        } else {
            c.fill_all(p.content);
        }
        paint_shape(&mut c, &widget, &p, pressed, disabled, focused, s);
    }
    // Text and icon, drawn with alpha so they read on Mica as on solid colours.
    let text_color = text_color(&widget, &p, pressed, disabled);
    let fw = w as f32;
    let mut x = s(12.0);
    let centred = matches!(widget.style, Style::Primary | Style::Danger | Style::Normal) && widget.glyph.is_none();
    if widget.style == Style::Switch {
        x = s(40.0 + 10.0);
    } else if widget.style == Style::Nav {
        x = s(16.0);
    }
    // SAFETY: theme text drawing into the buffer's DC.
    unsafe {
        let theme_handle = OpenThemeData(Some(h), w!("BUTTON"));
        if let Some(g) = widget.glyph {
            let glyph_color = if widget.style == Style::Nav && widget.selected { p.accent } else { text_color };
            let glyph: String = g.to_string();
            let only_icon = text.is_empty();
            let gx = if only_icon { 0.0 } else { x };
            let gw = if only_icon { fw } else { s(16.0) };
            let r = RECT { left: gx as i32, top: 0, right: (gx + gw) as i32, bottom: hgt };
            text_out(theme_handle, mem, fonts.icons, &glyph, r, glyph_color, DT_SINGLELINE | DT_VCENTER | DT_CENTER | DT_NOPREFIX);
            x += s(16.0 + if widget.style == Style::Nav { 14.0 } else { 8.0 });
        }
        if !text.is_empty() {
            let font = if widget.style == Style::Nav && widget.selected { fonts.strong } else { fonts.body };
            let mut lines = text.splitn(2, '\n');
            let first = lines.next().unwrap_or("");
            let second = lines.next();
            let right = (fw - s(10.0)) as i32;
            match second {
                Some(sub) => {
                    let mid = hgt / 2;
                    let r1 = RECT { left: x as i32, top: mid - s(18.0) as i32, right, bottom: mid };
                    text_out(theme_handle, mem, fonts.strong, first, r1, text_color, DT_SINGLELINE | DT_LEFT | DT_NOPREFIX | DT_END_ELLIPSIS | DT_VCENTER);
                    let r2 = RECT { left: x as i32, top: mid, right, bottom: mid + s(18.0) as i32 };
                    let sub_color = if disabled { p.text_disabled } else { p.text_secondary };
                    text_out(theme_handle, mem, fonts.small, sub, r2, sub_color, DT_SINGLELINE | DT_LEFT | DT_NOPREFIX | DT_PATH_ELLIPSIS | DT_VCENTER);
                }
                None => {
                    let (l, align) = if centred { (0, DT_CENTER) } else { (x as i32, DT_LEFT) };
                    let r = RECT { left: l, top: 0, right: if centred { w } else { right }, bottom: hgt };
                    text_out(theme_handle, mem, font, first, r, text_color, DT_SINGLELINE | DT_VCENTER | align | DT_NOPREFIX | DT_END_ELLIPSIS);
                }
            }
        }
        if !theme_handle.is_invalid() {
            let _ = CloseThemeData(theme_handle);
        }
        let _ = EndBufferedPaint(buffer, true);
    }
    true
}

/// Paints the application name at the top of the navigation pane, with alpha (for Mica).
///
/// # Safety
/// `dc` must be the main window's paint DC.
pub unsafe fn paint_pane_title(hwnd: HWND, dc: HDC, rc: RECT, glyph: char, text: &str) {
    let p = theme::palette();
    let fonts = theme::fonts();
    let s = |v: i32| scale(v, theme::dpi());
    let (w, h) = (rc.right - rc.left, rc.bottom - rc.top);
    if w <= 0 || h <= 0 {
        return;
    }
    let params = BP_PAINTPARAMS { cbSize: size_of::<BP_PAINTPARAMS>() as u32, ..Default::default() };
    let mut mem = HDC::default();
    // SAFETY: buffered painting into the caller's DC; ended below.
    unsafe {
        let buffer = BeginBufferedPaint(dc, &rc, BP_BUFFERFORMAT(BPBF_TOPDOWNDIB.0), Some(&params), &mut mem);
        if buffer == 0 {
            return;
        }
        let mut bits: *mut RGBQUAD = std::ptr::null_mut();
        let mut row = 0i32;
        if GetBufferedPaintBits(buffer, &mut bits, &mut row).is_ok() && !bits.is_null() {
            let px = std::slice::from_raw_parts_mut(bits, row as usize * h as usize);
            let mut c = Canvas { px, stride: row as usize, w, h };
            if theme::mica() {
                c.clear();
            } else {
                c.fill_all(p.sidebar);
            }
        }
        let th = OpenThemeData(Some(hwnd), w!("BUTTON"));
        // Coordinates of the buffer's DC are those of the target rectangle.
        let g = RECT { left: rc.left + s(8), top: rc.top, right: rc.left + s(8) + s(24), bottom: rc.bottom };
        text_out(th, mem, fonts.icons_large, &glyph.to_string(), g, p.accent, DT_SINGLELINE | DT_VCENTER | DT_CENTER | DT_NOPREFIX);
        let t = RECT { left: g.right + s(12), top: rc.top, right: rc.right, bottom: rc.bottom };
        text_out(th, mem, fonts.strong, text, t, p.text, DT_SINGLELINE | DT_VCENTER | DT_LEFT | DT_NOPREFIX | DT_END_ELLIPSIS);
        if !th.is_invalid() {
            let _ = CloseThemeData(th);
        }
        let _ = EndBufferedPaint(buffer, true);
    }
}

fn text_color(w: &Widget, p: &Palette, pressed: bool, disabled: bool) -> COLORREF {
    if disabled {
        return p.text_disabled;
    }
    match w.style {
        Style::Primary => p.accent_text,
        Style::Danger => p.danger_text,
        _ if pressed => p.text_secondary,
        _ => p.text,
    }
}

fn paint_shape(c: &mut Canvas<'_>, w: &Widget, p: &Palette, pressed: bool, disabled: bool, focused: bool, s: impl Fn(f32) -> f32) {
    let (fw, fh) = (c.w as f32, c.h as f32);
    let radius = s(4.0);
    let full = (0.0, 0.0, fw, fh);
    match w.style {
        Style::Normal => {
            let fill = if disabled { p.button } else if pressed { p.button_pressed } else if w.hover { p.button_hover } else { p.button };
            c.round_rect(full, radius, p.button_border, 1.0, None);
            c.round_rect((1.0, 1.0, fw - 1.0, fh - 1.0), radius - 1.0, fill, 1.0, None);
        }
        Style::Primary | Style::Danger => {
            let base = if w.style == Style::Primary { p.accent } else { p.danger };
            let fill = if disabled {
                theme::mix(base, p.content, 0.6)
            } else if pressed {
                theme::mix(base, p.content, 0.2)
            } else if w.hover {
                theme::mix(base, p.content, 0.1)
            } else {
                base
            };
            c.round_rect(full, radius, fill, 1.0, None);
        }
        Style::Nav | Style::Subtle => {
            let a = if w.selected { p.subtle_selected } else if pressed { p.subtle_hover * 0.6 } else if w.hover { p.subtle_hover } else { 0.0 };
            if a > 0.0 && !disabled {
                c.round_rect(full, radius, p.subtle, a, None);
            }
            if w.style == Style::Nav && w.selected {
                let bar_h = s(16.0);
                let top = (fh - bar_h) / 2.0;
                c.round_rect((0.0, top, s(3.0), top + bar_h), s(1.5), p.accent, 1.0, None);
            }
        }
        Style::Switch => {
            let (tw, th) = (s(40.0), s(20.0));
            let top = (fh - th) / 2.0;
            let track = (0.0, top, tw, top + th);
            let knob_r = s(6.0);
            let on = w.selected;
            if on {
                let fill = if disabled { theme::mix(p.accent, p.content, 0.6) } else if w.hover { theme::mix(p.accent, p.content, 0.1) } else { p.accent };
                c.round_rect(track, th / 2.0, fill, 1.0, None);
            } else {
                c.round_rect(track, th / 2.0, if disabled { p.text_disabled } else { p.text_secondary }, 1.0, Some(s(1.0)));
            }
            let kx = if on { tw - s(4.0) - 2.0 * knob_r } else { s(4.0) };
            let ky = top + (th - 2.0 * knob_r) / 2.0;
            let knob = if on { p.accent_text } else if disabled { p.text_disabled } else { p.text_secondary };
            c.round_rect((kx, ky, kx + 2.0 * knob_r, ky + 2.0 * knob_r), knob_r, knob, 1.0, None);
        }
    }
    if focused {
        c.round_rect(full, radius + 1.0, p.text, 1.0, Some(s(2.0)));
    }
}

/// Draws text with theme APIs so it carries alpha (needed on Mica).
///
/// # Safety
/// `dc` must be a valid memory DC; `theme_handle` may be invalid (falls back to opaque text).
unsafe fn text_out(theme_handle: windows::Win32::UI::Controls::HTHEME, dc: HDC, font: HFONT, text: &str, mut r: RECT, color: COLORREF, format: DRAW_TEXT_FORMAT) {
    let w: Vec<u16> = text.encode_utf16().collect();
    // SAFETY: guaranteed by the caller.
    unsafe {
        let old = SelectObject(dc, HGDIOBJ(font.0));
        let opts = DTTOPTS { dwSize: size_of::<DTTOPTS>() as u32, dwFlags: DTT_COMPOSITED | DTT_TEXTCOLOR, crText: color, ..Default::default() };
        let _ = DrawThemeTextEx(theme_handle, dc, 0, 0, &w, format, &mut r, Some(&opts));
        SelectObject(dc, old);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn coverage_is_full_inside_empty_outside_and_soft_on_edges() {
        let (l, t, r, b) = (0.0, 0.0, 20.0, 10.0);
        assert_eq!(round_rect_coverage(10, 5, l, t, r, b, 4.0), 1.0);
        assert_eq!(round_rect_coverage(25, 5, l, t, r, b, 4.0), 0.0);
        // The very corner pixel is outside the rounded corner.
        assert!(round_rect_coverage(0, 0, l, t, r, b, 4.0) < 0.2);
        // Straight edges: a pixel half inside is half covered.
        assert!((round_rect_coverage(10, 0, l, 0.5, r, b, 4.0) - 0.5).abs() < 0.01);
        // No radius: plain rectangle.
        assert_eq!(round_rect_coverage(0, 0, l, t, r, b, 0.0), 1.0);
    }

    #[test]
    fn blending_is_premultiplied_source_over() {
        let mut px = RGBQUAD::default();
        blend(&mut px, theme::rgb(255, 0, 0), 0.5);
        assert_eq!((px.rgbRed, px.rgbGreen, px.rgbBlue, px.rgbReserved), (128, 0, 0, 128));
        let mut opaque = RGBQUAD { rgbBlue: 255, rgbGreen: 255, rgbRed: 255, rgbReserved: 255 };
        blend(&mut opaque, theme::rgb(0, 0, 0), 1.0);
        assert_eq!((opaque.rgbRed, opaque.rgbReserved), (0, 255));
    }

    #[test]
    fn toolbars_wrap_when_full() {
        let (pos, bottom) = flow(&[100, 100, 100], 10, 20, 250, 32, 8);
        assert_eq!(pos, [(10, 20), (118, 20), (10, 60)]);
        assert_eq!(bottom, 92);
        // An item wider than the line still goes on its own line, never before the first.
        let (pos, _) = flow(&[400], 0, 0, 100, 32, 8);
        assert_eq!(pos, [(0, 0)]);
        assert_eq!(flow(&[], 5, 7, 100, 32, 8).1, 7);
    }
}
