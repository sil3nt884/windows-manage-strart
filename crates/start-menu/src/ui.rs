//! The menu window: shows and hides, follows the keyboard and mouse, opens what is chosen.
//!
//! Slow work never runs on this thread: the application list and icons load on a worker,
//! file searches go to Windows Manager's engine on another, and the hooks have a thread of
//! their own (see [`crate::hooks`]).

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicIsize, Ordering};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Direct2D::Common::{D2D_SIZE_U, D2D1_ALPHA_MODE_PREMULTIPLIED, D2D1_PIXEL_FORMAT};
use windows::Win32::Graphics::Direct2D::{
    D2D1_BITMAP_PROPERTIES, D2D1_FACTORY_TYPE_SINGLE_THREADED, D2D1_HWND_RENDER_TARGET_PROPERTIES, D2D1_PRESENT_OPTIONS_NONE,
    D2D1_RENDER_TARGET_PROPERTIES, D2D1_RENDER_TARGET_TYPE_DEFAULT, D2D1CreateFactory, ID2D1Bitmap, ID2D1Factory, ID2D1HwndRenderTarget,
    ID2D1RenderTarget,
};
use windows::Win32::Graphics::Dwm::{
    DWMSBT_TRANSIENTWINDOW, DWMWA_SYSTEMBACKDROP_TYPE, DWMWA_USE_IMMERSIVE_DARK_MODE, DWMWA_WINDOW_CORNER_PREFERENCE, DWMWCP_ROUND,
    DwmExtendFrameIntoClientArea, DwmSetWindowAttribute,
};
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM;
use windows::Win32::Graphics::Gdi::{
    BeginPaint, ClientToScreen, EndPaint, GetMonitorInfoW, InvalidateRect, MONITOR_DEFAULTTOPRIMARY, MONITORINFO, MonitorFromPoint, PAINTSTRUCT,
    ValidateRect,
};
use windows::Win32::UI::Controls::{MARGINS, WM_MOUSELEAVE};
use windows::Win32::UI::HiDpi::{GetDpiForMonitor, GetDpiForWindow, MDT_EFFECTIVE_DPI};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetKeyState, MOD_CONTROL, MOD_NOREPEAT, RegisterHotKey, ReleaseCapture, SetCapture, TME_LEAVE, TRACKMOUSEEVENT, TrackMouseEvent,
    VK_APPS, VK_BACK, VK_CONTROL, VK_DOWN, VK_END, VK_ESCAPE, VK_F10, VK_HOME, VK_LEFT, VK_NEXT, VK_PRIOR, VK_RETURN, VK_RIGHT, VK_SHIFT,
    VK_UP,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CS_HREDRAW, CS_VREDRAW, CreateWindowExW, DefWindowProcW, DispatchMessageW, FindWindowW, GetCaretBlinkTime, GetClientRect, GetCursorPos,
    GetMessageW, HTCLIENT, HWND_TOPMOST, IDC_ARROW, KillTimer, LoadCursorW, MSG, PostMessageW, PostQuitMessage, RegisterClassExW,
    SW_HIDE, SW_SHOWNA, SWP_NOACTIVATE, SetForegroundWindow, SetTimer, SetWindowPos, ShowWindow, TranslateMessage, WM_ACTIVATE, WM_APP,
    WM_CHAR, WM_DESTROY, WM_DPICHANGED, WM_DRAWITEM, WM_ERASEBKGND, WM_HOTKEY, WM_KEYDOWN, WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MEASUREITEM,
    WM_MOUSEMOVE, WM_MOUSEWHEEL, WM_NCHITTEST, WM_PAINT, WM_RBUTTONUP, WM_SIZE, WM_SYSKEYDOWN, WM_TIMER, WNDCLASSEXW,
    WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_POPUP, WS_THICKFRAME,
};
use windows::core::{HSTRING, PCWSTR, w};
use wm_engine::user_search::{self, Found};

use crate::catalog::{Node, NodeKind, Program, add_packaged, start_menu_tree};
use crate::layout::{self, Act, HEIGHT, Layout, WIDTH};
use crate::menus::{self, Item, Look};
use crate::model::{self, Entry, Folders, Place, TreeItem};
use crate::paint::{self, Fonts, Frame, Palette};
use crate::store::{self, Store};
use crate::system::{self, Pixels, Power, WindowHandle};
use crate::userassist::Usage;

pub const CLASS: PCWSTR = w!("WindowsManager.StartMenu");
const WM_APP_DONE: u32 = WM_APP + 1;
/// Another copy of the program asks this one to open the menu.
pub const WM_APP_SHOW: u32 = WM_APP + 2;
const CARET_TIMER: usize = 1;
const MAX_QUERY: usize = 256;
/// Programs listed while searching (the list scrolls).
const SEARCH_PROGRAMS: usize = 30;

/// What the worker loads in one go.
#[derive(Debug, Default)]
pub struct Loaded {
    pub programs: Vec<Program>,
    pub tree: Vec<Node>,
    /// The Start menu folders the tree was read from (yours first).
    pub roots: Vec<PathBuf>,
    pub usage: Vec<Usage>,
    pub folders: Folders,
    pub user_name: String,
    pub picture: Option<Pixels>,
}

pub fn load_all(picture_px: u32) -> Loaded {
    let programs = system::programs();
    let roots = system::start_menu_roots();
    let mut tree = start_menu_tree(&roots);
    add_packaged(&mut tree, &programs);
    let picture = system::user_picture().and_then(|p| system::image_file(&p, picture_px)).map(|mut p| {
        paint::round_mask(&mut p);
        p
    });
    Loaded { programs, tree, roots, usage: system::windows_usage(), folders: system::folders(), user_name: system::user_name(), picture }
}

enum Job {
    Load { picture_px: u32 },
    Icon { target: String, px: u32 },
}

enum Done {
    Loaded(Box<Loaded>),
    Icon { key: String, pixels: Option<Pixels> },
    Files { generation: u64, result: Result<(Vec<Found>, bool), String> },
}

static INBOX: Mutex<Vec<Done>> = Mutex::new(Vec::new());
static WINDOW: AtomicIsize = AtomicIsize::new(0);

fn deliver(d: Done) {
    if let Ok(mut inbox) = INBOX.lock() {
        inbox.push(d);
    }
    let h = WindowHandle(WINDOW.load(Ordering::Acquire));
    // SAFETY: posting to this program's window (or to nobody if it is gone).
    let _ = unsafe { PostMessageW(Some(h.hwnd()), WM_APP_DONE, WPARAM(0), LPARAM(0)) };
}

fn icon_key(target: &str, px: u32) -> String {
    format!("{}|{px}", target.to_lowercase())
}

/// A file search: its generation (newer searches replace older ones) and the query.
type Search = (u64, String);

/// The data thread (the program list takes half a second to read), the icon thread (so icons
/// never wait behind the program list) and the file-search thread.
fn start_workers() -> (Sender<Job>, Sender<Job>, Sender<Search>) {
    let worker = |name: &str| {
        let (tx, rx): (Sender<Job>, Receiver<Job>) = channel();
        let _ = std::thread::Builder::new().name(name.into()).spawn(move || {
            let _com = system::ComApartment::initialise();
            while let Ok(job) = rx.recv() {
                match job {
                    Job::Load { picture_px } => deliver(Done::Loaded(Box::new(load_all(picture_px)))),
                    Job::Icon { target, px } => deliver(Done::Icon { key: icon_key(&target, px), pixels: system::icon(&target, px) }),
                }
            }
        });
        tx
    };
    let (jobs, icons) = (worker("wm-start-data"), worker("wm-start-icons"));
    let (searches, search_rx): (Sender<Search>, Receiver<Search>) = channel();
    let _ = std::thread::Builder::new().name("wm-start-search".into()).spawn(move || {
        while let Ok(mut request) = search_rx.recv() {
            while let Ok(newer) = search_rx.try_recv() {
                request = newer;
            }
            let (generation, query) = request;
            let result = user_search::search_files(&query, 1500);
            deliver(Done::Files { generation, result });
        }
    });
    (jobs, icons, searches)
}

/// How long a loaded program list is used before opening the menu reads it again.
const RELOAD_AFTER: Duration = Duration::from_secs(60);

