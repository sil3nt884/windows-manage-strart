//! The main window: a navigation pane (Search, Applications, Removal, Disk, Status) on Mica,
//! pages with icon command bars, background work that reports back through the message loop,
//! and the indexing engine.

use std::cell::RefCell;
use std::path::PathBuf;
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Mutex};

use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{BeginPaint, BLACK_BRUSH, CreateSolidBrush, DeleteObject, EndPaint, FillRect, FrameRect, GetStockObject, HBRUSH, HGDIOBJ, PAINTSTRUCT};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Controls::{DRAWITEMSTRUCT, LVN_COLUMNCLICK, LVN_GETDISPINFOW, NM_DBLCLK, NMHDR, NMLISTVIEW, NMLVDISPINFOW};
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::WindowsAndMessaging::{
    CW_USEDEFAULT, CreateWindowExW, DefWindowProcW, DispatchMessageW, GetClientRect, GetMessageW, IDC_ARROW, IsDialogMessageW,
    KillTimer, LoadCursorW, MINMAXINFO, MSG, PostMessageW, PostQuitMessage, RegisterClassExW, SW_SHOW, SWP_NOACTIVATE,
    SWP_NOZORDER, SetTimer, SetWindowPos, ShowWindow, TranslateMessage, WM_APP, WM_COMMAND, WM_CREATE, WM_CTLCOLOREDIT,
    WM_CTLCOLORLISTBOX, WM_CTLCOLORSTATIC, WM_DESTROY, WM_DPICHANGED, WM_DRAWITEM, WM_ERASEBKGND, WM_GETMINMAXINFO, WM_NOTIFY,
    WM_PAINT, WM_SETTINGCHANGE, WM_SIZE, WM_TIMER, WNDCLASSEXW, WS_CLIPCHILDREN, WS_EX_CONTROLPARENT, WS_OVERLAPPEDWINDOW,
};
use windows::core::{PCWSTR, w};

use wm_core::Scope;
use wm_engine::Engine;
use wm_engine::ipc::{self, Request};

use crate::gui::{self, Align, Table, scale};
use crate::startup::Startup;
use crate::theme::{self, Mode};
use crate::treemap_view;
use crate::widgets::{self, Style};

const CLASS: PCWSTR = w!("WindowsManager.MainWindow");
const WM_APP_TASK: u32 = WM_APP + 1;
/// Shows a page: wparam = page index (0 Search, 1 Applications, 2 Removal, 3 Storage, 4 Disk,
/// 5 Status).
pub const WM_APP_PAGE: u32 = WM_APP + 2;
/// Sets the theme: wparam = 0 as Windows, 1 light, 2 dark.
pub const WM_APP_THEME: u32 = WM_APP + 3;
/// Sent by Windows when the accent colour changes.
const WM_DWMCOLORIZATIONCOLORCHANGED: u32 = 0x0320;
pub const CLASS_NAME: PCWSTR = CLASS;
const TIMER_STATUS: usize = 1;

pub(crate) const PAGE_TITLES: [&str; 6] = ["Search", "Applications", "Removal and recovery", "Storage", "Disk", "Status and activity"];
pub(crate) const PAGE_STORAGE: usize = 3;
pub(crate) const PAGE_DISK: usize = 4;
pub(crate) const PAGE_STATUS: usize = 5;

pub(crate) mod id {
    pub const NAV: u16 = 20;
    pub const SCOPE_BADGE: u16 = 30;
    pub const THEME: u16 = 31;
    pub const ISOLATION: u16 = 32;
    pub const S_EDIT: u16 = 100;
    pub const S_TABLE: u16 = 101;
    pub const S_OPEN: u16 = 102;
    pub const S_FOLDER: u16 = 103;
    pub const S_COPY: u16 = 104;
    pub const S_PROPS: u16 = 105;
    pub const S_REMOVE: u16 = 106;
    pub const A_FILTER: u16 = 200;
    pub const A_HIDDEN: u16 = 201;
    pub const A_REFRESH: u16 = 202;
    pub const A_TABLE: u16 = 203;
    pub const A_LAUNCH: u16 = 204;
    pub const A_ADMIN: u16 = 205;
    pub const A_FOLDER: u16 = 206;
    pub const A_SHORTCUT: u16 = 207;
    pub const A_PROPS: u16 = 208;
    pub const A_FAV: u16 = 209;
    pub const A_UNINSTALL: u16 = 210;
    pub const A_LEFTOVERS: u16 = 211;
    pub const A_MANUAL: u16 = 212;
    pub const R_MODE: u16 = 300;
    pub const R_TOGGLE: u16 = 301;
    pub const R_EXECUTE: u16 = 302;
    pub const R_DISCARD: u16 = 303;
    pub const R_PLAN: u16 = 304;
    pub const R_HISTORY: u16 = 305;
    pub const R_RESTORE: u16 = 306;
    pub const R_RETRY: u16 = 307;
    pub const R_CLOSE: u16 = 308;
    pub const R_END: u16 = 309;
    pub const R_OWN: u16 = 310;
    pub const R_RESTART: u16 = 311;
    pub const R_REFRESH: u16 = 312;
    pub const R_EXCLUDE: u16 = 313;
    pub const D_CHOOSE: u16 = 400;
    pub const D_ANALYSE: u16 = 401;
    pub const D_UP: u16 = 402;
    pub const D_VIEW: u16 = 403;
    pub const D_TABLE: u16 = 404;
    pub const D_OPEN: u16 = 405;
    pub const D_FOLDER: u16 = 406;
    pub const D_CLEAN: u16 = 407;
    pub const D_CANCEL: u16 = 408;
    pub const D_DELETE: u16 = 409;
    pub const D_RESTART: u16 = 410;
    pub const ST_TABLE: u16 = 500;
    pub const ST_ACTIVITY: u16 = 501;
    pub const ST_PAUSE: u16 = 502;
    pub const ST_RESUME: u16 = 503;
    pub const ST_RESCAN: u16 = 504;
    pub const ST_SCOPE: u16 = 505;
    pub const SG_REFRESH: u16 = 600;
    pub const ST_REFRESH: u16 = 506;
}

/// Icons (Segoe Fluent Icons / Segoe MDL2 Assets code points).
pub(crate) mod glyph {
    pub const APP: char = '\u{E912}';
    pub const SEARCH: char = '\u{E721}';
    pub const APPS: char = '\u{E71D}';
    pub const DELETE: char = '\u{E74D}';
    pub const DISK: char = '\u{EDA2}';
    pub const STATUS: char = '\u{E9D9}';
    pub const OPEN: char = '\u{E8E5}';
    pub const FOLDER_OPEN: char = '\u{E838}';
    pub const COPY: char = '\u{E8C8}';
    pub const INFO: char = '\u{E946}';
    pub const REFRESH: char = '\u{E72C}';
    pub const PLAY: char = '\u{E768}';
    pub const SHIELD: char = '\u{EA18}';
    pub const LINK: char = '\u{E71B}';
    pub const STAR: char = '\u{E734}';
    pub const LIST: char = '\u{E8FD}';
    pub const EDIT: char = '\u{E70F}';
    pub const CHECKS: char = '\u{E73A}';
    pub const CANCEL: char = '\u{E711}';
    pub const UNDO: char = '\u{E7A7}';
    pub const SYNC: char = '\u{E895}';
    pub const CLOSE: char = '\u{E8BB}';
    pub const STOP: char = '\u{E71A}';
    pub const PERMISSIONS: char = '\u{E8D7}';
    pub const POWER: char = '\u{E7E8}';
    pub const PICK_FOLDER: char = '\u{E8DA}';
    pub const CHART: char = '\u{EB05}';
    pub const UP: char = '\u{E74A}';
    pub const PAUSE: char = '\u{E769}';
    pub const LOCK: char = '\u{E72E}';
    pub const COMPUTER: char = '\u{E770}';
}

/// Where the index is maintained.
pub(crate) enum EngineLink {
    Embedded(Engine),
    Service,
    Stopped(String),
}

pub(crate) type Done = Box<dyn FnOnce(&mut App) + Send>;

static MAILBOX: Mutex<Vec<Done>> = Mutex::new(Vec::new());

