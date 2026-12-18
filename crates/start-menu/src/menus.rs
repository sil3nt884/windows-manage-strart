//! Cascading menus (All Programs, Recent items, Power, right-click), as on Windows XP: real
//! Windows menus, so hovering, keyboard use and scrolling long lists behave as Windows users
//! expect, drawn by this program in the menu's light or dark colours with Windows 11 spacing.

use std::cell::RefCell;
use std::collections::HashMap;

use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, POINT, RECT};
use windows::Win32::Graphics::Gdi::{
    AC_SRC_ALPHA, AC_SRC_OVER, AlphaBlend, BI_RGB, BITMAPINFO, BITMAPINFOHEADER, BLENDFUNCTION, CreateCompatibleDC, CreateDIBSection,
    CreateFontW, CreateSolidBrush, DIB_RGB_COLORS, DT_CENTER, DT_END_ELLIPSIS, DT_LEFT, DT_NOPREFIX, DT_SINGLELINE, DT_VCENTER, DeleteDC,
    DeleteObject, DrawTextW, ExcludeClipRect, FillRect, GetDC, GetTextExtentPoint32W, HBITMAP, HBRUSH, HDC, HFONT, HGDIOBJ, NULL_PEN,
    ReleaseDC, RoundRect, SelectObject, SetBkMode, SetTextColor, GetStockObject, TRANSPARENT, FW_NORMAL, CLEARTYPE_QUALITY,
    DEFAULT_CHARSET, OUT_DEFAULT_PRECIS, CLIP_DEFAULT_PRECIS, DEFAULT_PITCH, FF_DONTCARE, FONT_CHARSET, FONT_OUTPUT_PRECISION,
    FONT_CLIP_PRECISION, FONT_QUALITY,
};
use windows::Win32::UI::Controls::{DRAWITEMSTRUCT, MEASUREITEMSTRUCT, ODS_SELECTED, ODT_MENU};
use windows::Win32::UI::WindowsAndMessaging::{
    AppendMenuW, CreatePopupMenu, DestroyMenu, HMENU, MENUINFO, MF_OWNERDRAW, MF_POPUP, MF_SEPARATOR, MIM_APPLYTOSUBMENUS,
    MIM_BACKGROUND, SetMenuInfo, TPM_LEFTALIGN, TPM_RETURNCMD, TPM_RIGHTBUTTON, TPM_TOPALIGN, TPM_VERTICAL, TPMPARAMS, TrackPopupMenuEx,
};
use windows::core::PCWSTR;

use crate::system;

/// One menu entry.
#[derive(Debug, Clone)]
pub enum Item {
    /// `id` comes back from [`show`] when chosen (never 0).
    Command { id: u32, text: String, icon: Option<String> },
    Submenu { text: String, icon: Option<String>, items: Vec<Item> },
    Separator,
}

#[derive(Debug, Clone)]
struct Drawn {
    text: String,
    icon: Option<String>,
    submenu: bool,
    separator: bool,
}

/// Colours and size for drawing (set by the menu window before showing a menu).
#[derive(Debug, Clone, Copy)]
pub struct Look {
    pub dark: bool,
    pub scale: f32,
}

struct State {
    items: Vec<Drawn>,
    look: Look,
    font: Option<HFONT>,
    glyphs: Option<HFONT>,
    font_scale: f32,
    background: Option<HBRUSH>,
    background_dark: bool,
}

/// Icon bitmaps by (target, size): the DIB section's handle and its size, or None if none.
type IconCache = HashMap<(String, u32), Option<(isize, u32)>>;

thread_local! {
    static STATE: RefCell<State> = const { RefCell::new(State {
        items: Vec::new(), look: Look { dark: false, scale: 1.0 }, font: None, glyphs: None, font_scale: 0.0, background: None, background_dark: false,
    }) };
    /// Icons drawn in menus, by target, for the life of the program.
    static ICONS: RefCell<IconCache> = RefCell::new(HashMap::new());
}

fn rgb(r: u8, g: u8, b: u8) -> COLORREF {
    COLORREF(u32::from(r) | (u32::from(g) << 8) | (u32::from(b) << 16))
}