/// Whether opening the menu should read the program list again.
fn should_reload(loaded_at: Option<Instant>, loading: bool, now: Instant) -> bool {
    !loading && loaded_at.is_none_or(|t| now.saturating_duration_since(t) >= RELOAD_AFTER)
}

/// How long after the menu opened by a Start click (without the hotkey) a late hotkey is the
/// same click, not a second one.
const LATE_HOTKEY: Duration = Duration::from_millis(600);

/// Explains a failed file search in the menu.
pub fn file_note(error: &str) -> String {
    let lower = error.to_lowercase();
    if lower.contains("cannot find the file") || lower.contains("0x80070002") || lower.contains("all pipe instances are busy") {
        "File search needs Windows Manager: keep it open, or install its indexing service.".into()
    } else if lower.contains("only files and folders") {
        "Registry search is in Windows Manager itself.".into()
    } else {
        format!("File search failed: {error}")
    }
}

struct Ui {
    hwnd: HWND,
    factory: ID2D1Factory,
    fonts: Fonts,
    target: Option<ID2D1HwndRenderTarget>,
    bitmaps: HashMap<String, ID2D1Bitmap>,
    pixels: HashMap<String, Option<Pixels>>,
    requested: HashSet<String>,
    picture: Option<ID2D1Bitmap>,
    dark: bool,
    accent: (u8, u8, u8),
    backdrop: bool,
    loaded: Option<Loaded>,
    store: Store,
    store_path: Option<PathBuf>,
    places: Vec<Place>,
    frequent: Vec<Entry>,
    query: String,
    generation: u64,
    programs: Vec<Entry>,
    files: Vec<Found>,
    file_note: Option<String>,
    searching: bool,
    layout: Layout,
    hover: Option<usize>,
    selected: Option<usize>,
    pressed: Option<usize>,
    caret: bool,
    tracking: bool,
    visible: bool,
    /// Became the active window since it was last shown.
    activated: bool,
    /// All programs is shown in the left column.
    all_programs: bool,
    /// Its open folders.
    open: HashSet<String>,
    tree: Vec<TreeItem>,
    /// How far the left column's list is scrolled, in DIPs.
    scroll: f32,
    /// Dragging the scroll bar: where in the thumb it was grabbed.
    drag: Option<f32>,
    /// The pointer is over the scroll bar.
    bar_hot: bool,
    jobs: Sender<Job>,
    icons: Sender<Job>,
    searches: Sender<Search>,
    buttons: Arc<Mutex<Vec<RECT>>>,
    /// When the program list was last read, and whether it is being read now.
    loaded_at: Option<Instant>,
    loading: bool,
    /// A newer program list that came while the menu was open: applied when it closes, so
    /// nothing moves under the pointer.
    pending: Option<Box<Loaded>>,
    /// When a Start click opened the menu without the hotkey.
    opened_by_click: Option<Instant>,
}

thread_local! {
    static UI: RefCell<Option<Ui>> = const { RefCell::new(None) };
}

/// Runs `f` on the window state unless it is already in use further up the stack (a menu or
/// dialog pumping messages); then the message is skipped.
fn with_ui<R>(f: impl FnOnce(&mut Ui) -> R) -> Option<R> {
    UI.with(|u| u.try_borrow_mut().ok().and_then(|mut u| u.as_mut().map(f)))
}

fn now_ft() -> i64 {
    wm_windows_api::time::now_and_utc_offset().0
}

impl Ui {
    fn scale(&self) -> f32 {
        // SAFETY: valid window.
        (unsafe { GetDpiForWindow(self.hwnd) }.max(96)) as f32 / 96.0
    }

    fn palette(&self) -> Palette {
        paint::palette(self.dark, self.accent)
    }

    fn look(&self) -> Look {
        Look { dark: self.dark, scale: self.scale() }
    }

    fn relayout(&mut self) {
        let input = layout::Input {
            pins: &self.store.pins,
            frequent: &self.frequent,
            places: &self.places,
            query: &self.query,
            programs: &self.programs,
            files: &self.files,
            file_note: self.file_note.as_deref(),
            searching: self.searching,
            loading: self.loaded.is_none(),
            all_programs: self.all_programs.then_some(&self.tree[..]),
            scroll: self.scroll,
        };
        self.layout = layout::layout(&input);
        self.scroll = self.layout.scroll.map_or(0.0, |s| s.offset);
        let order = layout::focus_order(&self.layout);
        if !self.query.trim().is_empty() {
            // While searching, Enter opens the best result; never a place on the right.
            let results: Vec<usize> = order.iter().copied().filter(|&i| layout::in_left_column(&self.layout.rows[i])).collect();
            if self.selected.is_none_or(|s| !order.contains(&s)) {
                self.selected = results.first().copied();
            }
        } else if self.selected.is_some_and(|s| s >= self.layout.rows.len()) {
            self.selected = None;
        }
        self.invalidate();
    }

    fn rebuild_tree(&mut self) {
        self.tree = match (&self.loaded, self.all_programs) {
            (Some(l), true) => model::visible_tree(&l.tree, &self.open),
            _ => Vec::new(),
        };
    }

    /// Shows or leaves All programs.
    fn set_all_programs(&mut self, on: bool) {
        self.all_programs = on;
        self.open.clear();
        self.scroll = 0.0;
        self.selected = None;
        self.hover = None;
        self.rebuild_tree();
        self.relayout();
    }

    /// Opens or closes a folder of All programs, keeping it where it is.
    fn toggle_folder(&mut self, key: &str) {
        if !self.open.remove(key) {
            self.open.insert(key.to_owned());
        }
        let selected_key = self.selected.and_then(|i| self.layout.rows.get(i)).map(|r| r.act.clone());
        self.rebuild_tree();
        self.relayout();
        if let Some(act) = selected_key {
            self.selected = self.layout.rows.iter().position(|r| r.act == act);
        }
        if let Some(i) = self.layout.rows.iter().position(|r| r.act == (Act::Folder { key: key.to_owned() })) {
            self.selected = self.selected.or(Some(i));
            // An opened folder's contents come into view as far as they fit.
            if self.open.contains(key) {
                let last = self.layout.rows[i + 1..].iter().take_while(|r| r.scrolls && r.indent > self.layout.rows[i].indent).count() + i;
                self.show_row(last);
                self.show_row(i);
            }
        }
        self.update_hover();
    }

    fn scroll_to(&mut self, offset: f32) {
        let max = self.layout.scroll.map_or(0.0, |s| s.max_offset());
        let offset = offset.clamp(0.0, max);
        if (offset - self.scroll).abs() > 0.01 {
            self.scroll = offset;
            self.relayout();
        }
    }

    /// Scrolls so row `i` shows whole.
    fn show_row(&mut self, i: usize) {
        if let Some(o) = self.layout.offset_to_show(i) {
            self.scroll_to(o);
        }
    }

    /// Hover follows the pointer after the rows moved under it.
    fn update_hover(&mut self) {
        let mut p = POINT::default();
        // SAFETY: plain calls with out-parameters on this window.
        let inside = unsafe { GetCursorPos(&mut p).is_ok() && windows::Win32::Graphics::Gdi::ScreenToClient(self.hwnd, &mut p).as_bool() };
        let s = self.scale();
        self.hover = if inside { self.layout.hit(p.x as f32 / s, p.y as f32 / s) } else { None };
        self.invalidate();
    }

    fn invalidate(&self) {
        // SAFETY: valid window.
        let _ = unsafe { InvalidateRect(Some(self.hwnd), None, false) };
    }

    /// Asks for the icons the menu shows when it opens, so they are ready before it does.
    fn prefetch_icons(&mut self) {
        let scale = self.scale();
        for row in &self.layout.rows {
            let Some(t) = &row.icon else { continue };
            let px = (row.icon_size * scale).round() as u32;
            let key = icon_key(t, px);
            if !self.pixels.contains_key(&key) && self.requested.insert(key) {
                let _ = self.icons.send(Job::Icon { target: t.clone(), px });
            }
        }
    }

    /// Reads the program list again in the background, unless it is recent.
    fn reload_if_old(&mut self, picture_px: u32) {
        if should_reload(self.loaded_at, self.loading, Instant::now()) {
            self.loading = true;
            let _ = self.jobs.send(Job::Load { picture_px });
        }
    }