/// What the window starts with.
#[derive(Debug)]
pub struct Launch {
    pub startup: Startup,
    pub scope: Scope,
    pub user_sid: Option<String>,
    /// The settings file (`windows-manager.ini`) the window keeps up to date, if any.
    pub config_path: Option<std::path::PathBuf>,
    /// The theme the settings file asks for, which wins over the saved one.
    pub config_theme: Option<String>,
    /// Saves `scope` as the saved choice, logging this note, unless it is already saved. Done
    /// once the index has passed its integrity check, like every change the window makes.
    pub scope_note: Option<String>,
    /// Notes from the start for the activity log, written once the check has passed.
    pub notes: Vec<(wm_core::settings::Level, &'static str, String)>,
}

pub(crate) struct SearchPage {
    pub edit: HWND,
    pub status: HWND,
    pub table: Table,
    pub buttons: Vec<HWND>,
    pub hits: Vec<wm_search::Hit>,
    pub generation: u64,
    pub searcher: Option<wm_search::Searcher>,
    pub sort: wm_search::Sort,
}

pub(crate) struct AppsPage {
    pub filter: HWND,
    pub hidden: HWND,
    pub refresh: HWND,
    pub status: HWND,
    pub table: Table,
    pub buttons: Vec<HWND>,
    pub all: Vec<wm_apps::inventory::LibraryEntry>,
    /// Icon per entry of `all`.
    pub icons: Vec<i32>,
    pub shown: Vec<usize>,
    /// Set while several uninstallers run one after another: "stop after this one".
    pub queue_stop: Option<std::sync::Arc<std::sync::atomic::AtomicBool>>,
}

pub(crate) struct RemovalPage {
    pub summary: HWND,
    pub mode_label: HWND,
    pub mode: HWND,
    pub include: HWND,
    pub exclude: HWND,
    pub execute: HWND,
    pub discard: HWND,
    pub plan_table: Table,
    pub history_label: HWND,
    pub history_table: Table,
    pub buttons: Vec<HWND>,
    pub plan: Option<wm_removal::model::Plan>,
    pub facts: Option<wm_removal::planner::AppFacts>,
    pub history: Vec<wm_removal::execute::HistoryItem>,
}

#[derive(Debug, Clone)]
pub(crate) enum DiskRow {
    Node(usize, String),
    Path(PathBuf, String),
    /// A kind in the "By kind" list; opening it lists that kind's files.
    Kind(wm_disk::sort::Kind),
    Info,
}

pub(crate) struct DiskPage {
    pub root_label: HWND,
    pub choose: HWND,
    pub analyse: HWND,
    pub up: HWND,
    pub view: HWND,
    pub status: HWND,
    pub map: HWND,
    pub table: Table,
    pub buttons: Vec<HWND>,
    pub root: PathBuf,
    pub tree: Option<Arc<wm_disk::Tree>>,
    pub current: usize,
    pub rows: Vec<DiskRow>,
    pub map_nodes: Vec<usize>,
    pub cancel: Arc<AtomicBool>,
    pub duplicates: Option<Vec<wm_disk::duplicates::Group>>,
    /// Every file sorted into a kind with deletion advice, measured with the tree.
    pub sorted: Option<Arc<wm_disk::sort::Sorted>>,
    /// The kind opened in the "By kind" view.
    pub kind: Option<wm_disk::sort::Kind>,
    /// Deleted (or being deleted) since the folder was measured: left out of the lists.
    pub hidden: std::collections::HashSet<PathBuf>,
    /// What the Storage page shows: from the last measurement, this session's or a saved one.
    pub summary: Option<crate::storage_view::Summary>,
}

pub(crate) struct StoragePage {
    pub view: HWND,
    pub refresh: HWND,
    /// The saved measurement was looked for, or measuring was started (once, until the
    /// scope or folder changes).
    pub requested: bool,
    /// The saved measurement is being read.
    pub loading: bool,
}

pub(crate) struct StatusPage {
    pub table: Table,
    pub activity_label: HWND,
    pub activity: Table,
    pub buttons: Vec<HWND>,
}

/// How starting indexing ended (the service, an engine in the application, or why not) and
/// what to record about it.
type EngineStart = (Result<Option<Engine>, String>, Vec<(wm_core::settings::Level, String)>);

/// State of the work done in the background for the window.
#[derive(Default)]
pub(crate) struct Background {
    /// The service's last status answer, asked in the background.
    pub engine_cache: Vec<(String, String)>,
    /// The service is being asked for its status.
    pub engine_polling: bool,
    /// Counts the starts of indexing; a start that finishes after a newer one is stopped again.
    pub engine_generation: u64,
    /// Index counts for the Status page, measured in the background.
    pub counts: Vec<(String, String)>,
    pub counted: Option<std::time::Instant>,
    pub counting: bool,
}

pub(crate) struct App {
    pub hwnd: HWND,
    pub dpi: u32,
    pub nav: Vec<HWND>,
    pub title: HWND,
    pub scope_badge: HWND,
    pub isolation: HWND,
    pub theme_button: HWND,
    pub config_path: Option<std::path::PathBuf>,
    pub theme_mode: Mode,
    /// Bordered list areas of each page.
    pub cards: Vec<Vec<RECT>>,
    pub page: usize,
    pub startup: Startup,
    pub scope: Scope,
    pub user_sid: Option<String>,
    pub utc_offset: i64,
    pub engine: EngineLink,
    pub search: SearchPage,
    pub apps: AppsPage,
    pub removal: RemovalPage,
    pub disk: DiskPage,
    pub storage: StoragePage,
    pub status: StatusPage,
    /// Queues for database writes, slow reads and deletion, so the window never waits.
    pub jobs: crate::jobs::Jobs,
    pub background: Background,
    /// The index's integrity check, run in the background at start.
    pub integrity: crate::startup::Integrity,
    /// The scope note from [`Launch::scope_note`], saved by `after_create`.
    scope_note: Option<String>,
    start_notes: Vec<(wm_core::settings::Level, &'static str, String)>,
}

thread_local! {
    static APP: RefCell<Option<Box<App>>> = const { RefCell::new(None) };
    static PENDING: RefCell<Option<Launch>> = const { RefCell::new(None) };
}

/// Runs `f` with the application state. The state is taken out while `f` runs, so messages that
/// arrive meanwhile (from a dialog's message loop, for example) find no state and get default
/// handling instead of a conflicting borrow.
pub(crate) fn with_app<R>(f: impl FnOnce(&mut App) -> R) -> Option<R> {
    let mut app = APP.with(|c| c.borrow_mut().take())?;
    let r = f(&mut app);
    APP.with(|c| *c.borrow_mut() = Some(app));
    Some(r)
}

/// Runs `work` on a new thread; its result is applied on the window's thread.
pub(crate) fn spawn(hwnd: HWND, work: impl FnOnce() -> Done + Send + 'static) {
    let target = hwnd.0 as isize;
    std::thread::spawn(move || {
        let done = work();
        post(target, done);
    });
}

/// Runs `work` on `queue` behind the jobs already there, then applies its result on the
/// window's thread with `then`.
pub(crate) fn queue_then<T: Send + 'static>(
    queue: &crate::jobs::Queue,
    hwnd: HWND,
    work: impl FnOnce(crate::jobs::Db<'_>) -> T + Send + 'static,
    then: impl FnOnce(&mut App, T) + Send + 'static,
) {
    let target = hwnd.0 as isize;
    queue.push(move |db| {
        let result = work(db);
        post(target, Box::new(move |app: &mut App| then(app, result)));
    });
}

pub(crate) fn post(target: isize, done: Done) {
    if let Ok(mut m) = MAILBOX.lock() {
        m.push(done);
    }
    // SAFETY: posting to our own window; a closed window simply drops the message.
    unsafe {
        let _ = PostMessageW(Some(HWND(target as *mut _)), WM_APP_TASK, WPARAM(0), LPARAM(0));
    }
}

pub fn run(launch: Launch) -> Result<(), String> {
    treemap_view::register();
    crate::storage_view::register();
    // SAFETY: standard class registration and window creation on this thread.
    let hwnd = unsafe {
        let instance = GetModuleHandleW(None).map_err(|e| e.to_string())?;
        let class = WNDCLASSEXW {
            cbSize: size_of::<WNDCLASSEXW>() as u32,
            lpfnWndProc: Some(window_proc),
            hInstance: instance.into(),
            hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
            // The window paints its whole client area itself (WM_PAINT).
            hbrBackground: HBRUSH::default(),
            lpszClassName: CLASS,
            ..Default::default()
        };
        if RegisterClassExW(&class) == 0 {
            return Err("the window class could not be registered".into());
        }
        PENDING.with(|p| *p.borrow_mut() = Some(launch));
        let title = gui::wide(crate::APP_TITLE);
        CreateWindowExW(
            WS_EX_CONTROLPARENT,
            CLASS,
            PCWSTR(title.as_ptr()),
            WS_OVERLAPPEDWINDOW | WS_CLIPCHILDREN,
            CW_USEDEFAULT,
            CW_USEDEFAULT,
            1360,
            880,
            None,
            None,
            Some(instance.into()),
            None,
        )
        .map_err(|e| e.to_string())?
    };
    // SAFETY: message loop for the window this thread owns.
    unsafe {
        let _ = ShowWindow(hwnd, SW_SHOW);
        let mut msg = MSG::default();
        while GetMessageW(&mut msg, None, 0, 0).as_bool() {
            if !IsDialogMessageW(hwnd, &msg).as_bool() {
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        }
    }
    Ok(())
}

fn loword(v: usize) -> u16 {
    (v & 0xFFFF) as u16
}
fn hiword(v: usize) -> u16 {
    ((v >> 16) & 0xFFFF) as u16
}

unsafe extern "system" fn window_proc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    match msg {
        WM_CREATE => {
            let Some(launch) = PENDING.with(|p| p.borrow_mut().take()) else { return LRESULT(-1) };
            let app = App::new(hwnd, launch);
            APP.with(|c| *c.borrow_mut() = Some(Box::new(app)));
            with_app(|a| {
                a.layout();
                a.after_create();
            });
            // SAFETY: valid window owned by this thread.
            unsafe {
                SetTimer(Some(hwnd), TIMER_STATUS, 1000, None);
            }
            LRESULT(0)
        }
        WM_SIZE => {
            with_app(App::layout);
            LRESULT(0)
        }
        WM_GETMINMAXINFO => {
            // SAFETY: lparam points to the MINMAXINFO for this message.
            let info = unsafe { &mut *(lparam.0 as *mut MINMAXINFO) };
            // SAFETY: valid window.
            let dpi = unsafe { GetDpiForWindow(hwnd) }.max(96);
            info.ptMinTrackSize.x = scale(980, dpi);
            info.ptMinTrackSize.y = scale(640, dpi);
            LRESULT(0)
        }
        WM_DPICHANGED => {
            // SAFETY: lparam points to the suggested rectangle for this message.
            let r = unsafe { &*(lparam.0 as *const RECT) };
            // SAFETY: valid window.
            unsafe {
                let _ = SetWindowPos(hwnd, None, r.left, r.top, r.right - r.left, r.bottom - r.top, SWP_NOZORDER | SWP_NOACTIVATE);
            }
            with_app(|a| {
                // SAFETY: valid window.
                a.dpi = unsafe { GetDpiForWindow(hwnd) };
                a.restyle();
            });
            LRESULT(0)
        }
        WM_SETTINGCHANGE | WM_DWMCOLORIZATIONCOLORCHANGED => {
            let colours_changed = msg == WM_DWMCOLORIZATIONCOLORCHANGED || {
                let p = PCWSTR(lparam.0 as *const u16);
                // SAFETY: for WM_SETTINGCHANGE lparam is null or a NUL-terminated section name.
                !p.is_null() && unsafe { p.to_string() }.is_ok_and(|s| s == "ImmersiveColorSet")
            };
            if colours_changed {
                with_app(App::restyle);
            }
            // SAFETY: default handling as well.
            unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
        }
        WM_ERASEBKGND => LRESULT(1),
        WM_PAINT => {
            paint(hwnd);
            LRESULT(0)
        }
        WM_DRAWITEM => {
            // SAFETY: WM_DRAWITEM carries a DRAWITEMSTRUCT valid for the call.
            let drawn = unsafe { widgets::draw(&*(lparam.0 as *const DRAWITEMSTRUCT)) };
            LRESULT(isize::from(drawn))
        }
        WM_CTLCOLORSTATIC | WM_CTLCOLOREDIT | WM_CTLCOLORLISTBOX => {
            // SAFETY: default handling when the theme has no answer.
            theme::control_color(msg, wparam, lparam).unwrap_or_else(|| unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) })
        }
        WM_NOTIFY => {
            // SAFETY: WM_NOTIFY carries an NMHDR (or a larger structure starting with one).
            let hdr = unsafe { &*(lparam.0 as *const NMHDR) };
            if hdr.code == LVN_GETDISPINFOW {
                // SAFETY: LVN_GETDISPINFOW carries an NMLVDISPINFOW.
                unsafe { gui::answer_display_info(lparam.0 as *mut NMLVDISPINFOW) };
                return LRESULT(0);
            }
            let control = hdr.idFrom as u16;
            let code = hdr.code;
            let column = if code == LVN_COLUMNCLICK {
                // SAFETY: LVN_COLUMNCLICK carries an NMLISTVIEW.
                Some(unsafe { (*(lparam.0 as *const NMLISTVIEW)).iSubItem })
            } else {
                None
            };
            let click = if code == windows::Win32::UI::Controls::NM_CLICK {
                // SAFETY: NM_CLICK from a ListView carries an NMITEMACTIVATE.
                Some(unsafe { (*(lparam.0 as *const windows::Win32::UI::Controls::NMITEMACTIVATE)).ptAction })
            } else {
                None
            };
            let key = if code == windows::Win32::UI::Controls::LVN_KEYDOWN {
                // SAFETY: LVN_KEYDOWN carries an NMLVKEYDOWN.
                Some(unsafe { (*(lparam.0 as *const windows::Win32::UI::Controls::NMLVKEYDOWN)).wVKey })
            } else {
                None
            };
            with_app(|a| {
                if code == NM_DBLCLK {
                    a.double_click(control);
                } else if let Some(c) = column {
                    a.column_click(control, c);
                } else if let Some(p) = click {
                    a.list_click(control, p);
                } else if let Some(k) = key {
                    a.list_key(control, k);
                }
            });
            LRESULT(0)
        }
        WM_COMMAND => {
            let (control, mut code) = (loword(wparam.0), hiword(wparam.0));
            let sender = HWND(lparam.0 as *mut _);
            if widgets::is_widget(sender) {
                // Quick second clicks arrive as BN_DOUBLECLICKED: they are clicks too.
                const BN_DOUBLECLICKED: u16 = 5;
                if code == BN_DOUBLECLICKED {
                    code = 0;
                }
                if code == 0 {
                    widgets::clicked(sender);
                }
            }
            with_app(|a| a.command(control, u32::from(code)));
            LRESULT(0)
        }
        WM_TIMER => {
            drain_mailbox();
            with_app(App::tick);
            LRESULT(0)
        }
        crate::storage_view::WM_STORAGE_PICK => {
            with_app(|a| a.storage_pick(wparam.0));
            LRESULT(0)
        }
        treemap_view::WM_TREEMAP_PICK => {
            with_app(|a| a.treemap_pick(wparam.0, lparam.0 == 1));
            LRESULT(0)
        }
        WM_APP_PAGE => {
            with_app(|a| a.go_to(wparam.0.min(PAGE_TITLES.len() - 1)));
            LRESULT(0)
        }
        WM_APP_THEME => {
            let mode = match wparam.0 {
                1 => Mode::Light,
                2 => Mode::Dark,
                _ => Mode::System,
            };
            with_app(|a| a.set_theme_mode(mode));
            LRESULT(0)
        }
        WM_APP_TASK => {
            drain_mailbox();
            LRESULT(0)
        }
        WM_DESTROY => {
            // SAFETY: valid window.
            unsafe {
                let _ = KillTimer(Some(hwnd), TIMER_STATUS);
            }
            if let Some(app) = APP.with(|c| c.borrow_mut().take()) {
                app.shutdown();
            }
            // SAFETY: ends this thread's message loop.
            unsafe { PostQuitMessage(0) };
            LRESULT(0)
        }
        // SAFETY: default handling for everything else.
        _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
    }
}

