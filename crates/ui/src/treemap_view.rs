//! The treemap control: one rectangle per child of the folder being shown, area proportional
//! to size. A click selects, a double-click opens a folder; both are reported to the parent.

use std::cell::RefCell;

use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{
    BeginPaint, CreateSolidBrush, DT_END_ELLIPSIS, DT_LEFT, DT_NOPREFIX, DT_SINGLELINE, DT_TOP, DeleteObject, DrawTextW,
    EndPaint, FillRect, FrameRect, GetStockObject, HBRUSH, HFONT, HGDIOBJ, InvalidateRect, PAINTSTRUCT, SelectObject,
    SetBkMode, SetTextColor, TRANSPARENT, WHITE_BRUSH,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::WindowsAndMessaging::{
    CS_DBLCLKS, CS_HREDRAW, CS_VREDRAW, CreateWindowExW, DefWindowProcW, GetClientRect, GetParent, IDC_ARROW,
    LoadCursorW, PostMessageW, RegisterClassExW, WINDOW_EX_STYLE, WM_LBUTTONDBLCLK, WM_LBUTTONDOWN, WM_PAINT, WNDCLASSEXW,
    WS_BORDER, WS_CHILD,
};
use windows::core::{PCWSTR, w};

use wm_disk::treemap::{Rect, layout};

const CLASS: PCWSTR = w!("WindowsManager.Treemap");
/// Posted to the parent: wparam = item index, lparam = 1 for a double-click.
pub const WM_TREEMAP_PICK: u32 = windows::Win32::UI::WindowsAndMessaging::WM_APP + 20;

#[derive(Debug, Clone)]
pub struct Tile {
    pub label: String,
    pub size: u64,
    pub color: u32,
}

#[derive(Default)]
struct State {
    tiles: Vec<Tile>,
    placed: Vec<(usize, Rect)>,
    selected: Option<usize>,
    font: Option<HFONT>,
}

thread_local! {
    static STATE: RefCell<State> = RefCell::new(State::default());
}

pub fn register() {
    // SAFETY: registering a window class with a valid procedure.
    unsafe {
        let Ok(instance) = GetModuleHandleW(None) else { return };
        let class = WNDCLASSEXW {
            cbSize: size_of::<WNDCLASSEXW>() as u32,
            style: CS_DBLCLKS | CS_HREDRAW | CS_VREDRAW,
            lpfnWndProc: Some(proc_),
            hInstance: instance.into(),
            hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
            hbrBackground: HBRUSH(GetStockObject(WHITE_BRUSH).0),
            lpszClassName: CLASS,
            ..Default::default()
        };
        RegisterClassExW(&class);
    }
}

pub fn create(parent: HWND) -> HWND {
    // SAFETY: class registered by `register`.
    unsafe {
        let instance = GetModuleHandleW(None).ok();
        CreateWindowExW(WINDOW_EX_STYLE(0), CLASS, PCWSTR::null(), WS_CHILD | WS_BORDER, 0, 0, 0, 0, Some(parent), None, instance.map(Into::into), None)
            .unwrap_or_default()
    }
}

pub fn set_tiles(hwnd: HWND, tiles: Vec<Tile>, font: HFONT) {
    STATE.with(|s| {
        let mut s = s.borrow_mut();
        s.tiles = tiles;
        s.selected = None;
        s.font = Some(font);
    });
    // SAFETY: valid window.
    unsafe {
        let _ = InvalidateRect(Some(hwnd), None, true);
    }
}

pub fn select(hwnd: HWND, index: Option<usize>) {
    STATE.with(|s| s.borrow_mut().selected = index);
    // SAFETY: valid window.
    unsafe {
        let _ = InvalidateRect(Some(hwnd), None, false);
    }
}

/// Colour for a file category or a folder (muted, readable with dark text).
pub fn color_for(category: Option<&str>) -> u32 {
    let rgb: u32 = match category {
        None => 0x8DB3E2,
        Some("Video") => 0xE6A07A,
        Some("Audio") => 0xE3C16F,
        Some("Pictures") => 0x9FD18B,
        Some("Documents") => 0xB4A7D6,
        Some("Archives") => 0xD5A6BD,
        Some("Disk images") => 0xC9A27E,
        Some("Programs and libraries") => 0x7FC4C1,
        Some("Code and build output") => 0xA9C4EB,
        Some("Temporary, logs and dumps") => 0xD9D9D9,
        Some("Databases and mail") => 0xF4CCCC,
        _ => 0xCFE2F3,
    };
    // COLORREF is 0x00BBGGRR.
    ((rgb & 0xFF) << 16) | (rgb & 0xFF00) | ((rgb >> 16) & 0xFF)
}

fn hit(x: f64, y: f64) -> Option<usize> {
    STATE.with(|s| s.borrow().placed.iter().find(|(_, r)| x >= r.x && x < r.x + r.w && y >= r.y && y < r.y + r.h).map(|(i, _)| *i))
}

unsafe extern "system" fn proc_(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    // SAFETY: called by the system for windows of this class; painting follows Begin/EndPaint.
    unsafe {
        match msg {
            WM_PAINT => {
                let mut ps = PAINTSTRUCT::default();
                let dc = BeginPaint(hwnd, &mut ps);
                let mut client = RECT::default();
                let _ = GetClientRect(hwnd, &mut client);
                STATE.with(|s| {
                    let Ok(mut s) = s.try_borrow_mut() else { return };
                    let sizes: Vec<u64> = s.tiles.iter().map(|t| t.size).collect();
                    let bounds = Rect { x: 0.0, y: 0.0, w: f64::from(client.right), h: f64::from(client.bottom) };
                    s.placed = layout(&sizes, bounds);
                    let old_font = s.font.map(|f| SelectObject(dc, HGDIOBJ(f.0)));
                    SetBkMode(dc, TRANSPARENT);
                    let p = crate::theme::palette();
                    // Tiles sit on the list surface with a 1-pixel gap; in the dark theme their
                    // colours are deepened and the labels turn light.
                    let gap = CreateSolidBrush(p.surface);
                    FillRect(dc, &client, gap);
                    let _ = DeleteObject(HGDIOBJ(gap.0));
                    let accent = CreateSolidBrush(p.accent);
                    for (i, r) in &s.placed {
                        let rc = RECT { left: r.x as i32, top: r.y as i32, right: (r.x + r.w) as i32, bottom: (r.y + r.h) as i32 };
                        let tile = RECT { left: rc.left + 1, top: rc.top + 1, right: rc.right - 1, bottom: rc.bottom - 1 };
                        let base = COLORREF(s.tiles[*i].color);
                        let color = if p.dark { crate::theme::mix(base, p.surface, 0.55) } else { base };
                        SetTextColor(dc, crate::theme::text_on(color));
                        let brush = CreateSolidBrush(color);
                        FillRect(dc, &tile, brush);
                        let _ = DeleteObject(HGDIOBJ(brush.0));
                        if s.selected == Some(*i) {
                            FrameRect(dc, &tile, accent);
                            let inner = RECT { left: tile.left + 1, top: tile.top + 1, right: tile.right - 1, bottom: tile.bottom - 1 };
                            FrameRect(dc, &inner, accent);
                        }
                        if r.w > 40.0 && r.h > 16.0 {
                            let mut text: Vec<u16> = s.tiles[*i].label.encode_utf16().collect();
                            let mut tr = RECT { left: rc.left + 4, top: rc.top + 2, right: rc.right - 3, bottom: rc.bottom - 2 };
                            DrawTextW(dc, &mut text, &mut tr, DT_LEFT | DT_TOP | DT_SINGLELINE | DT_END_ELLIPSIS | DT_NOPREFIX);
                        }
                    }
                    let _ = DeleteObject(HGDIOBJ(accent.0));
                    if let Some(old) = old_font {
                        SelectObject(dc, old);
                    }
                });
                let _ = EndPaint(hwnd, &ps);
                LRESULT(0)
            }
            WM_LBUTTONDOWN | WM_LBUTTONDBLCLK => {
                let x = f64::from((lparam.0 & 0xFFFF) as i16);
                let y = f64::from(((lparam.0 >> 16) & 0xFFFF) as i16);
                if let Some(i) = hit(x, y) {
                    select(hwnd, Some(i));
                    if let Ok(parent) = GetParent(hwnd) {
                        let _ = PostMessageW(Some(parent), WM_TREEMAP_PICK, WPARAM(i), LPARAM(isize::from(msg == WM_LBUTTONDBLCLK)));
                    }
                }
                LRESULT(0)
            }
            _ => DefWindowProcW(hwnd, msg, wparam, lparam),
        }
    }
}