    fn apply_loaded(&mut self, l: Loaded) {
        let first_run = self.store_path.as_ref().is_some_and(|p| !p.exists());
        self.loaded = Some(l);
        self.picture = None;
        self.rebuild_tree();
        if first_run {
            seed_pins(self);
        }
        self.refresh_lists();
        if !self.visible {
            self.prefetch_icons();
        }
    }

    fn refresh_lists(&mut self) {
        let (programs, usage) = self.loaded.as_ref().map_or((&[][..], &[][..]), |l| (&l.programs[..], &l.usage[..]));
        self.frequent = model::frequent(&self.store, usage, programs, model::FREQUENT);
        let folders = self.loaded.as_ref().map(|l| l.folders.clone()).unwrap_or_default();
        self.places = model::places(&folders);
        if !self.query.trim().is_empty() {
            self.programs = model::search_programs(programs, &self.query, &self.store, SEARCH_PROGRAMS);
        }
        self.relayout();
    }

    fn save_store(&self) {
        if let Some(p) = &self.store_path {
            let _ = store::save(p, &self.store);
        }
    }

    fn set_query(&mut self, q: String) {
        self.query = q;
        self.generation += 1;
        self.selected = None;
        self.scroll = 0.0;
        if self.query.trim().is_empty() {
            self.programs.clear();
            self.files.clear();
            self.file_note = None;
            self.searching = false;
        } else {
            let programs = self.loaded.as_ref().map_or(&[][..], |l| &l.programs[..]);
            self.programs = model::search_programs(programs, &self.query, &self.store, SEARCH_PROGRAMS);
            self.searching = true;
            self.file_note = None;
            let _ = self.searches.send((self.generation, self.query.clone()));
        }
        self.caret = true;
        self.relayout();
    }

    /// Draws the menu, again at once on a new device if the frame was lost with the old one.
    fn render(&mut self) {
        draw_retrying(|| self.draw_frame());
    }

    /// Draws one frame; false when it could not be drawn (no render target, or the device was
    /// lost: the target is dropped and made again next time).
    fn draw_frame(&mut self) -> bool {
        let scale = self.scale();
        if self.target.is_none() {
            let mut rc = RECT::default();
            // SAFETY: valid window.
            let _ = unsafe { GetClientRect(self.hwnd, &mut rc) };
            let props = D2D1_RENDER_TARGET_PROPERTIES {
                r#type: D2D1_RENDER_TARGET_TYPE_DEFAULT,
                pixelFormat: D2D1_PIXEL_FORMAT { format: DXGI_FORMAT_B8G8R8A8_UNORM, alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED },
                ..Default::default()
            };
            let hwnd_props = D2D1_HWND_RENDER_TARGET_PROPERTIES {
                hwnd: self.hwnd,
                pixelSize: D2D_SIZE_U { width: rc.right.max(1) as u32, height: rc.bottom.max(1) as u32 },
                presentOptions: D2D1_PRESENT_OPTIONS_NONE,
            };
            // SAFETY: valid factory, window and properties.
            self.target = unsafe { self.factory.CreateHwndRenderTarget(&props, &hwnd_props) }.ok();
            self.bitmaps.clear();
            self.picture = None;
        }
        let Some(target) = self.target.clone() else { return false };
        let pal = self.palette();
        let picture = match (&self.picture, self.loaded.as_ref().and_then(|l| l.picture.as_ref())) {
            (Some(b), _) => Some(b.clone()),
            (None, Some(p)) => {
                let b = make_bitmap(&target, p);
                self.picture = b.clone();
                b
            }
            _ => None,
        };
        let user_name = self.loaded.as_ref().map(|l| l.user_name.clone()).unwrap_or_default();
        let frame = Frame {
            layout: &self.layout,
            hover: self.hover,
            selected: self.selected,
            pressed: self.pressed,
            query: &self.query,
            caret: self.caret && self.visible,
            user_name: &user_name,
            picture: picture.as_ref(),
            backdrop: self.backdrop,
            scrollbar_hot: self.bar_hot || self.drag.is_some(),
        };
        let (bitmaps, pixels, requested, jobs) = (&mut self.bitmaps, &self.pixels, &mut self.requested, &self.icons);
        let mut icon = |t: &str, dips: f32| -> Option<ID2D1Bitmap> {
            let px = (dips * scale).round() as u32;
            let key = icon_key(t, px);
            if let Some(b) = bitmaps.get(&key) {
                return Some(b.clone());
            }
            match pixels.get(&key) {
                Some(Some(p)) => {
                    let b = make_bitmap(&target, p)?;
                    bitmaps.insert(key, b.clone());
                    Some(b)
                }
                Some(None) => None,
                None => {
                    if requested.insert(key) {
                        let _ = jobs.send(Job::Icon { target: t.to_owned(), px });
                    }
                    None
                }
            }
        };
        // SAFETY: drawing on this window's render target.
        let result = unsafe {
            target.SetDpi(96.0 * scale, 96.0 * scale);
            target.BeginDraw();
            let _ = paint::paint(&target, &self.fonts, &pal, &frame, &mut icon);
            target.EndDraw(None, None)
        };
        if result.is_err() {
            // The device was lost (sleep, a driver update, a remote session).
            self.target = None;
            return false;
        }
        true
    }

    fn row_screen_rect(&self, i: usize) -> RECT {
        let s = self.scale();
        let r = self.layout.rows[i].rect;
        let mut a = POINT { x: (r.l * s) as i32, y: (r.t * s) as i32 };
        let mut b = POINT { x: (r.r * s) as i32, y: (r.b * s) as i32 };
        // SAFETY: valid window; points are out-parameters.
        unsafe {
            let _ = ClientToScreen(self.hwnd, &mut a);
            let _ = ClientToScreen(self.hwnd, &mut b);
        }
        RECT { left: a.x, top: a.y, right: b.x, bottom: b.y }
    }
}

fn make_bitmap(target: &ID2D1RenderTarget, p: &Pixels) -> Option<ID2D1Bitmap> {
    let props = D2D1_BITMAP_PROPERTIES {
        pixelFormat: D2D1_PIXEL_FORMAT { format: DXGI_FORMAT_B8G8R8A8_UNORM, alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED },
        dpiX: 96.0,
        dpiY: 96.0,
    };
    // SAFETY: the data holds width×height premultiplied BGRA pixels.
    unsafe { target.CreateBitmap(D2D_SIZE_U { width: p.width, height: p.height }, Some(p.data.as_ptr().cast()), p.width * 4, &props) }.ok()
}

/// Where the menu opens: above the Start button of the screen the pointer is on (or the main
/// one), left-aligned or centred like that taskbar; returns (x, y, width, height) in pixels.
fn placement(buttons: &[RECT]) -> (i32, i32, i32, i32) {
    let mut cursor = POINT::default();
    // SAFETY: plain calls with out-parameters.
    unsafe {
        let _ = GetCursorPos(&mut cursor);
        let monitor = MonitorFromPoint(cursor, MONITOR_DEFAULTTOPRIMARY);
        let mut info = MONITORINFO { cbSize: size_of::<MONITORINFO>() as u32, ..Default::default() };
        let _ = GetMonitorInfoW(monitor, &mut info);
        let (mon, work) = (info.rcMonitor, info.rcWork);
        let (mut dx, mut dy) = (96u32, 96u32);
        let _ = GetDpiForMonitor(monitor, MDT_EFFECTIVE_DPI, &mut dx, &mut dy);
        let s = dx as f32 / 96.0;
        let (w, h) = ((WIDTH * s).round() as i32, (HEIGHT * s).round() as i32);
        let gap = (12.0 * s) as i32;
        let button = buttons.iter().find(|b| {
            let (x, y) = ((b.left + b.right) / 2, (b.top + b.bottom) / 2);
            x >= mon.left && x < mon.right && y >= mon.top && y < mon.bottom
        });
        let centred = button.is_some_and(|b| (b.left + b.right) / 2 > mon.left + (mon.right - mon.left) / 4);
        let x = if centred { mon.left + (mon.right - mon.left - w) / 2 } else { work.left + gap };
        let top = button.is_some_and(|b| b.bottom <= work.top + 1);
        let y = if top { work.top + gap } else { work.bottom - h - gap };
        (x, y, w, h)
    }
}