/// Paints the window background: the navigation pane (transparent over Mica, or solid), the
/// page background and the borders of the list areas. Uses only the theme, never the
/// application state, so it works while a dialog is open.
fn paint(hwnd: HWND) {
    let p = theme::palette();
    let dpi = theme::dpi();
    let side = scale(theme::SIDEBAR, dpi);
    // SAFETY: standard painting of our own window; brushes created here are deleted here.
    unsafe {
        let mut ps = PAINTSTRUCT::default();
        let dc = BeginPaint(hwnd, &mut ps);
        let mut client = RECT::default();
        let _ = GetClientRect(hwnd, &mut client);
        let content = CreateSolidBrush(p.content);
        let pane = RECT { left: 0, top: 0, right: side, bottom: client.bottom };
        if theme::mica() {
            // Black with zero alpha lets the Mica backdrop show through.
            FillRect(dc, &pane, HBRUSH(GetStockObject(BLACK_BRUSH).0));
        } else {
            let b = CreateSolidBrush(p.sidebar);
            FillRect(dc, &pane, b);
            let _ = DeleteObject(HGDIOBJ(b.0));
        }
        FillRect(dc, &RECT { left: side, top: 0, right: client.right, bottom: client.bottom }, content);
        let _ = DeleteObject(HGDIOBJ(content.0));
        let border = CreateSolidBrush(p.border);
        let surface = CreateSolidBrush(p.surface);
        FillRect(dc, &RECT { left: side, top: 0, right: side + 1, bottom: client.bottom }, border);
        for r in theme::cards() {
            FillRect(dc, &r, surface);
            FrameRect(dc, &r, border);
        }
        let _ = DeleteObject(HGDIOBJ(border.0));
        let _ = DeleteObject(HGDIOBJ(surface.0));
        let header = RECT { left: scale(12, dpi), top: scale(12, dpi), right: side - scale(12, dpi), bottom: scale(52, dpi) };
        widgets::paint_pane_title(hwnd, dc, header, glyph::APP, crate::APP_TITLE);
        let _ = EndPaint(hwnd, &ps);
    }
}