fn colors(dark: bool) -> (COLORREF, COLORREF, COLORREF, COLORREF) {
    // background, hover, text, divider
    if dark {
        (rgb(44, 44, 44), rgb(61, 61, 61), rgb(255, 255, 255), rgb(70, 70, 70))
    } else {
        (rgb(249, 249, 249), rgb(234, 234, 234), rgb(27, 27, 27), rgb(225, 225, 225))
    }
}

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain([0]).collect()
}

fn make_font(face: &str, px: i32) -> HFONT {
    let f = wide(face);
    // SAFETY: NUL-terminated face name.
    unsafe {
        CreateFontW(
            -px, 0, 0, 0, FW_NORMAL.0 as i32, 0, 0, 0,
            FONT_CHARSET(DEFAULT_CHARSET.0), FONT_OUTPUT_PRECISION(OUT_DEFAULT_PRECIS.0), FONT_CLIP_PRECISION(CLIP_DEFAULT_PRECIS.0),
            FONT_QUALITY(CLEARTYPE_QUALITY.0), (DEFAULT_PITCH.0 | FF_DONTCARE.0) as u32, PCWSTR(f.as_ptr()),
        )
    }
}

fn ensure_fonts(s: &mut State) {
    if s.font.is_none() || (s.font_scale - s.look.scale).abs() > f32::EPSILON {
        for f in [s.font.take(), s.glyphs.take()].into_iter().flatten() {
            // SAFETY: fonts created here.
            let _ = unsafe { DeleteObject(HGDIOBJ(f.0)) };
        }
        s.font = Some(make_font("Segoe UI", (14.0 * s.look.scale).round() as i32));
        s.glyphs = Some(make_font(crate::paint::glyph_face(), (10.0 * s.look.scale).round() as i32));
        s.font_scale = s.look.scale;
    }
}

fn add(menu: HMENU, items: &[Item], drawn: &mut Vec<Drawn>, owned: &mut Vec<HMENU>) {
    for item in items {
        let index = drawn.len();
        // SAFETY: menus created here; item data is an index into `drawn`.
        unsafe {
            match item {
                Item::Command { id, text, icon } => {
                    drawn.push(Drawn { text: text.clone(), icon: icon.clone(), submenu: false, separator: false });
                    let _ = AppendMenuW(menu, MF_OWNERDRAW, *id as usize, PCWSTR(index as *const u16));
                }
                Item::Submenu { text, icon, items } => {
                    drawn.push(Drawn { text: text.clone(), icon: icon.clone(), submenu: true, separator: false });
                    let Ok(sub) = CreatePopupMenu() else { continue };
                    owned.push(sub);
                    add(sub, items, drawn, owned);
                    let _ = AppendMenuW(menu, MF_OWNERDRAW | MF_POPUP, sub.0 as usize, PCWSTR(index as *const u16));
                }
                Item::Separator => {
                    drawn.push(Drawn { text: String::new(), icon: None, submenu: false, separator: true });
                    let _ = AppendMenuW(menu, MF_OWNERDRAW | MF_SEPARATOR, 0, PCWSTR(index as *const u16));
                }
            }
        }
    }
}

/// Shows a menu beside `exclude` (to its right, or below for `below`), and returns the chosen
/// command id.
pub fn show(owner: HWND, items: &[Item], exclude: RECT, below: bool, look: Look) -> Option<u32> {
    let mut drawn = Vec::new();
    let mut owned = Vec::new();
    // SAFETY: menu handles created and destroyed here; the owner is this thread's window.
    unsafe {
        let menu = CreatePopupMenu().ok()?;
        add(menu, items, &mut drawn, &mut owned);
        let (bg, ..) = colors(look.dark);
        let brush = STATE.with(|s| {
            let mut s = s.borrow_mut();
            s.items = drawn;
            s.look = look;
            ensure_fonts(&mut s);
            if s.background.is_none() || s.background_dark != look.dark {
                if let Some(b) = s.background.take() {
                    let _ = DeleteObject(HGDIOBJ(b.0));
                }
                s.background = Some(CreateSolidBrush(bg));
                s.background_dark = look.dark;
            }
            s.background.unwrap_or_default()
        });
        let info = MENUINFO {
            cbSize: size_of::<MENUINFO>() as u32,
            fMask: MIM_BACKGROUND | MIM_APPLYTOSUBMENUS,
            hbrBack: brush,
            ..Default::default()
        };
        let _ = SetMenuInfo(menu, &info);
        let params = TPMPARAMS { cbSize: size_of::<TPMPARAMS>() as u32, rcExclude: exclude };
        let (x, y, flags) = if below {
            (exclude.left, exclude.bottom, TPM_LEFTALIGN | TPM_TOPALIGN | TPM_VERTICAL)
        } else {
            (exclude.right, exclude.top, TPM_LEFTALIGN | TPM_TOPALIGN)
        };
        let chosen = TrackPopupMenuEx(menu, (flags | TPM_RETURNCMD | TPM_RIGHTBUTTON).0, x, y, owner, Some(&params));
        let _ = DestroyMenu(menu);
        STATE.with(|s| s.borrow_mut().items.clear());
        (chosen.0 > 0).then_some(chosen.0 as u32)
    }
}