fn show_menu() {
    let Some(geometry) = with_ui(|ui| {
        if ui.visible {
            return None;
        }
        let (dark, accent) = system::theme();
        ui.dark = dark;
        ui.accent = accent;
        // SAFETY: valid window; the attribute value lives for the call.
        unsafe {
            let v: i32 = dark.into();
            let _ = DwmSetWindowAttribute(ui.hwnd, DWMWA_USE_IMMERSIVE_DARK_MODE, (&raw const v).cast(), 4);
        }
        if let Some(p) = &ui.store_path {
            ui.store = store::load(p);
        }
        ui.query.clear();
        ui.programs.clear();
        ui.files.clear();
        ui.file_note = None;
        ui.hover = None;
        ui.selected = None;
        ui.pressed = None;
        ui.all_programs = false;
        ui.open.clear();
        ui.tree.clear();
        ui.scroll = 0.0;
        ui.drag = None;
        ui.refresh_lists();
        let px = (32.0 * ui.scale()).round() as u32;
        ui.reload_if_old(px.max(32));
        let buttons = ui.buttons.lock().map(|b| b.clone()).unwrap_or_default();
        Some((ui.hwnd, placement(&buttons)))
    })
    .flatten() else {
        hide_menu();
        return;
    };
    let (hwnd, (x, y, w, h)) = geometry;
    with_ui(|ui| {
        ui.visible = true;
        ui.caret = true;
    });
    // Drawn before it is seen: otherwise the menu would open as an empty backdrop until its
    // first paint, longer on the first open (the graphics device is made then) or after sleep.
    system::show_drawn(
        hwnd,
        // SAFETY: valid window.
        || unsafe {
            let _ = SetWindowPos(hwnd, Some(HWND_TOPMOST), x, y, w, h, SWP_NOACTIVATE);
            let _ = ShowWindow(hwnd, SW_SHOWNA);
        },
        || {
            with_ui(Ui::render);
            // SAFETY: valid window; what was just drawn needs no second paint.
            let _ = unsafe { ValidateRect(Some(hwnd), None) };
        },
    );
    // SAFETY: valid window.
    unsafe {
        bring_to_front(hwnd);
        SetTimer(Some(hwnd), CARET_TIMER, GetCaretBlinkTime(), None);
    }
    with_ui(|ui| {
        // SAFETY: plain call.
        ui.activated = unsafe { windows::Win32::UI::WindowsAndMessaging::GetForegroundWindow() } == ui.hwnd;
    });
}

/// Draws a frame, and once more if it was lost with the graphics device, so the menu is not
/// left empty until something else redraws it; a second loss waits for the next redraw.
fn draw_retrying(mut draw: impl FnMut() -> bool) -> bool {
    draw() || draw()
}

/// Makes the menu the foreground window. The hotkey grants that right; when the menu is opened
/// another way (a second start of the program), Windows may refuse, and the input queue of the
/// window in front is joined for the moment it takes, as Windows allows.
fn bring_to_front(hwnd: HWND) {
    use windows::Win32::System::Threading::{AttachThreadInput, GetCurrentThreadId};
    use windows::Win32::UI::WindowsAndMessaging::{BringWindowToTop, GetForegroundWindow, GetWindowThreadProcessId};
    // SAFETY: plain window calls; the input queues are detached again before returning.
    unsafe {
        if SetForegroundWindow(hwnd).as_bool() {
            return;
        }
        let front = GetWindowThreadProcessId(GetForegroundWindow(), None);
        let ours = GetCurrentThreadId();
        if front != 0 && front != ours && AttachThreadInput(ours, front, true).as_bool() {
            let _ = BringWindowToTop(hwnd);
            let _ = SetForegroundWindow(hwnd);
            let _ = AttachThreadInput(ours, front, false);
        }
    }
}

fn hide_menu() {
    with_ui(|ui| {
        ui.visible = false;
        ui.query.clear();
        ui.generation += 1;
        if let Some(l) = ui.pending.take() {
            ui.apply_loaded(*l);
        }
        // SAFETY: valid window.
        unsafe {
            let _ = KillTimer(Some(ui.hwnd), CARET_TIMER);
            let _ = ShowWindow(ui.hwnd, SW_HIDE);
        }
    });
}

fn toggle_menu() {
    if with_ui(|ui| ui.visible).unwrap_or(false) { hide_menu() } else { show_menu() }
}

fn record_and_launch(target: &str, as_admin: bool) {
    if let Err(e) = system::launch(target, as_admin) {
        // Cancelling the administrator prompt is not an error worth reporting.
        if !e.to_lowercase().contains("cancel") {
            message(&format!("Could not open {target}:\n{e}"));
        }
        return;
    }
    with_ui(|ui| {
        ui.store.record_use(target, now_ft());
        ui.save_store();
    });
    hide_menu();
}

fn message(text: &str) {
    use windows::Win32::UI::WindowsAndMessaging::{MB_ICONWARNING, MB_OK, MessageBoxW};
    // SAFETY: plain message box.
    unsafe { MessageBoxW(None, &HSTRING::from(text), w!("Start menu"), MB_OK | MB_ICONWARNING) };
}

/// Opens the row's submenu or starts what it stands for.
fn activate(i: usize) {
    let Some((hwnd, act, rect, look)) = with_ui(|ui| {
        let row = ui.layout.rows.get(i)?;
        Some((ui.hwnd, row.act.clone(), ui.row_screen_rect(i), ui.look()))
    })
    .flatten() else {
        return;
    };
    match act {
        Act::Launch { target, .. } => record_and_launch(&target, false),
        Act::File { path, .. } => {
            if let Err(e) = system::launch(&path, false) {
                message(&format!("Could not open {path}:\n{e}"));
            } else {
                hide_menu();
            }
        }
        Act::Place(Place::Open { target, .. }) => {
            if let Err(e) = system::launch(&target, false) {
                message(&format!("Could not open {target}:\n{e}"));
            } else {
                hide_menu();
            }
        }
        Act::Place(Place::Run) => {
            hide_menu();
            if let Err(e) = system::run_dialog() {
                message(&format!("Could not open the Run dialog:\n{e}"));
            }
        }
        Act::Place(Place::Recent) => {
            let recent = system::recent_items(15);
            let items: Vec<Item> = if recent.is_empty() {
                vec![Item::Command { id: u32::MAX, text: "No recent items".into(), icon: None }]
            } else {
                recent.iter().enumerate().map(|(n, (name, path))| Item::Command { id: n as u32 + 1, text: name.clone(), icon: Some(path.clone()) }).collect()
            };
            if let Some(id) = menus::show(hwnd, &items, rect, false, look)
                && let Some((_, path)) = recent.get((id as usize).wrapping_sub(1))
            {
                let _ = system::launch(path, false);
                hide_menu();
            }
        }
        Act::Place(Place::Separator) => {}
        Act::AllPrograms => {
            with_ui(|ui| ui.set_all_programs(true));
        }
        Act::Back => {
            with_ui(|ui| ui.set_all_programs(false));
        }
        Act::Folder { key } => {
            with_ui(|ui| ui.toggle_folder(&key));
        }
        Act::SignOut => {
            hide_menu();
            if let Err(e) = system::power(Power::SignOut) {
                message(&format!("Could not sign out:\n{e}"));
            }
        }
        Act::Power => {
            let items: Vec<Item> = Power::ALL.iter().enumerate().map(|(n, p)| Item::Command { id: n as u32 + 1, text: p.label().into(), icon: None }).collect();
            if let Some(id) = menus::show(hwnd, &items, rect, true, look)
                && let Some(&p) = Power::ALL.get((id as usize).wrapping_sub(1))
            {
                hide_menu();
                if let Err(e) = system::power(p) {
                    message(&format!("{} did not work:\n{e}", p.label()));
                }
            }
        }
    }
}