/// Applies finished background work. While the state is in use (a dialog is open), the work
/// stays queued and the next timer tick or task message applies it.
fn drain_mailbox() {
    loop {
        if !APP.with(|c| c.borrow().is_some()) {
            return;
        }
        let job = MAILBOX.lock().ok().and_then(|mut m| (!m.is_empty()).then(|| m.remove(0)));
        let Some(job) = job else { return };
        with_app(|a| job(a));
    }
}

/// FILETIME now and the local offset from UTC.
pub(crate) fn clock() -> wm_search::Clock {
    use windows::Win32::Foundation::FILETIME;
    use windows::Win32::Storage::FileSystem::FileTimeToLocalFileTime;
    use windows::Win32::System::SystemInformation::GetSystemTimeAsFileTime;
    // SAFETY: plain out-parameters.
    unsafe {
        let utc = GetSystemTimeAsFileTime();
        let mut local = FILETIME::default();
        let _ = FileTimeToLocalFileTime(&utc, &mut local);
        let ft = |f: FILETIME| (i64::from(f.dwHighDateTime) << 32) | i64::from(f.dwLowDateTime);
        let now = ft(utc);
        wm_search::Clock { now_ft: now, utc_offset_minutes: (ft(local) - now) / 600_000_000 }
    }
}