/// Shows a menu at a point (right-click).
pub fn show_at(owner: HWND, items: &[Item], at: POINT, look: Look) -> Option<u32> {
    show(owner, items, RECT { left: at.x, top: at.y, right: at.x, bottom: at.y }, false, look)
}

fn icon_bitmap(target: &str, px: u32) -> Option<(HBITMAP, u32)> {
    let key = (target.to_lowercase(), px);
    if let Some(v) = ICONS.with(|c| c.borrow().get(&key).copied()) {
        return v.map(|(h, s)| (HBITMAP(h as *mut core::ffi::c_void), s));
    }
    let made = system::icon(target, px).and_then(|p| dib(&p)).map(|(h, s)| (h.0 as isize, s));
    ICONS.with(|c| c.borrow_mut().insert(key, made));
    made.map(|(h, s)| (HBITMAP(h as *mut core::ffi::c_void), s))
}

fn dib(p: &system::Pixels) -> Option<(HBITMAP, u32)> {
    let info = BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: p.width as i32,
            biHeight: -(p.height as i32),
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB.0,
            ..Default::default()
        },
        ..Default::default()
    };
    let mut bits: *mut core::ffi::c_void = std::ptr::null_mut();
    // SAFETY: the section is sized from the header; the copy stays within it.
    unsafe {
        let h = CreateDIBSection(None, &info, DIB_RGB_COLORS, &mut bits, None, 0).ok()?;
        std::ptr::copy_nonoverlapping(p.data.as_ptr(), bits.cast::<u8>(), p.data.len());
        Some((h, p.width))
    }
}

fn draw_bitmap(dc: HDC, bitmap: HBITMAP, size: u32, x: i32, y: i32, px: i32) {
    // SAFETY: a memory DC holding the bitmap for the blend only.
    unsafe {
        let mem = CreateCompatibleDC(Some(dc));
        let old = SelectObject(mem, HGDIOBJ(bitmap.0));
        let blend = BLENDFUNCTION { BlendOp: AC_SRC_OVER as u8, BlendFlags: 0, SourceConstantAlpha: 255, AlphaFormat: AC_SRC_ALPHA as u8 };
        let _ = AlphaBlend(dc, x, y, px, px, mem, 0, 0, size as i32, size as i32, blend);
        SelectObject(mem, old);
        let _ = DeleteDC(mem);
    }
}

/// Handles WM_MEASUREITEM for menu items; true if it was one.
pub fn measure(lparam: LPARAM) -> bool {
    // SAFETY: WM_MEASUREITEM's lParam.
    let m = unsafe { &mut *(lparam.0 as *mut MEASUREITEMSTRUCT) };
    if m.CtlType != ODT_MENU {
        return false;
    }
    STATE.with(|s| {
        let mut s = s.borrow_mut();
        ensure_fonts(&mut s);
        let scale = s.look.scale;
        let Some(d) = s.items.get(m.itemData).cloned() else { return };
        if d.separator {
            m.itemHeight = (9.0 * scale) as u32;
            m.itemWidth = 0;
            return;
        }
        let text = wide(&d.text);
        let mut size = windows::Win32::Foundation::SIZE::default();
        // SAFETY: screen DC for measuring only.
        unsafe {
            let dc = GetDC(None);
            let old = SelectObject(dc, HGDIOBJ(s.font.unwrap_or_default().0));
            let _ = GetTextExtentPoint32W(dc, &text[..text.len() - 1], &mut size);
            SelectObject(dc, old);
            ReleaseDC(None, dc);
        }
        m.itemHeight = (32.0 * scale) as u32;
        // padding + icon + gap + text + arrow area
        m.itemWidth = ((12.0 + 16.0 + 12.0 + 36.0) * scale) as u32 + size.cx as u32;
        m.itemWidth = m.itemWidth.min((520.0 * scale) as u32);
    });
    true
}