/// The right-click menu of a row: Windows' own for folders, the menu's own for programs and files.
fn context_menu(i: usize, at: POINT) {
    let folder = with_ui(|ui| {
        let row = ui.layout.rows.get(i)?;
        let roots = ui.loaded.as_ref().map(|l| &l.roots[..]).unwrap_or_default();
        layout::shell_folder(&row.act, roots, &|p| p.is_dir()).map(|f| (ui.hwnd, f))
    })
    .flatten();
    if let Some((hwnd, folder)) = folder {
        match system::shell_menu(hwnd, &folder, at) {
            Ok(true) => hide_menu(),
            Ok(false) => {}
            Err(e) => message(&format!("Could not show the menu for {folder}:\n{e}")),
        }
        return;
    }
    let Some((hwnd, act, look, pinned_first, pinned)) = with_ui(|ui| {
        let row = ui.layout.rows.get(i)?;
        let target = match &row.act {
            Act::Launch { target, .. } => target.clone(),
            Act::File { path, .. } => path.clone(),
            _ => return None,
        };
        let first = ui.store.pins.first().is_some_and(|p| store::fold(&p.target) == store::fold(&target));
        Some((ui.hwnd, row.act.clone(), ui.look(), first, ui.store.is_pinned(&target)))
    })
    .flatten() else {
        return;
    };
    let (target, name, frequent) = match &act {
        Act::Launch { target, name, frequent, .. } => (target.clone(), name.clone(), *frequent),
        Act::File { path, .. } => (path.clone(), layout_name(path), false),
        _ => return,
    };
    let packaged = target.to_lowercase().starts_with(r"shell:appsfolder\") && target.contains('!');
    let is_path = std::path::Path::new(&target).is_absolute();
    let mut items = vec![Item::Command { id: 1, text: "Open".into(), icon: None }];
    if !packaged && !matches!(act, Act::File { folder: true, .. }) {
        items.push(Item::Command { id: 2, text: "Run as administrator".into(), icon: None });
    }
    if is_path {
        items.push(Item::Command { id: 3, text: "Open file location".into(), icon: None });
    }
    items.push(Item::Separator);
    if pinned {
        items.push(Item::Command { id: 5, text: "Unpin from Start menu".into(), icon: None });
        if !pinned_first {
            items.push(Item::Command { id: 6, text: "Move up".into(), icon: None });
        }
    } else {
        items.push(Item::Command { id: 4, text: "Pin to Start menu".into(), icon: None });
    }
    if frequent {
        items.push(Item::Command { id: 7, text: "Remove from this list".into(), icon: None });
    }
    match menus::show_at(hwnd, &items, at, look) {
        Some(1) => record_and_launch(&target, false),
        Some(2) => record_and_launch(&target, true),
        Some(3) => {
            if system::open_location(&target).is_ok() {
                hide_menu();
            }
        }
        Some(id @ 4..=7) => {
            with_ui(|ui| {
                match id {
                    4 => {
                        ui.store.pin(&target, &name);
                    }
                    5 => {
                        ui.store.unpin(&target);
                    }
                    6 => ui.store.move_up(&target),
                    _ => ui.store.hide(&target),
                }
                ui.save_store();
                ui.refresh_lists();
            });
        }
        _ => {}
    }
}

fn layout_name(path: &str) -> String {
    std::path::Path::new(path).file_name().map_or_else(|| path.to_owned(), |n| n.to_string_lossy().into_owned())
}

fn dips(lparam: LPARAM, scale: f32) -> (f32, f32) {
    let x = (lparam.0 & 0xFFFF) as i16 as f32;
    let y = ((lparam.0 >> 16) & 0xFFFF) as i16 as f32;
    (x / scale, y / scale)
}

fn key_down(vk: u16) -> bool {
    // SAFETY: plain call.
    unsafe { GetKeyState(i32::from(vk)) < 0 }
}

fn on_key(vk: u16) -> bool {
    let ctrl = key_down(VK_CONTROL.0);
    match vk {
        v if v == VK_ESCAPE.0 => {
            let (had_query, in_list) = with_ui(|ui| (!ui.query.is_empty(), ui.all_programs)).unwrap_or_default();
            if had_query {
                with_ui(|ui| ui.set_query(String::new()));
            } else if in_list {
                with_ui(|ui| ui.set_all_programs(false));
            } else {
                hide_menu();
            }
        }
        v if v == VK_RETURN.0 => {
            let pick = with_ui(|ui| ui.selected).flatten();
            if let Some(i) = pick {
                activate(i);
            }
        }
        v if v == VK_UP.0 || v == VK_DOWN.0 => {
            with_ui(|ui| {
                let order = layout::focus_order(&ui.layout);
                if order.is_empty() {
                    return;
                }
                let pos = ui.selected.and_then(|s| order.iter().position(|&o| o == s));
                let next = match (pos, v == VK_DOWN.0) {
                    (None, true) => 0,
                    (None, false) => order.len() - 1,
                    (Some(p), true) => (p + 1) % order.len(),
                    (Some(p), false) => (p + order.len() - 1) % order.len(),
                };
                ui.selected = Some(order[next]);
                ui.hover = None;
                ui.show_row(order[next]);
                ui.invalidate();
            });
        }
        v if v == VK_PRIOR.0 || v == VK_NEXT.0 || v == VK_HOME.0 || v == VK_END.0 => {
            // A page, or the whole way, through the scrolling list.
            with_ui(|ui| {
                let Some(s) = ui.layout.scroll else { return };
                let list: Vec<usize> = (0..ui.layout.rows.len()).filter(|&i| ui.layout.rows[i].scrolls).collect();
                if list.is_empty() {
                    return;
                }
                let page = ((s.view.height() / layout::LIST_ROW).floor() as usize).max(1);
                let pos = ui.selected.and_then(|sel| list.iter().position(|&i| i == sel)).unwrap_or(0);
                let next = match v {
                    _ if v == VK_HOME.0 => 0,
                    _ if v == VK_END.0 => list.len() - 1,
                    _ if v == VK_PRIOR.0 => pos.saturating_sub(page),
                    _ => (pos + page).min(list.len() - 1),
                };
                ui.selected = Some(list[next]);
                ui.hover = None;
                ui.show_row(list[next]);
                ui.invalidate();
            });
        }
        v if v == VK_RIGHT.0 => {
            // Opens a submenu, All programs, or a closed folder.
            let pick = with_ui(|ui| ui.selected.filter(|&s| ui.layout.rows[s].chevron || ui.layout.rows[s].expand == Some(false))).flatten();
            if let Some(i) = pick {
                let entering = with_ui(|ui| ui.layout.rows[i].act == Act::AllPrograms).unwrap_or(false);
                activate(i);
                if entering {
                    with_ui(|ui| {
                        ui.selected = layout::focus_order(&ui.layout).first().copied();
                        ui.invalidate();
                    });
                }
            }
        }
        v if v == VK_LEFT.0 => {
            // Closes the open folder (or the one the selection is in), else leaves All programs.
            with_ui(|ui| {
                if !ui.all_programs || !ui.query.is_empty() {
                    return;
                }
                let sel = ui.selected.and_then(|i| ui.layout.rows.get(i).map(|r| (i, r.clone())));
                let folder = sel.and_then(|(i, row)| match (&row.act, row.expand) {
                    (Act::Folder { key }, Some(true)) => Some(key.clone()),
                    _ if row.indent > 0.0 => ui.layout.rows[..i].iter().rev().find(|r| r.indent < row.indent).and_then(|r| match &r.act {
                        Act::Folder { key } => Some(key.clone()),
                        _ => None,
                    }),
                    _ => None,
                });
                match folder {
                    Some(key) => {
                        ui.toggle_folder(&key);
                        ui.selected = ui.layout.rows.iter().position(|r| r.act == (Act::Folder { key: key.clone() }));
                        if let Some(i) = ui.selected {
                            ui.show_row(i);
                        }
                    }
                    None => ui.set_all_programs(false),
                }
            });
        }
        v if v == VK_BACK.0 => {
            with_ui(|ui| {
                let mut q = ui.query.clone();
                if ctrl {
                    let trimmed = q.trim_end().len();
                    q.truncate(trimmed);
                    let cut = q.rfind(' ').map_or(0, |i| i + 1);
                    q.truncate(cut);
                } else {
                    q.pop();
                }
                ui.set_query(q);
            });
        }
        v if (v == u16::from(b'V') && ctrl) => {
            if let Some(text) = clipboard_text() {
                with_ui(|ui| {
                    let mut q = ui.query.clone();
                    q.extend(text.chars().filter(|c| !c.is_control()).take(MAX_QUERY.saturating_sub(q.chars().count())));
                    ui.set_query(q);
                });
            }
        }
        v if v == VK_APPS.0 || (v == VK_F10.0 && key_down(VK_SHIFT.0)) => {
            let pick = with_ui(|ui| ui.selected.map(|s| (s, ui.row_screen_rect(s)))).flatten();
            if let Some((i, r)) = pick {
                context_menu(i, POINT { x: r.left + 24, y: r.bottom });
            }
        }
        _ => return false,
    }
    true
}

fn clipboard_text() -> Option<String> {
    use windows::Win32::Foundation::HGLOBAL;
    use windows::Win32::System::DataExchange::{CloseClipboard, GetClipboardData, OpenClipboard};
    use windows::Win32::System::Memory::{GlobalLock, GlobalUnlock};
    const CF_UNICODETEXT: u32 = 13;
    // SAFETY: the clipboard is opened and closed here; the locked memory is read as a
    // NUL-terminated UTF-16 string and unlocked before closing.
    unsafe {
        OpenClipboard(None).ok()?;
        let text = GetClipboardData(CF_UNICODETEXT).ok().and_then(|h| {
            let g = HGLOBAL(h.0);
            let p = GlobalLock(g) as *const u16;
            if p.is_null() {
                return None;
            }
            let s = PCWSTR(p).to_string().ok();
            let _ = GlobalUnlock(g);
            s
        });
        let _ = CloseClipboard();
        text.map(|t| t.lines().next().unwrap_or_default().to_owned())
    }
}

fn take_inbox() {
    let done: Vec<Done> = INBOX.lock().map(|mut i| std::mem::take(&mut *i)).unwrap_or_default();
    if done.is_empty() {
        return;
    }
    let unhandled = with_ui(|ui| {
        let mut changed = false;
        for d in done {
            match d {
                Done::Loaded(l) => {
                    ui.loading = false;
                    ui.loaded_at = Some(Instant::now());
                    if ui.visible && ui.loaded.is_some() {
                        ui.pending = Some(l);
                    } else {
                        ui.apply_loaded(*l);
                        changed = true;
                    }
                }
                Done::Icon { key, pixels } => {
                    ui.pixels.insert(key, pixels);
                    changed = true;
                }
                Done::Files { generation, result } => {
                    if generation != ui.generation {
                        continue;
                    }
                    ui.searching = false;
                    match result {
                        Ok((files, _more)) => {
                            ui.files = files;
                            ui.file_note = None;
                        }
                        Err(e) => {
                            ui.files.clear();
                            ui.file_note = Some(file_note(&e));
                        }
                    }
                    ui.relayout();
                }
            }
        }
        if changed {
            ui.invalidate();
        }
    });
    if unhandled.is_none() {
        // The state was busy (a menu is open); try again shortly.
        let h = WindowHandle(WINDOW.load(Ordering::Acquire));
        // SAFETY: posting to this program's window.
        let _ = unsafe { PostMessageW(Some(h.hwnd()), WM_APP_DONE, WPARAM(0), LPARAM(0)) };
    }
}

/// Like Windows XP's Internet and E-mail, a first start pins File Explorer and Settings.
fn seed_pins(ui: &mut Ui) {
    let Some(l) = &ui.loaded else { return };
    for id in ["Microsoft.Windows.Explorer", "windows.immersivecontrolpanel_cw5n1h2txyewy!microsoft.windows.immersivecontrolpanel"] {
        if let Some(p) = l.programs.iter().find(|p| p.app_id.eq_ignore_ascii_case(id)) {
            ui.store.pin(&p.target(), &p.name);
        }
    }
    ui.save_store();
}

unsafe extern "system" fn window_proc(hwnd: HWND, msg: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    // Windows' own context menu fills its submenus through its owner's messages.
    if let Some(r) = system::shell_menu_message(msg, w, l) {
        return r;
    }
    // SAFETY: Windows' own handling of this window's message.
    if let Some(r) = system::frameless(msg, w, |m, w, l| unsafe { DefWindowProcW(hwnd, m, w, l) }) {
        return r;
    }
    match msg {
        WM_NCHITTEST => return LRESULT(HTCLIENT as isize),
        WM_ERASEBKGND => return LRESULT(1),
        WM_PAINT => {
            let mut ps = PAINTSTRUCT::default();
            // SAFETY: paired BeginPaint/EndPaint on this window.
            unsafe { BeginPaint(hwnd, &mut ps) };
            with_ui(Ui::render);
            // SAFETY: as above.
            let _ = unsafe { EndPaint(hwnd, &ps) };
            return LRESULT(0);
        }
        WM_SIZE => {
            with_ui(|ui| {
                if let Some(t) = &ui.target {
                    let (cx, cy) = ((l.0 & 0xFFFF) as u32, ((l.0 >> 16) & 0xFFFF) as u32);
                    // SAFETY: resizing this window's target.
                    let _ = unsafe { t.Resize(&D2D_SIZE_U { width: cx.max(1), height: cy.max(1) }) };
                }
                ui.invalidate();
            });
            return LRESULT(0);
        }
        WM_DPICHANGED => {
            // The size is set on every show; only the drawing scale changes.
            with_ui(|ui| ui.invalidate());
            return LRESULT(0);
        }
        WM_ACTIVATE => {
            if (w.0 & 0xFFFF) == 0 {
                // Closes when another window takes over, as Start does; but not when it never
                // became the active window (then it closes on the next Windows key or Esc).
                if with_ui(|ui| std::mem::take(&mut ui.activated)).unwrap_or(false) {
                    hide_menu();
                }
            } else {
                with_ui(|ui| ui.activated = ui.visible);
            }
        }
        WM_HOTKEY => {
            // The hotkey of a Start click that already opened the menu, arriving late.
            let late = with_ui(|ui| ui.opened_by_click.take().is_some_and(|t| t.elapsed() < LATE_HOTKEY)).unwrap_or(false);
            if !late {
                toggle_menu();
            }
            return LRESULT(0);
        }
        crate::hooks::WM_START_CLICK => {
            // The hotkey the hook pressed does not arrive while an administrator's window is in
            // front (Windows keeps this program's keys from it): open from the click itself.
            // SAFETY: plain call.
            let front = unsafe { windows::Win32::UI::WindowsAndMessaging::GetForegroundWindow() };
            if front != hwnd && system::window_is_elevated(front) {
                toggle_menu();
                with_ui(|ui| ui.opened_by_click = ui.visible.then(Instant::now));
            }
            return LRESULT(0);
        }
        WM_APP_SHOW => {
            show_menu();
            return LRESULT(0);
        }
        WM_APP_DONE => {
            take_inbox();
            return LRESULT(0);
        }
        WM_TIMER if w.0 == CARET_TIMER => {
            with_ui(|ui| {
                ui.caret = !ui.caret;
                ui.invalidate();
            });
            return LRESULT(0);
        }
        WM_MOUSEWHEEL => {
            let delta = f32::from((w.0 >> 16) as u16 as i16);
            with_ui(|ui| {
                // Three rows a notch, as Windows' lists scroll; touchpads send smaller steps.
                if ui.layout.scroll.is_some() {
                    ui.scroll_to(ui.scroll - delta / 120.0 * 3.0 * layout::LIST_ROW);
                    ui.update_hover();
                }
            });
            return LRESULT(0);
        }
        WM_MOUSEMOVE => {
            with_ui(|ui| {
                let (x, y) = dips(l, ui.scale());
                if let (Some(grab), Some(s)) = (ui.drag, ui.layout.scroll) {
                    ui.scroll_to(s.offset_for_thumb(y - grab));
                    return;
                }
                let bar_hot = ui.layout.scroll.and_then(|s| s.bar()).is_some_and(|b| b.contains(x, y));
                if bar_hot != ui.bar_hot {
                    ui.bar_hot = bar_hot;
                    ui.invalidate();
                }
                let hover = ui.layout.hit(x, y);
                if hover != ui.hover {
                    ui.hover = hover;
                    ui.invalidate();
                }
                if !ui.tracking {
                    let mut t = TRACKMOUSEEVENT { cbSize: size_of::<TRACKMOUSEEVENT>() as u32, dwFlags: TME_LEAVE, hwndTrack: hwnd, dwHoverTime: 0 };
                    // SAFETY: valid structure for this window.
                    let _ = unsafe { TrackMouseEvent(&mut t) };
                    ui.tracking = true;
                }
            });
            return LRESULT(0);
        }
        WM_MOUSELEAVE => {
            with_ui(|ui| {
                ui.tracking = false;
                ui.bar_hot = false;
                ui.hover = None;
                ui.pressed = None;
                ui.invalidate();
            });
            return LRESULT(0);
        }
        WM_LBUTTONDOWN => {
            with_ui(|ui| {
                let (x, y) = dips(l, ui.scale());
                // The scroll bar: drag the thumb, or click the track to jump there.
                if let Some(s) = ui.layout.scroll
                    && let (Some(bar), Some(thumb)) = (s.bar(), s.thumb())
                    && bar.contains(x, y)
                {
                    let grab = if thumb.contains(x, y) { y - thumb.t } else { thumb.height() / 2.0 };
                    ui.drag = Some(grab);
                    ui.scroll_to(s.offset_for_thumb(y - grab));
                    return;
                }
                ui.pressed = ui.layout.hit(x, y);
                ui.invalidate();
            });
            // SAFETY: valid window.
            unsafe { SetCapture(hwnd) };
            return LRESULT(0);
        }
        WM_LBUTTONUP => {
            // SAFETY: plain call.
            let _ = unsafe { ReleaseCapture() };
            let hit = with_ui(|ui| {
                if ui.drag.take().is_some() {
                    ui.update_hover();
                    return None;
                }
                let (x, y) = dips(l, ui.scale());
                let hit = ui.layout.hit(x, y).filter(|&h| Some(h) == ui.pressed);
                ui.pressed = None;
                ui.invalidate();
                hit
            })
            .flatten();
            if let Some(i) = hit {
                activate(i);
            }
            return LRESULT(0);
        }
        WM_RBUTTONUP => {
            let hit = with_ui(|ui| {
                let (x, y) = dips(l, ui.scale());
                ui.layout.hit(x, y)
            })
            .flatten();
            if let Some(i) = hit {
                let mut p = POINT::default();
                // SAFETY: out-parameter.
                let _ = unsafe { GetCursorPos(&mut p) };
                context_menu(i, p);
            }
            return LRESULT(0);
        }
        WM_KEYDOWN | WM_SYSKEYDOWN => {
            if on_key(w.0 as u16) {
                return LRESULT(0);
            }
        }
        WM_CHAR => {
            let c = char::from_u32(w.0 as u32).unwrap_or('\0');
            if !c.is_control() {
                with_ui(|ui| {
                    if ui.query.chars().count() < MAX_QUERY {
                        let mut q = ui.query.clone();
                        q.push(c);
                        ui.set_query(q);
                    }
                });
            }
            return LRESULT(0);
        }
        WM_MEASUREITEM => {
            if menus::measure(l) {
                return LRESULT(1);
            }
        }
        WM_DRAWITEM => {
            if menus::draw(l) {
                return LRESULT(1);
            }
        }
        WM_DESTROY => {
            // SAFETY: plain call.
            unsafe { PostQuitMessage(0) };
            return LRESULT(0);
        }
        _ => {}
    }
    // SAFETY: default handling.
    unsafe { DefWindowProcW(hwnd, msg, w, l) }
}

/// Finds the menu window of a copy of this program that is already running.
pub fn running_window() -> Option<HWND> {
    // SAFETY: plain lookup.
    unsafe { FindWindowW(CLASS, None) }.ok()
}

#[derive(Debug, Clone, Copy)]
pub struct Options {
    /// Open the menu once started.
    pub show: bool,
    /// Take over the Windows key, Ctrl+Esc and the Start button.
    pub take_over: bool,
}

/// Creates the window and runs until it is closed.
pub fn run(options: Options) -> Result<(), String> {
    let _com = system::ComApartment::initialise().map_err(|e| e.to_string())?;
    // SAFETY: class registration and window creation with this module's procedure.
    let hwnd = unsafe {
        let instance = windows::Win32::System::LibraryLoader::GetModuleHandleW(None).map_err(|e| e.message())?;
        let class = WNDCLASSEXW {
            cbSize: size_of::<WNDCLASSEXW>() as u32,
            style: CS_HREDRAW | CS_VREDRAW,
            lpfnWndProc: Some(window_proc),
            hInstance: instance.into(),
            hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
            lpszClassName: CLASS,
            ..Default::default()
        };
        RegisterClassExW(&class);
        CreateWindowExW(
            WS_EX_TOOLWINDOW | WS_EX_TOPMOST,
            CLASS,
            w!("Start"),
            WS_POPUP | WS_THICKFRAME,
            0,
            0,
            WIDTH as i32,
            HEIGHT as i32,
            None,
            None,
            Some(instance.into()),
            None,
        )
        .map_err(|e| e.message())?
    };
    WINDOW.store(hwnd.0 as isize, Ordering::Release);
    // Windows 11's look: rounded corners and the acrylic backdrop Start itself uses.
    let backdrop = {
        let margins = MARGINS { cxLeftWidth: -1, cxRightWidth: -1, cyTopHeight: -1, cyBottomHeight: -1 };
        let corner = DWMWCP_ROUND;
        let kind = DWMSBT_TRANSIENTWINDOW;
        // SAFETY: valid window; attribute values live for the calls.
        unsafe {
            let _ = DwmSetWindowAttribute(hwnd, DWMWA_WINDOW_CORNER_PREFERENCE, (&raw const corner).cast(), 4);
            DwmExtendFrameIntoClientArea(hwnd, &margins).is_ok() && DwmSetWindowAttribute(hwnd, DWMWA_SYSTEMBACKDROP_TYPE, (&raw const kind).cast(), 4).is_ok()
        }
    };
    // SAFETY: plain factory creation.
    let factory: ID2D1Factory = unsafe { D2D1CreateFactory(D2D1_FACTORY_TYPE_SINGLE_THREADED, None) }.map_err(|e| e.message())?;
    let (jobs, icons, searches) = start_workers();
    let buttons = Arc::new(Mutex::new(Vec::new()));
    let (dark, accent) = system::theme();
    let store_path = store::default_path();
    let ui = Ui {
        hwnd,
        factory,
        fonts: Fonts::new()?,
        target: None,
        bitmaps: HashMap::new(),
        pixels: HashMap::new(),
        requested: HashSet::new(),
        picture: None,
        dark,
        accent,
        backdrop,
        loaded: None,
        store: store_path.as_deref().map(store::load).unwrap_or_default(),
        store_path,
        places: Vec::new(),
        frequent: Vec::new(),
        query: String::new(),
        generation: 0,
        programs: Vec::new(),
        files: Vec::new(),
        file_note: None,
        searching: false,
        layout: Layout::default(),
        hover: None,
        selected: None,
        pressed: None,
        caret: false,
        tracking: false,
        visible: false,
        activated: false,
        all_programs: false,
        open: HashSet::new(),
        tree: Vec::new(),
        scroll: 0.0,
        drag: None,
        bar_hot: false,
        jobs,
        icons,
        searches,
        buttons: Arc::clone(&buttons),
        loaded_at: None,
        loading: false,
        pending: None,
        opened_by_click: None,
    };
    UI.with(|u| *u.borrow_mut() = Some(ui));
    with_ui(|ui| {
        // Read at once, so the first open shows the programs and their icons without waiting.
        let px = (32.0 * ui.scale()).round() as u32;
        ui.reload_if_old(px.max(32));
        ui.refresh_lists();
        // Make the graphics device now (drawing the hidden window), not when the menu first opens.
        ui.render();
    });

    let stop = Arc::new(AtomicBool::new(false));
    let mut _hooks = None;
    let mut watcher = None;
    if options.take_over {
        // The hotkeys the hooks press (alone, or with Ctrl still down after Ctrl+Esc): a hotkey
        // lets the menu come to the front. Windows+mask is deliberately not one (see hooks).
        let vk = u32::from(crate::hooks::MASK_VK);
        // SAFETY: hotkeys for this window.
        unsafe {
            RegisterHotKey(Some(hwnd), 1, MOD_NOREPEAT, vk).map_err(|e| format!("Could not take over the Windows key: {}", e.message()))?;
            RegisterHotKey(Some(hwnd), 2, MOD_CONTROL | MOD_NOREPEAT, vk).map_err(|e| format!("Could not take over Ctrl+Esc: {}", e.message()))?;
        }
        watcher = crate::hooks::watch_start_buttons(Arc::clone(&buttons), Arc::clone(&stop));
        _hooks = Some(crate::hooks::Hooks::start(Arc::clone(&buttons), hwnd)?);
    } else {
        // Without the take-over, still place the menu by the Start button.
        let _ = wm_windows_api::shell::keep_com_loaded();
        if let Ok(mut b) = buttons.lock() {
            *b = crate::hooks::find_start_buttons();
        }
    }
    if options.show {
        show_menu();
    }
    let mut msg = MSG::default();
    // SAFETY: standard message loop.
    while unsafe { GetMessageW(&mut msg, None, 0, 0) }.as_bool() {
        // SAFETY: as above.
        unsafe {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }
    stop.store(true, Ordering::Release);
    drop(_hooks);
    if let Some(w) = watcher {
        let _ = w.join();
    }
    Ok(())
}

/// What [`preview`] draws.
#[derive(Debug, Clone, Copy, Default)]
pub struct PreviewOptions<'a> {
    /// Light or dark; `None` follows Windows.
    pub dark: Option<bool>,
    /// Shows search results for this text.
    pub query: Option<&'a str>,
    /// Shows All programs, its first folder open and scrolled by `scroll` DIPs.
    pub all_programs: bool,
    pub scroll: f32,
    pub scale: f32,
}

/// Renders the menu as it would open now into a PNG file, without showing a window or
/// touching the keyboard: for checking the look.
pub fn preview(path: &std::path::Path, o: PreviewOptions) -> Result<(), String> {
    let (dark, query, scale) = (o.dark, o.query, o.scale);
    use windows::Win32::Graphics::Imaging::{
        CLSID_WICImagingFactory, GUID_ContainerFormatPng, GUID_WICPixelFormat32bppPBGRA, IWICImagingFactory, WICBitmapCacheOnLoad,
        WICBitmapEncoderNoCache,
    };
    use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, CoCreateInstance};
    let _com = system::ComApartment::initialise().map_err(|e| e.to_string())?;
    let loaded = load_all((32.0 * scale) as u32);
    let store = store::default_path().map(|p| store::load(&p)).unwrap_or_default();
    let (system_dark, accent) = system::theme();
    let pal = paint::palette(dark.unwrap_or(system_dark), accent);
    let frequent = model::frequent(&store, &loaded.usage, &loaded.programs, model::FREQUENT);
    let places = model::places(&loaded.folders);
    let q = query.unwrap_or_default();
    let programs = if q.is_empty() { Vec::new() } else { model::search_programs(&loaded.programs, q, &store, SEARCH_PROGRAMS) };
    let (files, note) = if q.is_empty() {
        (Vec::new(), None)
    } else {
        match user_search::search_files(q, 3000) {
            Ok((f, _)) => (f, None),
            Err(e) => (Vec::new(), Some(file_note(&e))),
        }
    };
    let tree: Vec<TreeItem> = {
        let first = loaded.tree.iter().find(|n| matches!(n.kind, NodeKind::Folder(_))).map(|n| n.name.clone());
        model::visible_tree(&loaded.tree, &first.into_iter().collect())
    };
    let lay = layout::layout(&layout::Input {
        pins: &store.pins,
        frequent: &frequent,
        places: &places,
        query: q,
        programs: &programs,
        files: &files,
        file_note: note.as_deref(),
        searching: false,
        loading: false,
        all_programs: o.all_programs.then_some(&tree[..]),
        scroll: o.scroll,
    });
    let (w, h) = ((WIDTH * scale) as u32, (HEIGHT * scale) as u32);
    // SAFETY: COM calls on WIC and Direct2D objects created here.
    unsafe {
        let wic: IWICImagingFactory = CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER).map_err(|e| e.message())?;
        let bitmap = wic.CreateBitmap(w, h, &GUID_WICPixelFormat32bppPBGRA, WICBitmapCacheOnLoad).map_err(|e| e.message())?;
        let factory: ID2D1Factory = D2D1CreateFactory(D2D1_FACTORY_TYPE_SINGLE_THREADED, None).map_err(|e| e.message())?;
        let props = D2D1_RENDER_TARGET_PROPERTIES {
            r#type: D2D1_RENDER_TARGET_TYPE_DEFAULT,
            pixelFormat: D2D1_PIXEL_FORMAT { format: DXGI_FORMAT_B8G8R8A8_UNORM, alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED },
            dpiX: 96.0 * scale,
            dpiY: 96.0 * scale,
            ..Default::default()
        };
        let rt = factory.CreateWicBitmapRenderTarget(&bitmap, &props).map_err(|e| e.message())?;
        let fonts = Fonts::new()?;
        let picture = loaded.picture.as_ref().and_then(|p| make_bitmap(&rt, p));
        let frame = Frame {
            layout: &lay,
            hover: None,
            selected: layout::focus_order(&lay).first().copied().filter(|_| !q.is_empty()),
            pressed: None,
            query: q,
            caret: !q.is_empty(),
            user_name: &loaded.user_name,
            picture: picture.as_ref(),
            backdrop: false,
            scrollbar_hot: false,
        };
        let mut cache: HashMap<String, Option<ID2D1Bitmap>> = HashMap::new();
        let mut icon = |t: &str, dips: f32| {
            let px = (dips * scale).round() as u32;
            cache.entry(icon_key(t, px)).or_insert_with(|| system::icon(t, px).and_then(|p| make_bitmap(&rt, &p))).clone()
        };
        rt.BeginDraw();
        paint::paint(&rt, &fonts, &pal, &frame, &mut icon)?;
        rt.EndDraw(None, None).map_err(|e| e.message())?;

        let stream = wic.CreateStream().map_err(|e| e.message())?;
        stream.InitializeFromFilename(&HSTRING::from(path.to_string_lossy().as_ref()), windows::Win32::Foundation::GENERIC_WRITE.0).map_err(|e| e.message())?;
        let encoder = wic.CreateEncoder(&GUID_ContainerFormatPng, std::ptr::null()).map_err(|e| e.message())?;
        encoder.Initialize(&stream, WICBitmapEncoderNoCache).map_err(|e| e.message())?;
        let mut frame_encode = None;
        encoder.CreateNewFrame(&mut frame_encode, std::ptr::null_mut()).map_err(|e| e.message())?;
        let frame_encode = frame_encode.ok_or("no PNG frame")?;
        frame_encode.Initialize(None).map_err(|e| e.message())?;
        frame_encode.WriteSource(&bitmap, std::ptr::null()).map_err(|e| e.message())?;
        frame_encode.Commit().map_err(|e| e.message())?;
        encoder.Commit().map_err(|e| e.message())?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_frame_lost_with_the_device_is_drawn_again_at_once_but_not_forever() {
        let mut calls = 0;
        assert!(draw_retrying(|| {
            calls += 1;
            calls == 2
        }));
        assert_eq!(calls, 2, "drawn again on a new device");
        let mut calls = 0;
        assert!(!draw_retrying(|| {
            calls += 1;
            false
        }));
        assert_eq!(calls, 2, "gives up after the second loss; the next redraw tries again");
        let mut calls = 0;
        assert!(draw_retrying(|| {
            calls += 1;
            true
        }));
        assert_eq!(calls, 1);
    }

    #[test]
    fn the_program_list_is_read_once_then_again_only_when_a_minute_old() {
        let now = Instant::now();
        assert!(should_reload(None, false, now), "never read");
        assert!(!should_reload(None, true, now), "already being read");
        assert!(!should_reload(Some(now), false, now + Duration::from_secs(5)), "opening again soon reuses it");
        assert!(should_reload(Some(now), false, now + RELOAD_AFTER), "a minute later it is read again");
        assert!(!should_reload(Some(now), true, now + RELOAD_AFTER * 2));
    }
}