impl App {
    fn new(hwnd: HWND, launch: Launch) -> Self {
        // SAFETY: valid window.
        let dpi = unsafe { GetDpiForWindow(hwnd) };
        let theme_mode = match &launch.config_theme {
            Some(t) => Mode::parse(t),
            None => wm_core::settings::get(&launch.startup.database, Mode::SETTING).ok().flatten().map_or(Mode::System, |s| Mode::parse(&s)),
        };
        // The theme exists before the controls, which register with it as they are made.
        theme::apply(hwnd, theme_mode, dpi);
        let utc_offset = clock().utc_offset_minutes;
        let b = |text: &str, id: u16, g: char| widgets::button(hwnd, text, id, Some(g), Style::Normal);
        let styled = |text: &str, id: u16, g: char, style: Style| widgets::button(hwnd, text, id, Some(g), style);
        let secondary = |text: &str| {
            let h = gui::label(hwnd, text);
            theme::mark_secondary(h);
            h
        };

        let nav_glyphs = [glyph::SEARCH, glyph::APPS, glyph::DELETE, glyph::CHART, glyph::DISK, glyph::STATUS];
        let nav = PAGE_TITLES.iter().zip(nav_glyphs).enumerate().map(|(i, (t, g))| styled(t, id::NAV + i as u16, g, Style::Nav)).collect();
        let title = gui::label(hwnd, PAGE_TITLES[0]);
        theme::mark_title(title);
        let scope_badge = styled("", id::SCOPE_BADGE, glyph::LOCK, Style::Subtle);
        let theme_button = styled(theme_mode.label(), id::THEME, theme_mode.glyph(), Style::Subtle);
        let isolation = widgets::button(hwnd, "Isolate to a folder", id::ISOLATION, None, Style::Switch);
        widgets::set_selected(isolation, launch.scope.is_isolated());

        let search = SearchPage {
            edit: gui::edit(hwnd, id::S_EDIT, "Search files, folders, registry and applications"),
            status: secondary(""),
            table: Table::new(hwnd, id::S_TABLE, true),
            buttons: vec![
                styled("Open", id::S_OPEN, glyph::OPEN, Style::Primary),
                b("Open folder", id::S_FOLDER, glyph::FOLDER_OPEN),
                b("Copy path", id::S_COPY, glyph::COPY),
                b("Properties", id::S_PROPS, glyph::INFO),
                b("Review removal…", id::S_REMOVE, glyph::DELETE),
            ],
            hits: Vec::new(),
            generation: 0,
            searcher: None,
            sort: wm_search::Sort::default(),
        };
        let apps = AppsPage {
            filter: gui::edit(hwnd, id::A_FILTER, "Filter by name or publisher"),
            hidden: widgets::button(hwnd, "Updates and system components", id::A_HIDDEN, None, Style::Switch),
            refresh: b("Refresh", id::A_REFRESH, glyph::REFRESH),
            status: secondary("Reading installed applications…"),
            table: Table::new(hwnd, id::A_TABLE, true),
            buttons: vec![
                styled("Launch", id::A_LAUNCH, glyph::PLAY, Style::Primary),
                b("Run as administrator", id::A_ADMIN, glyph::SHIELD),
                b("Open folder", id::A_FOLDER, glyph::FOLDER_OPEN),
                b("Create shortcut", id::A_SHORTCUT, glyph::LINK),
                b("Properties", id::A_PROPS, glyph::INFO),
                b("Favourite", id::A_FAV, glyph::STAR),
                styled("Uninstall…", id::A_UNINSTALL, glyph::DELETE, Style::Danger),
                b("Review leftovers…", id::A_LEFTOVERS, glyph::LIST),
                b("Manual removal…", id::A_MANUAL, glyph::EDIT),
            ],
            all: Vec::new(),
            icons: Vec::new(),
            shown: Vec::new(),
            queue_stop: None,
        };
        let history_label = gui::label(hwnd, "History — removed items stay in quarantine and can be restored");
        theme::mark_strong(history_label);
        let removal = RemovalPage {
            summary: secondary("No removal plan. Plan one from Applications (Review leftovers / Manual removal), Search or Disk."),
            mode_label: gui::label(hwnd, "Mode"),
            mode: gui::combo(hwnd, id::R_MODE, &["Standard", "Advanced", "Force"]),
            include: b("Include", id::R_TOGGLE, glyph::CHECKS),
            exclude: b("Exclude", id::R_EXCLUDE, glyph::CANCEL),
            execute: styled("Remove ticked…", id::R_EXECUTE, glyph::DELETE, Style::Danger),
            discard: b("Discard plan", id::R_DISCARD, glyph::CLOSE),
            plan_table: Table::new(hwnd, id::R_PLAN, true),
            history_label,
            history_table: Table::new(hwnd, id::R_HISTORY, true),
            buttons: vec![
                styled("Restore", id::R_RESTORE, glyph::UNDO, Style::Primary),
                b("Retry", id::R_RETRY, glyph::SYNC),
                b("Ask programs to close, retry", id::R_CLOSE, glyph::CLOSE),
                b("End programs, retry (Force)", id::R_END, glyph::STOP),
                b("Take ownership, retry", id::R_OWN, glyph::PERMISSIONS),
                b("Delete at restart", id::R_RESTART, glyph::POWER),
                b("Refresh", id::R_REFRESH, glyph::REFRESH),
            ],
            plan: None,
            facts: None,
            history: Vec::new(),
        };
        let disk_root = match &launch.scope {
            Scope::Folder(f) => f.folder.clone(),
            Scope::Computer => std::env::var_os("SystemDrive").map(|d| PathBuf::from(format!("{}\\", d.to_string_lossy()))).unwrap_or_else(|| PathBuf::from(r"C:\")),
        };
        let disk = DiskPage {
            root_label: gui::label(hwnd, ""),
            choose: b("Choose folder…", id::D_CHOOSE, glyph::PICK_FOLDER),
            analyse: styled("Analyse", id::D_ANALYSE, glyph::CHART, Style::Primary),
            up: b("Up", id::D_UP, glyph::UP),
            view: gui::combo(
                hwnd,
                id::D_VIEW,
                &[
                    "Contents of this folder",
                    "Where to free space",
                    "By kind (documents, pictures, …)",
                    "Largest files",
                    "Largest folders",
                    "By extension",
                    "By application",
                    "Empty folders",
                    "Temporary files and caches",
                    "Duplicate files",
                ],
            ),
            status: secondary("Press Analyse to measure this folder from the index."),
            map: treemap_view::create(hwnd),
            table: Table::new(hwnd, id::D_TABLE, true),
            buttons: vec![
                b("Open", id::D_OPEN, glyph::OPEN),
                b("Open folder", id::D_FOLDER, glyph::FOLDER_OPEN),
                styled("Delete now", id::D_DELETE, glyph::DELETE, Style::Danger),
                b("Delete at restart…", id::D_RESTART, glyph::POWER),
                b("Review cleanup…", id::D_CLEAN, glyph::CHECKS),
                b("Cancel", id::D_CANCEL, glyph::CANCEL),
            ],
            root: disk_root,
            tree: None,
            current: 0,
            rows: Vec::new(),
            map_nodes: Vec::new(),
            cancel: Arc::new(AtomicBool::new(false)),
            duplicates: None,
            sorted: None,
            kind: None,
            hidden: std::collections::HashSet::new(),
            summary: None,
        };
        let storage = StoragePage { view: crate::storage_view::create(hwnd), refresh: b("Refresh", id::SG_REFRESH, glyph::REFRESH), requested: false, loading: false };
        let activity_label = gui::label(hwnd, "Activity");
        theme::mark_strong(activity_label);
        let status = StatusPage {
            table: Table::new(hwnd, id::ST_TABLE, false),
            activity_label,
            activity: Table::new(hwnd, id::ST_ACTIVITY, false),
            buttons: vec![
                b("Pause indexing", id::ST_PAUSE, glyph::PAUSE),
                b("Resume", id::ST_RESUME, glyph::PLAY),
                b("Rescan", id::ST_RESCAN, glyph::SYNC),
                b("Change scope…", id::ST_SCOPE, glyph::PICK_FOLDER),
                b("Refresh", id::ST_REFRESH, glyph::REFRESH),
            ],
        };
        for t in [&search.table, &apps.table, &removal.plan_table, &removal.history_table, &disk.table, &status.activity] {
            t.use_icons();
        }
        removal.plan_table.use_checkboxes();
        let mut app = Self {
            hwnd,
            dpi,
            nav,
            title,
            scope_badge,
            isolation,
            theme_button,
            config_path: launch.config_path.clone(),
            theme_mode,
            cards: vec![Vec::new(); PAGE_TITLES.len()],
            page: 0,
            jobs: {
                let target = hwnd.0 as isize;
                crate::jobs::Jobs::start(&launch.startup.index_path, move |outcome| {
                    post(target, Box::new(move |app: &mut App| app.integrity_checked(outcome)));
                })
            },
            integrity: crate::startup::Integrity::Checking,
            scope_note: launch.scope_note,
            start_notes: launch.notes,
            background: Background::default(),
            startup: launch.startup,
            scope: launch.scope,
            user_sid: launch.user_sid,
            utc_offset,
            engine: EngineLink::Stopped("not started".into()),
            search,
            apps,
            removal,
            disk,
            storage,
            status,
        };
        app.set_columns();
        for h in app.nav.iter().chain([&app.title, &app.scope_badge, &app.isolation, &app.theme_button]) {
            gui::show(*h, true);
        }
        theme::restyle(hwnd);
        app
    }

    fn after_create(&mut self) {
        if let Some(note) = self.scope_note.take() {
            let scope = self.scope.clone();
            self.jobs.writes.push(move |db| {
                if let Ok(db) = db {
                    let _ = wm_core::settings::save_scope_if_changed(db, &scope, &note);
                }
            });
        }
        for (level, category, note) in std::mem::take(&mut self.start_notes) {
            self.log(level, category, &note);
        }
        self.start_engine(None);
        self.start_searcher();
        // The saved library at once (a read), then the computer's applications read again
        // (a change, which waits for the integrity check).
        self.refresh_apps(false);
        self.refresh_apps(true);
        self.refresh_history();
        self.refresh_status();
        self.disk_show_root();
        self.show_page();
    }

    fn set_columns(&mut self) {
        let d = self.dpi;
        self.search.table.set_columns(
            &[("Name", 280, Align::Left), ("Location", 420, Align::Left), ("Type", 90, Align::Left), ("Size", 90, Align::Right), ("Modified", 130, Align::Left), ("Detail", 220, Align::Left)],
            d,
        );
        self.apps.table.set_columns(
            &[
                ("Name", 280, Align::Left),
                ("Publisher", 170, Align::Left),
                ("Version", 100, Align::Left),
                ("Kind", 130, Align::Left),
                ("For", 80, Align::Left),
                ("Size", 80, Align::Right),
                ("Location", 300, Align::Left),
                ("Uninstaller", 160, Align::Left),
            ],
            d,
        );
        self.removal.plan_table.set_columns(
            &[
                ("Target", 440, Align::Left),
                ("Include", 70, Align::Left),
                ("Kind", 110, Align::Left),
                ("Confidence", 120, Align::Left),
                ("Size", 80, Align::Right),
                ("Evidence", 330, Align::Left),
                ("Note", 220, Align::Left),
            ],
            d,
        );
        self.removal.history_table.set_columns(
            &[
                ("Target", 440, Align::Left),
                ("Status", 180, Align::Left),
                ("Application", 170, Align::Left),
                ("When", 130, Align::Left),
                ("Kind", 100, Align::Left),
                ("Job", 50, Align::Right),
                ("Restorable", 80, Align::Left),
            ],
            d,
        );
        self.disk.table.set_columns(
            &[("Name", 300, Align::Left), ("Size", 90, Align::Right), ("On disk", 90, Align::Right), ("Files", 70, Align::Right), ("Share", 60, Align::Right), ("Detail", 360, Align::Left)],
            d,
        );
        self.status.table.set_columns(&[("Item", 260, Align::Left), ("Value", 820, Align::Left)], d);
        self.status.activity.set_columns(&[("When", 150, Align::Left), ("Area", 90, Align::Left), ("Level", 70, Align::Left), ("Message", 820, Align::Left)], d);
    }

    /// Rebuilds colours and fonts (DPI, theme or accent change) and lays the page out again.
    pub(crate) fn restyle(&mut self) {
        theme::apply(self.hwnd, self.theme_mode, self.dpi);
        self.set_columns();
        self.layout();
        self.update_buttons();
        if self.disk.tree.is_some() {
            self.disk_render();
        }
    }

    pub(crate) fn set_theme_mode(&mut self, mode: Mode) {
        self.theme_mode = mode;
        let value = mode.as_str().to_owned();
        self.jobs.writes.push(move |db| {
            if let Ok(db) = db {
                let _ = wm_core::settings::set(db, Mode::SETTING, &value);
            }
        });
        self.write_config(&[("theme", mode.as_str())]);
        self.restyle();
    }

    /// Records a choice in the settings file, which wins over the saved choice at the next start.
    pub(crate) fn write_config(&mut self, changes: &[(&str, &str)]) {
        let Some(path) = self.config_path.clone() else { return };
        if let Err(e) = wm_core::config::write(&path, changes) {
            self.log(wm_core::settings::Level::Warning, "settings", &e);
            gui::error(
                self.hwnd,
                &format!("The choice is in effect, but the settings file could not be updated: {e}\n\nAt the next start the file's setting applies again. Edit it, or check that the folder can be written."),
            );
        }
    }

    fn page_controls(&self, page: usize) -> Vec<HWND> {
        let mut v = Vec::new();
        match page {
            0 => {
                v.extend([self.search.edit, self.search.status, self.search.table.hwnd]);
                v.extend(&self.search.buttons);
            }
            1 => {
                v.extend([self.apps.filter, self.apps.hidden, self.apps.refresh, self.apps.status, self.apps.table.hwnd]);
                v.extend(&self.apps.buttons);
            }
            2 => {
                v.extend([
                    self.removal.summary,
                    self.removal.mode_label,
                    self.removal.mode,
                    self.removal.include,
                    self.removal.exclude,
                    self.removal.execute,
                    self.removal.discard,
                    self.removal.plan_table.hwnd,
                    self.removal.history_label,
                    self.removal.history_table.hwnd,
                ]);
                v.extend(&self.removal.buttons);
            }
            PAGE_STORAGE => v.extend([self.storage.view, self.storage.refresh]),
            PAGE_DISK => {
                v.extend([self.disk.root_label, self.disk.choose, self.disk.analyse, self.disk.up, self.disk.view, self.disk.status, self.disk.map, self.disk.table.hwnd]);
                v.extend(&self.disk.buttons);
            }
            _ => {
                v.extend([self.status.table.hwnd, self.status.activity_label, self.status.activity.hwnd]);
                v.extend(&self.status.buttons);
            }
        }
        v
    }

    pub(crate) fn show_page(&mut self) {
        for (i, n) in self.nav.iter().enumerate() {
            widgets::set_selected(*n, i == self.page);
        }
        gui::set_text(self.title, PAGE_TITLES[self.page]);
        for p in 0..PAGE_TITLES.len() {
            let visible = p == self.page;
            for h in self.page_controls(p) {
                gui::show(h, visible);
            }
        }
        theme::set_cards(self.cards.get(self.page).cloned().unwrap_or_default());
        // SAFETY: valid window; repaints the background (list borders) for the new page.
        unsafe {
            let _ = windows::Win32::Graphics::Gdi::InvalidateRect(Some(self.hwnd), None, false);
        }
        if self.page == PAGE_STATUS {
            self.refresh_status();
        }
        if self.page == PAGE_STORAGE {
            self.storage_show();
        }
        self.update_buttons();
    }

    pub(crate) fn go_to(&mut self, page: usize) {
        self.page = page;
        self.show_page();
    }

    fn layout(&mut self) {
        let mut client = RECT::default();
        // SAFETY: valid window.
        unsafe {
            let _ = GetClientRect(self.hwnd, &mut client);
        }
        let s = |v: i32| scale(v, self.dpi);
        let side = s(theme::SIDEBAR);
        // Navigation pane.
        let inset = s(8);
        let mut y = s(68);
        for n in &self.nav {
            gui::place(*n, inset, y, side - 2 * inset, s(40));
            y += s(44);
        }
        let theme_h = s(40);
        let badge_h = s(60);
        gui::place(self.theme_button, inset, client.bottom - s(12) - theme_h, side - 2 * inset, theme_h);
        let badge_top = client.bottom - s(12) - theme_h - s(4) - badge_h;
        gui::place(self.scope_badge, inset, badge_top, side - 2 * inset, badge_h);
        gui::place(self.isolation, inset + s(8), badge_top - s(4) - s(32), side - 2 * inset - s(8), s(32));

        // Page area.
        let x0 = side + s(32);
        let right = client.right - s(32);
        let w = right - x0;
        let top = s(20);
        let bottom = client.bottom - s(24);
        gui::place(self.title, x0, top, w, s(44));
        let y0 = top + s(60);
        let row = s(32);
        let gap = s(8);
        for combo in [self.removal.mode, self.disk.view] {
            // CB_SETITEMHEIGHT for the selection field: the closed box matches the buttons.
            gui::send(combo, 0x0153, usize::MAX, (row - s(6)) as isize);
        }
        let bar = |buttons: &[HWND], x: i32, y: i32, max_w: i32| -> i32 {
            let widths: Vec<i32> = buttons.iter().map(|b| widgets::preferred_width(*b).max(s(40))).collect();
            let (pos, end) = widgets::flow(&widths, x, y, max_w, row, gap);
            for ((b, (bx, by)), bw) in buttons.iter().zip(pos).zip(widths) {
                gui::place(*b, bx, by, bw, row);
            }
            end
        };
        let bar_height = |buttons: &[HWND], max_w: i32| -> i32 {
            let widths: Vec<i32> = buttons.iter().map(|b| widgets::preferred_width(*b).max(s(40))).collect();
            widgets::flow(&widths, 0, 0, max_w, row, gap).1
        };
        // A list inside a 1-pixel border painted by the window.
        let card = |h: HWND, x: i32, y: i32, cw: i32, ch: i32, cards: &mut Vec<RECT>| {
            gui::place(h, x + 1, y + 1, cw - 2, ch - 2);
            cards.push(RECT { left: x, top: y, right: x + cw, bottom: y + ch });
        };
        let mut cards: Vec<Vec<RECT>> = vec![Vec::new(); PAGE_TITLES.len()];

        // An edit box inside a bordered field painted by the window, text centred vertically.
        let field = |h: HWND, x: i32, y: i32, fw: i32, fh: i32, cards: &mut Vec<RECT>| {
            let text_h = s(20);
            gui::place(h, x + s(10), y + (fh - text_h) / 2, fw - s(20), text_h);
            cards.push(RECT { left: x, top: y, right: x + fw, bottom: y + fh });
        };

        // Search
        field(self.search.edit, x0, y0, w, s(36), &mut cards[0]);
        let mut y = bar(&self.search.buttons, x0, y0 + s(36) + s(12), w) + s(10);
        gui::place(self.search.status, x0, y, w, s(20));
        y += s(28);
        card(self.search.table.hwnd, x0, y, w, bottom - y, &mut cards[0]);

        // Applications
        field(self.apps.filter, x0, y0, s(340), row, &mut cards[1]);
        let switch_w = widgets::preferred_width(self.apps.hidden);
        gui::place(self.apps.hidden, x0 + s(356), y0, switch_w, row);
        let refresh_w = widgets::preferred_width(self.apps.refresh);
        gui::place(self.apps.refresh, right - refresh_w, y0, refresh_w, row);
        let mut y = bar(&self.apps.buttons, x0, y0 + row + s(12), w) + s(10);
        gui::place(self.apps.status, x0, y, w, s(20));
        y += s(28);
        card(self.apps.table.hwnd, x0, y, w, bottom - y, &mut cards[1]);

        // Removal
        gui::place(self.removal.summary, x0, y0, w, s(40));
        let y = y0 + s(48);
        gui::place(self.removal.mode_label, x0, y + s(6), s(44), s(20));
        gui::place(self.removal.mode, x0 + s(48), y, s(150), s(200));
        let plan_bar = [self.removal.include, self.removal.exclude, self.removal.execute, self.removal.discard];
        let y = bar(&plan_bar, x0 + s(214), y, w - s(214)) + s(12);
        let history_bar_h = bar_height(&self.removal.buttons, w);
        let fixed = s(16) + s(24) + s(8) + history_bar_h + s(10);
        let avail = (bottom - y - fixed).max(s(160));
        let plan_h = avail * 50 / 100;
        card(self.removal.plan_table.hwnd, x0, y, w, plan_h, &mut cards[2]);
        let y = y + plan_h + s(16);
        gui::place(self.removal.history_label, x0, y, w, s(24));
        let y = bar(&self.removal.buttons, x0, y + s(24) + s(8), w) + s(10);
        card(self.removal.history_table.hwnd, x0, y, w, bottom - y, &mut cards[2]);

        // Storage: Refresh on the right, the drawn view below it.
        let refresh_w = widgets::preferred_width(self.storage.refresh);
        gui::place(self.storage.refresh, right - refresh_w, y0, refresh_w, row);
        let view_top = y0 + row + s(4);
        // A gutter on the right holds the scroll indicator, so rows end where other pages' lists do.
        let gutter = scale(crate::storage_view::GUTTER as i32, self.dpi);
        gui::place(self.storage.view, x0, view_top, w + gutter, bottom - view_top);

        // Disk
        let view_w = s(280);
        gui::place(self.disk.view, right - view_w, y0, view_w, s(300));
        let y = bar(&[self.disk.choose, self.disk.analyse, self.disk.up], x0, y0, w - view_w - s(16)) + s(12);
        gui::place(self.disk.root_label, x0, y, w, s(20));
        gui::place(self.disk.status, x0, y + s(24), w, s(20));
        let content_top = y + s(56);
        let actions_h = bar_height(&self.disk.buttons, w);
        let actions_y = bottom - actions_h;
        bar(&self.disk.buttons, x0, actions_y, w);
        let content_h = actions_y - s(12) - content_top;
        let map_w = w * 45 / 100;
        cards[PAGE_DISK].push(RECT { left: x0, top: content_top, right: x0 + map_w, bottom: content_top + content_h });
        gui::place(self.disk.map, x0 + 1, content_top + 1, map_w - 2, content_h - 2);
        card(self.disk.table.hwnd, x0 + map_w + s(12), content_top, w - map_w - s(12), content_h, &mut cards[PAGE_DISK]);

        // Status
        let y = bar(&self.status.buttons, x0, y0, w) + s(12);
        let avail = bottom - y - s(16) - s(24) - s(8);
        let st_h = avail * 55 / 100;
        card(self.status.table.hwnd, x0, y, w, st_h, &mut cards[PAGE_STATUS]);
        let y = y + st_h + s(16);
        gui::place(self.status.activity_label, x0, y, w, s(24));
        let y = y + s(24) + s(8);
        card(self.status.activity.hwnd, x0, y, w, bottom - y, &mut cards[PAGE_STATUS]);

        self.cards = cards;
        theme::set_cards(self.cards.get(self.page).cloned().unwrap_or_default());
        // SAFETY: valid window; the background (borders) follows the new layout.
        unsafe {
            let _ = windows::Win32::Graphics::Gdi::InvalidateRect(Some(self.hwnd), None, false);
        }
    }

    fn command(&mut self, control: u16, code: u32) {
        use windows::Win32::UI::WindowsAndMessaging::{BN_CLICKED, CBN_SELCHANGE, EN_CHANGE};
        match (control, code) {
            (id::S_EDIT, EN_CHANGE) => self.search_changed(),
            (id::A_FILTER, EN_CHANGE) => self.apps_filter(),
            (id::A_HIDDEN, BN_CLICKED) => self.refresh_apps(false),
            (id::R_MODE, CBN_SELCHANGE) => self.removal_mode_changed(),
            (id::D_VIEW, CBN_SELCHANGE) => self.disk_view_changed(),
            (c, BN_CLICKED) => self.click(c),
            _ => {}
        }
    }

    fn click(&mut self, c: u16) {
        match c {
            n if (id::NAV..id::NAV + PAGE_TITLES.len() as u16).contains(&n) => self.go_to(usize::from(n - id::NAV)),
            id::SCOPE_BADGE => self.change_scope(),
            id::THEME => self.set_theme_mode(self.theme_mode.next()),
            id::ISOLATION => self.toggle_isolation(),
            id::S_OPEN => self.search_open(),
            id::S_FOLDER => self.search_open_folder(),
            id::S_COPY => self.search_copy(),
            id::S_PROPS => self.search_properties(),
            id::S_REMOVE => self.search_review_removal(),
            id::A_REFRESH => self.refresh_apps(true),
            id::A_LAUNCH => self.app_launch(false),
            id::A_ADMIN => self.app_launch(true),
            id::A_FOLDER => self.app_open_folder(),
            id::A_SHORTCUT => self.app_shortcut(),
            id::A_PROPS => self.app_properties(),
            id::A_FAV => self.app_favourite(),
            id::A_UNINSTALL => self.app_uninstall(),
            id::A_LEFTOVERS => self.app_plan(wm_removal::model::Strategy::Leftovers),
            id::A_MANUAL => self.app_plan(wm_removal::model::Strategy::Manual),
            id::R_TOGGLE => self.removal_include(true),
            id::R_EXCLUDE => self.removal_include(false),
            id::R_EXECUTE => self.removal_execute(),
            id::R_DISCARD => self.removal_discard(),
            id::R_RESTORE => self.history_restore(),
            id::R_RETRY => self.history_resolve(crate::page_removal::Resolve::Retry),
            id::R_CLOSE => self.history_resolve(crate::page_removal::Resolve::Close),
            id::R_END => self.history_resolve(crate::page_removal::Resolve::End),
            id::R_OWN => self.history_resolve(crate::page_removal::Resolve::Ownership),
            id::R_RESTART => self.history_resolve(crate::page_removal::Resolve::Restart),
            id::R_REFRESH => self.refresh_history(),
            id::SG_REFRESH => self.storage_measure(),
            id::D_CHOOSE => self.disk_choose(),
            id::D_ANALYSE => self.disk_analyse(),
            id::D_UP => self.disk_up(),
            id::D_OPEN => self.disk_open(false),
            id::D_FOLDER => self.disk_open(true),
            id::D_CLEAN => self.disk_cleanup(),
            id::D_DELETE => self.disk_delete(false),
            id::D_RESTART => self.disk_delete(true),
            id::D_CANCEL => self.disk.cancel.store(true, std::sync::atomic::Ordering::Relaxed),
            id::ST_PAUSE => self.engine_control(wm_engine::Control::Pause),
            id::ST_RESUME => self.engine_control(wm_engine::Control::Resume),
            id::ST_RESCAN => self.engine_control(wm_engine::Control::Rescan),
            id::ST_SCOPE => self.change_scope(),
            id::ST_REFRESH => self.refresh_status(),
            _ => {}
        }
        self.update_buttons();
    }

    fn double_click(&mut self, control: u16) {
        match control {
            id::S_TABLE => self.search_open(),
            id::A_TABLE => self.app_launch(false),
            id::R_PLAN => {
                let rows = self.removal.plan_table.selected_all();
                self.removal_toggle_rows(&rows);
            }
            id::D_TABLE => self.disk_activate(),
            _ => {}
        }
    }

    /// A single click: a click on a row's checkbox ticks or clears it.
    fn list_click(&mut self, control: u16, point: windows::Win32::Foundation::POINT) {
        if control == id::R_PLAN
            && let Some(row) = self.removal.plan_table.checkbox_at(point)
        {
            self.removal_toggle_rows(&[row]);
        }
    }

    /// Space ticks or clears the selected plan rows; Ctrl+A selects every row.
    fn list_key(&mut self, control: u16, key: u16) {
        const VK_SPACE: u16 = 0x20;
        const VK_DELETE: u16 = 0x2E;
        // SAFETY: reads the keyboard state of this thread.
        let ctrl = unsafe { windows::Win32::UI::Input::KeyboardAndMouse::GetKeyState(0x11) } < 0;
        if ctrl && key == u16::from(b'A') {
            match control {
                id::R_PLAN => self.removal.plan_table.select_all(),
                id::R_HISTORY => self.removal.history_table.select_all(),
                id::S_TABLE => self.search.table.select_all(),
                id::D_TABLE => self.disk.table.select_all(),
                _ => {}
            }
        } else if key == VK_DELETE && control == id::D_TABLE {
            // SAFETY: reads the keyboard state of this thread.
            let shift = unsafe { windows::Win32::UI::Input::KeyboardAndMouse::GetKeyState(0x10) } < 0;
            self.disk_delete(shift);
        } else if key == VK_SPACE && control == id::R_PLAN {
            let rows = self.removal.plan_table.selected_all();
            self.removal_toggle_rows(&rows);
        }
    }

    fn column_click(&mut self, control: u16, column: i32) {
        if control == id::S_TABLE {
            self.search_sort(column);
        }
    }

    fn tick(&mut self) {
        self.poll_service();
        if self.page == PAGE_STATUS {
            self.refresh_engine_rows();
        }
        if self.page == 0 && self.search.hits.is_empty() && gui::text(self.search.edit).trim().is_empty() {
            let line = self.engine_line();
            gui::set_text(self.search.status, &format!("Type to search. {line}"));
        }
    }

    /// Enables the buttons that apply to the current selection and scope, and keeps the window
    /// title, scope badge and theme button current.
    pub(crate) fn update_buttons(&self) {
        gui::set_text(self.hwnd, &crate::model::window_title(&self.scope));
        let badge = crate::model::scope_badge(&self.scope);
        if gui::text(self.scope_badge) != badge {
            gui::set_text(self.scope_badge, &badge);
            widgets::set_glyph(self.scope_badge, Some(if self.scope.is_isolated() { glyph::LOCK } else { glyph::COMPUTER }));
        }
        if gui::text(self.theme_button) != self.theme_mode.label() {
            gui::set_text(self.theme_button, self.theme_mode.label());
            widgets::set_glyph(self.theme_button, Some(self.theme_mode.glyph()));
        }
        let isolated = self.scope.is_isolated();
        if widgets::is_selected(self.isolation) != Some(isolated) {
            widgets::set_selected(self.isolation, isolated);
        }
        if let Some(b) = self.apps.buttons.get(6) {
            gui::enable(*b, !isolated);
        }
        let has_plan = self.removal.plan.is_some();
        for h in [self.removal.include, self.removal.exclude, self.removal.execute, self.removal.discard, self.removal.mode] {
            gui::enable(h, has_plan);
        }
    }

    /// Starts indexing for the scope in the background: the service if it answers, otherwise
    /// inside the application. `old`, an engine being replaced, is stopped there first, so the
    /// window never waits for a scan to wind down.
    pub(crate) fn start_engine(&mut self, old: Option<Engine>) {
        use wm_core::settings::Level;
        self.background.engine_generation += 1;
        let generation = self.background.engine_generation;
        self.engine = EngineLink::Stopped("starting".into());
        let (scope, index) = (self.scope.clone(), self.startup.index_path.clone());
        queue_then(
            &self.jobs.writes,
            self.hwnd,
            move |db| {
                if let Some(e) = old {
                    e.stop();
                }
                let mut notes = Vec::new();
                if ipc::send(Request::Status, 300).is_ok() {
                    return (Ok(None), notes);
                }
                if let Err(e) = wm_engine::ensure_scope_registry_key(&scope) {
                    notes.push((Level::Warning, format!("The test registry key could not be created: {e}")));
                }
                let result = db.map_err(str::to_owned).and_then(|db| wm_engine::plan_for_scope(db, &scope));
                match result {
                    Ok(plan) => {
                        notes.push((Level::Info, format!("Indexing started in the application. {}", scope.describe())));
                        (Ok(Some(Engine::start(&index, plan))), notes)
                    }
                    Err(e) => {
                        notes.push((Level::Error, format!("Indexing could not start: {e}")));
                        (Err(e), notes)
                    }
                }
            },
            move |app, (result, notes): EngineStart| {
                for (level, note) in notes {
                    app.log(level, "service", &note);
                }
                if generation != app.background.engine_generation {
                    // A newer start replaced this one while it ran.
                    if let Ok(Some(e)) = result {
                        app.jobs.writes.push(move |_| e.stop());
                    }
                    return;
                }
                app.engine = match result {
                    Ok(None) => EngineLink::Service,
                    Ok(Some(e)) => EngineLink::Embedded(e),
                    Err(e) => EngineLink::Stopped(e),
                };
                if app.page == PAGE_STATUS {
                    app.refresh_engine_rows();
                }
            },
        );
    }

    /// Asks the service for its status in the background (once at a time); `engine_lines`
    /// shows the last answer.
    fn poll_service(&mut self) {
        if !matches!(self.engine, EngineLink::Service) || self.background.engine_polling {
            return;
        }
        self.background.engine_polling = true;
        queue_then(
            &self.jobs.reads,
            self.hwnd,
            |_| ipc::send(Request::Status, 500).unwrap_or_else(|e| vec![("service".into(), format!("not answering: {e}"))]),
            |app, lines| {
                app.background.engine_polling = false;
                app.background.engine_cache = lines;
            },
        );
    }

    pub(crate) fn engine_lines(&self) -> Vec<(String, String)> {
        match &self.engine {
            EngineLink::Embedded(e) => ipc::parse_reply(ipc::format_status(&e.status()).as_bytes()).unwrap_or_default(),
            EngineLink::Service if self.background.engine_cache.is_empty() => vec![("state".into(), "asking the service…".into())],
            EngineLink::Service => self.background.engine_cache.clone(),
            EngineLink::Stopped(why) => vec![("state".into(), format!("not running: {why}"))],
        }
    }

    pub(crate) fn engine_line(&self) -> String {
        let lines = self.engine_lines();
        let get = |k: &str| lines.iter().find(|(a, _)| a == k).map(|(_, b)| b.clone());
        let mut s = format!("Index: {}", get("state").unwrap_or_else(|| "unknown".into()));
        if let Some(scan) = get("scan") {
            s += &format!(" — {scan}");
        }
        if matches!(self.engine, EngineLink::Service) {
            s += " (Windows Manager service)";
        }
        s
    }

    fn engine_control(&mut self, c: wm_engine::Control) {
        match &self.engine {
            EngineLink::Embedded(e) => e.control(c),
            EngineLink::Service => queue_then(
                &self.jobs.reads,
                self.hwnd,
                move |_| ipc::send(Request::Control(c), 2000).map(|_| ()).map_err(|e| e.to_string()),
                |app, r| {
                    if let Err(e) = r {
                        gui::error(app.hwnd, &format!("The service did not accept the request: {e}"));
                    }
                    app.refresh_engine_rows();
                },
            ),
            EngineLink::Stopped(why) => gui::error(self.hwnd, &format!("Indexing is not running: {why}")),
        }
        self.refresh_engine_rows();
    }

    /// Records activity. The write is queued; the window does not wait for it.
    pub(crate) fn log(&self, level: wm_core::settings::Level, category: &str, message: &str) {
        let (category, message) = (category.to_owned(), message.to_owned());
        self.jobs.writes.push(move |db| {
            if let Ok(db) = db {
                let _ = wm_core::settings::log(db, &category, level, &message);
            }
        });
    }

    /// The integrity check finished. A damaged index is reported and the window closes, as it
    /// did when the check ran before the window: nothing was or will be written to it.
    fn integrity_checked(&mut self, outcome: Result<std::time::Duration, String>) {
        use crate::startup::Integrity;
        self.integrity = match outcome {
            Ok(took) => Integrity::Passed(took),
            Err(why) => Integrity::Failed(why),
        };
        if let Integrity::Failed(why) = &self.integrity {
            gui::error(self.hwnd, why);
            // SAFETY: closing our own window, once this message has been handled.
            unsafe {
                let _ = PostMessageW(Some(self.hwnd), windows::Win32::UI::WindowsAndMessaging::WM_CLOSE, WPARAM(0), LPARAM(0));
            }
            return;
        }
        for (item, value) in &mut self.background.counts {
            if item == "Integrity check" {
                *value = self.integrity.describe();
            }
        }
        if self.page == PAGE_STATUS {
            self.refresh_engine_rows();
        }
    }

    /// After the window is gone: the running deletion finishes and queued ones are dropped,
    /// queued writes are made, then indexing stops.
    fn shutdown(self: Box<Self>) {
        let app = *self;
        drop(app.search.searcher);
        app.jobs.finish();
        if let EngineLink::Embedded(e) = app.engine {
            e.stop();
        }
    }

    pub(crate) fn data_dir(&self) -> PathBuf {
        self.startup.data_directory.clone()
    }

    pub(crate) fn index_path(&self) -> PathBuf {
        self.startup.index_path.clone()
    }
}