/// Handles WM_DRAWITEM for menu items; true if it was one.
pub fn draw(lparam: LPARAM) -> bool {
    // SAFETY: WM_DRAWITEM's lParam.
    let d = unsafe { &*(lparam.0 as *const DRAWITEMSTRUCT) };
    if d.CtlType != ODT_MENU {
        return false;
    }
    let (item, look, font, glyphs) = STATE.with(|s| {
        let mut s = s.borrow_mut();
        ensure_fonts(&mut s);
        (s.items.get(d.itemData).cloned(), s.look, s.font, s.glyphs)
    });
    let Some(item) = item else { return true };
    let (bg, hover, text_color, divider) = colors(look.dark);
    let scale = look.scale;
    let r = d.rcItem;
    // SAFETY: drawing into the menu's DC within its item rectangle.
    unsafe {
        let dc = d.hDC;
        let bg_brush = CreateSolidBrush(bg);
        FillRect(dc, &r, bg_brush);
        let _ = DeleteObject(HGDIOBJ(bg_brush.0));
        if item.separator {
            let y = (r.top + r.bottom) / 2;
            let line = RECT { left: r.left + (12.0 * scale) as i32, top: y, right: r.right - (12.0 * scale) as i32, bottom: y + 1.max(scale as i32) };
            let b = CreateSolidBrush(divider);
            FillRect(dc, &line, b);
            let _ = DeleteObject(HGDIOBJ(b.0));
            return true;
        }
        if (d.itemState.0 & ODS_SELECTED.0) != 0 {
            let inset = (4.0 * scale) as i32;
            let b = CreateSolidBrush(hover);
            let old_brush = SelectObject(dc, HGDIOBJ(b.0));
            let old_pen = SelectObject(dc, GetStockObject(NULL_PEN));
            let radius = (8.0 * scale) as i32;
            let _ = RoundRect(dc, r.left + inset, r.top + 2, r.right - inset + 1, r.bottom - 1, radius, radius);
            SelectObject(dc, old_pen);
            SelectObject(dc, old_brush);
            let _ = DeleteObject(HGDIOBJ(b.0));
        }
        let icon_px = (16.0 * scale).round() as i32;
        let x_icon = r.left + (12.0 * scale) as i32;
        if let Some(target) = &item.icon
            && let Some((bitmap, size)) = icon_bitmap(target, icon_px as u32)
        {
            draw_bitmap(dc, bitmap, size, x_icon, (r.top + r.bottom - icon_px) / 2, icon_px);
        }
        SetBkMode(dc, TRANSPARENT);
        SetTextColor(dc, text_color);
        let old = SelectObject(dc, HGDIOBJ(font.unwrap_or_default().0));
        let mut text_rect = RECT { left: x_icon + icon_px + (12.0 * scale) as i32, top: r.top, right: r.right - (28.0 * scale) as i32, bottom: r.bottom };
        let mut t: Vec<u16> = item.text.encode_utf16().collect();
        DrawTextW(dc, &mut t, &mut text_rect, DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_END_ELLIPSIS | DT_NOPREFIX);
        if item.submenu {
            SelectObject(dc, HGDIOBJ(glyphs.unwrap_or_default().0));
            let mut arrow_rect = RECT { left: r.right - (28.0 * scale) as i32, top: r.top, right: r.right - (8.0 * scale) as i32, bottom: r.bottom };
            let mut chevron: Vec<u16> = "\u{E76C}".encode_utf16().collect();
            DrawTextW(dc, &mut chevron, &mut arrow_rect, DT_CENTER | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX);
            // Keep Windows from drawing its own arrow over ours.
            let _ = ExcludeClipRect(dc, r.left, r.top, r.right, r.bottom);
        }
        SelectObject(dc, old);
    }
    true
}
