//! The Storage page's control: the drive (or isolated folder) with a usage bar, what the space is
//! used for by kind, and shortcuts to the places where space can be freed, laid out like the
//! Storage page of Windows Settings. A click on a row is reported to the parent, which opens the
//! matching Disk view; nothing here changes any file.

use std::cell::RefCell;
use std::path::Path;

use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{
    BI_RGB, BITMAPINFO, BITMAPINFOHEADER, BeginPaint, BitBlt, CreateCompatibleDC, CreateDIBSection, DIB_RGB_COLORS, DT_CENTER,
    DT_END_ELLIPSIS, DT_LEFT, DT_NOPREFIX, DT_RIGHT, DT_SINGLELINE, DT_VCENTER, DeleteDC, DeleteObject, DrawTextW, EndPaint,
    GdiFlush, HDC, HFONT, HGDIOBJ, InvalidateRect, PAINTSTRUCT, SRCCOPY, SelectObject, SetBkMode, SetTextColor, TRANSPARENT,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Input::KeyboardAndMouse::{TME_LEAVE, TRACKMOUSEEVENT, TrackMouseEvent};
use windows::Win32::UI::WindowsAndMessaging::{
    CS_DBLCLKS, CS_HREDRAW, CS_VREDRAW, CreateWindowExW, DefWindowProcW, GetClientRect, GetParent, HTCLIENT, IDC_ARROW, IDC_HAND,
    LoadCursorW, PostMessageW, RegisterClassExW, SetCursor, WINDOW_EX_STYLE, WM_ERASEBKGND, WM_LBUTTONDBLCLK, WM_LBUTTONDOWN,
    WM_MOUSEMOVE, WM_MOUSEWHEEL, WM_PAINT, WM_SETCURSOR, WM_SIZE, WNDCLASSEXW, WS_CHILD,
};
use windows::core::{PCWSTR, w};

use wm_disk::sort::{Advice, KINDS, Kind, Sorted};
use wm_disk::{Tree, human};

const CLASS: PCWSTR = w!("WindowsManager.Storage");
const WM_MOUSELEAVE: u32 = 0x02A3;
/// Posted to the parent when a row is clicked: wparam = [`Target::code`].
pub const WM_STORAGE_PICK: u32 = windows::Win32::UI::WindowsAndMessaging::WM_APP + 21;
/// Categories shown before "Show more categories".
pub const FIRST_CATEGORIES: usize = 5;

/// Where a row leads.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Target {
    Kind(Kind),
    Free,
    Largest,
    Duplicates,
}

impl Target {
    pub fn code(self) -> usize {
        match self {
            Target::Kind(k) => k as usize,
            Target::Free => 100,
            Target::Largest => 101,
            Target::Duplicates => 102,
        }
    }

    pub fn from_code(code: usize) -> Option<Self> {
        match code {
            100 => Some(Target::Free),
            101 => Some(Target::Largest),
            102 => Some(Target::Duplicates),
            c => KINDS.get(c).map(|&k| Target::Kind(k)),
        }
    }
}

/// What the page shows of a measurement. Small enough to keep in the index, so the page can
/// open with the last measurement instead of measuring again.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Summary {
    /// When it was measured (Unix milliseconds).
    pub measured_ms: i64,
    pub size: u64,
    pub allocated: u64,
    pub files: u64,
    /// Bytes per [`Advice`], in its order.
    pub by_advice: [u64; 4],
    /// Bytes per kind, for the kinds that have any.
    pub kinds: Vec<(Kind, u64)>,
}

/// A kind's name in the saved summary; never changes once released.
fn kind_key(k: Kind) -> &'static str {
    match k {
        Kind::Documents => "documents",
        Kind::Pictures => "pictures",
        Kind::Videos => "videos",
        Kind::Music => "music",
        Kind::Archives => "archives",
        Kind::Installers => "installers",
        Kind::DiskImages => "disk-images",
        Kind::Temporary => "temporary",
        Kind::Build => "build",
        Kind::Programs => "programs",
        Kind::System => "system",
        Kind::Other => "other",
    }
}

impl Summary {
    pub fn of(tree: &Tree, sorted: &Sorted, measured_ms: i64) -> Self {
        let root = tree.root();
        Self {
            measured_ms,
            size: root.size,
            allocated: root.allocated,
            files: root.files,
            by_advice: sorted.by_advice(tree),
            kinds: sorted.kinds(tree).into_iter().filter(|k| k.bytes > 0).map(|k| (k.kind, k.bytes)).collect(),
        }
    }

    /// One line per value: `name<TAB>number…`, after a version line.
    pub fn encode(&self) -> String {
        let mut out = format!("summary 1\nmeasured\t{}\nsize\t{}\nallocated\t{}\nfiles\t{}\nadvice", self.measured_ms, self.size, self.allocated, self.files);
        for b in self.by_advice {
            out += &format!("\t{b}");
        }
        for (k, b) in &self.kinds {
            out += &format!("\nkind\t{}\t{b}", kind_key(*k));
        }
        out
    }

    /// `None` for anything but a summary this version wrote; kinds it does not know are left out.
    pub fn decode(text: &str) -> Option<Self> {
        let mut lines = text.lines();
        if lines.next()? != "summary 1" {
            return None;
        }
        let mut s = Summary::default();
        let (mut measured, mut size, mut allocated, mut files, mut advice) = (false, false, false, false, false);
        for line in lines {
            let mut f = line.split('\t');
            let name = f.next()?;
            let numbers: Vec<&str> = f.collect();
            let n = |i: usize| numbers.get(i).and_then(|v| v.parse::<u64>().ok());
            match name {
                "measured" => {
                    s.measured_ms = numbers.first()?.parse().ok()?;
                    measured = true;
                }
                "size" => (s.size, size) = (n(0)?, true),
                "allocated" => (s.allocated, allocated) = (n(0)?, true),
                "files" => (s.files, files) = (n(0)?, true),
                "advice" => {
                    for (i, b) in s.by_advice.iter_mut().enumerate() {
                        *b = n(i)?;
                    }
                    advice = true;
                }
                "kind" => {
                    let key = *numbers.first()?;
                    let bytes = numbers.get(1)?.parse().ok()?;
                    if let Some(&k) = KINDS.iter().find(|&&k| kind_key(k) == key) {
                        s.kinds.push((k, bytes));
                    }
                }
                _ => {}
            }
        }
        (measured && size && allocated && files && advice).then_some(s)
    }
}

/// One row: a category with its bar, or a storage-management shortcut with a note.
#[derive(Debug, Clone, PartialEq)]
pub struct Item {
    pub glyph: char,
    pub label: String,
    /// Right-aligned (a size), may be empty.
    pub detail: String,
    /// Second line, for management rows.
    pub note: String,
    /// Bar length, 0 to 1, for categories.
    pub fraction: Option<f32>,
    pub target: Option<Target>,
}

/// The drive the analysed folder is on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Drive {
    /// "Local Disk (C:)".
    pub name: String,
    pub total: u64,
    pub free: u64,
}

/// What the page shows.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Model {
    pub heading: String,
    pub used_fraction: f32,
    pub used_text: String,
    pub free_text: String,
    /// Measuring, or why nothing is shown yet.
    pub status: Option<String>,
    pub categories: Vec<Item>,
    pub management: Vec<Item>,
}

pub fn glyph_for(kind: Kind) -> char {
    match kind {
        Kind::Documents => '\u{E8A5}',
        Kind::Pictures => '\u{EB9F}',
        Kind::Videos => '\u{E714}',
        Kind::Music => '\u{E8D6}',
        Kind::Archives => '\u{E7B8}',
        Kind::Installers => '\u{E896}',
        Kind::DiskImages => '\u{E958}',
        Kind::Temporary => '\u{E74D}',
        Kind::Build => '\u{E943}',
        Kind::Programs => '\u{E71D}',
        Kind::System => '\u{E770}',
        Kind::Other => '\u{E7C3}',
    }
}

const GLYPH_UNMEASURED: char = '\u{E9CE}';
const GLYPH_CLEANUP: char = '\u{E74D}';
const GLYPH_LARGEST: char = '\u{E8B7}';
const GLYPH_DUPLICATES: char = '\u{E8C8}';
const CHEVRON: char = '\u{E76C}';

fn ratio(part: u64, whole: u64) -> f32 {
    if whole == 0 { 0.0 } else { (part as f64 / whole as f64).clamp(0.0, 1.0) as f32 }
}

/// Builds the page. `root_is_drive` says the analysed folder is the drive's root, so the drive's
/// used space can be compared with what the index measured.
pub fn build(drive: Option<&Drive>, root: &Path, root_is_drive: bool, data: Option<&Summary>, status: Option<&str>) -> Model {
    let mut m = Model { status: status.map(str::to_owned), ..Model::default() };
    let folder_name = root.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| root.display().to_string());
    let measured = data.map(|s| s.allocated);
    match (drive, root_is_drive) {
        (Some(d), true) => {
            let used = d.total.saturating_sub(d.free);
            m.heading = format!("{} – {}", d.name, human(d.total));
            m.used_fraction = ratio(used, d.total);
            m.used_text = format!("{} used", human(used));
            m.free_text = format!("{} free", human(d.free));
        }
        (Some(d), false) => {
            m.heading = folder_name;
            m.used_fraction = measured.map_or(0.0, |b| ratio(b, d.total));
            m.used_text = measured.map_or_else(String::new, |b| format!("{} in this folder", human(b)));
            m.free_text = format!("{} free on {}", human(d.free), d.name);
        }
        (None, _) => {
            m.heading = folder_name;
            m.used_text = measured.map_or_else(String::new, |b| format!("{} in this folder", human(b)));
        }
    }
    let Some(summary) = data else {
        return m;
    };
    // Bars compare with the drive's size when the whole drive is shown, else with the folder.
    let scale = match (drive, root_is_drive) {
        (Some(d), true) => d.total,
        _ => summary.size,
    };
    let mut rows: Vec<(u64, Item)> = summary
        .kinds
        .iter()
        .map(|&(kind, bytes)| {
            let item = Item {
                glyph: glyph_for(kind),
                label: kind.label().to_owned(),
                detail: human(bytes),
                note: String::new(),
                fraction: Some(ratio(bytes, scale)),
                target: Some(Target::Kind(kind)),
            };
            (bytes, item)
        })
        .collect();
    if let (Some(d), true) = (drive, root_is_drive) {
        let unmeasured = d.total.saturating_sub(d.free).saturating_sub(summary.allocated);
        // Below 1% of the drive it is rounding and timing, not a finding.
        if unmeasured > d.total / 100 {
            rows.push((
                unmeasured,
                Item {
                    glyph: GLYPH_UNMEASURED,
                    label: "Not measured (protected or not indexed)".into(),
                    detail: human(unmeasured),
                    note: String::new(),
                    fraction: Some(ratio(unmeasured, scale)),
                    target: None,
                },
            ));
        }
    }
    rows.sort_by_key(|r| std::cmp::Reverse(r.0));
    m.categories = rows.into_iter().map(|(_, i)| i).collect();
    let advice = summary.by_advice;
    let (safe, probably) = (advice[Advice::Safe as usize], advice[Advice::Probably as usize]);
    m.management = vec![
        Item {
            glyph: GLYPH_CLEANUP,
            label: "Cleanup recommendations".into(),
            detail: human(safe + probably),
            note: format!("{} safe to delete, {} probably safe", human(safe), human(probably)),
            fraction: None,
            target: Some(Target::Free),
        },
        Item {
            glyph: GLYPH_LARGEST,
            label: "Largest files".into(),
            detail: String::new(),
            note: "The biggest files here, largest first".into(),
            fraction: None,
            target: Some(Target::Largest),
        },
        Item {
            glyph: GLYPH_DUPLICATES,
            label: "Duplicate files".into(),
            detail: String::new(),
            note: "Identical copies, found by comparing their contents".into(),
            fraction: None,
            target: Some(Target::Duplicates),
        },
    ];
    m
}

// ---------------------------------------------------------------------------------------------
// Layout (device-independent pixels; the control scales by its DPI)

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Part {
    Heading,
    UsageBar,
    UsageText,
    Status,
    Category(usize),
    ShowMore,
    Section,
    Management(usize),
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Box2 {
    pub l: f32,
    pub t: f32,
    pub r: f32,
    pub b: f32,
}

impl Box2 {
    fn contains(&self, x: f32, y: f32) -> bool {
        x >= self.l && x < self.r && y >= self.t && y < self.b
    }
}

pub const ROW: f32 = 68.0;
/// Room on the right for the scroll indicator, outside the rows.
pub const GUTTER: f32 = 12.0;
pub const ROW_GAP: f32 = 4.0;

/// Places every part for a control `width` wide. Returns the parts and the content height.
pub fn layout(m: &Model, width: f32, show_all: bool) -> (Vec<(Part, Box2)>, f32) {
    let mut out = Vec::new();
    let mut y = 0.0;
    let mut put = |part: Part, h: f32, y: &mut f32, gap: f32| {
        out.push((part, Box2 { l: 0.0, t: *y, r: width, b: *y + h }));
        *y += h + gap;
    };
    put(Part::Heading, 40.0, &mut y, 6.0);
    put(Part::UsageBar, 12.0, &mut y, 4.0);
    put(Part::UsageText, 20.0, &mut y, 16.0);
    if m.status.is_some() {
        put(Part::Status, 22.0, &mut y, 12.0);
    }
    let shown = if show_all { m.categories.len() } else { m.categories.len().min(FIRST_CATEGORIES) };
    for i in 0..shown {
        put(Part::Category(i), ROW, &mut y, ROW_GAP);
    }
    if m.categories.len() > FIRST_CATEGORIES {
        put(Part::ShowMore, 30.0, &mut y, 18.0);
    } else if shown > 0 {
        y += 14.0;
    }
    if !m.management.is_empty() {
        put(Part::Section, 32.0, &mut y, 6.0);
        for i in 0..m.management.len() {
            put(Part::Management(i), ROW, &mut y, ROW_GAP);
        }
    }
    let height = out.last().map_or(0.0, |(_, b)| b.b) + 16.0;
    (out, height)
}

/// What is under a point of the content (already offset by the scroll position).
pub fn hit(parts: &[(Part, Box2)], x: f32, y: f32) -> Option<Part> {
    parts.iter().find(|(p, b)| matches!(p, Part::Category(_) | Part::ShowMore | Part::Management(_)) && b.contains(x, y)).map(|(p, _)| *p)
}

/// Keeps the scroll position inside the content.
pub fn clamp_scroll(offset: f32, content: f32, view: f32) -> f32 {
    let max = (content - view).max(0.0);
    if offset.is_finite() { offset.clamp(0.0, max) } else { 0.0 }
}

// ---------------------------------------------------------------------------------------------
// The control

#[derive(Default)]
struct State {
    model: Model,
    show_all: bool,
    scroll: f32,
    hover: Option<Part>,
    tracking: bool,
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
        CreateWindowExW(WINDOW_EX_STYLE(0), CLASS, PCWSTR::null(), WS_CHILD, 0, 0, 0, 0, Some(parent), None, instance.map(Into::into), None)
            .unwrap_or_default()
    }
}

pub fn set_model(hwnd: HWND, model: Model) {
    STATE.with(|s| {
        let mut s = s.borrow_mut();
        if s.model.heading != model.heading {
            s.scroll = 0.0;
        }
        s.model = model;
    });
    // SAFETY: valid window.
    unsafe {
        let _ = InvalidateRect(Some(hwnd), None, false);
    }
}

fn scale_of() -> f32 {
    crate::theme::dpi() as f32 / 96.0
}

fn client_size(hwnd: HWND) -> (i32, i32) {
    let mut rc = RECT::default();
    // SAFETY: valid window.
    unsafe {
        let _ = GetClientRect(hwnd, &mut rc);
    }
    (rc.right, rc.bottom)
}

/// The part under a client point, if any.
fn part_at(hwnd: HWND, x: i32, y: i32) -> Option<Part> {
    let (w, _) = client_size(hwnd);
    let k = scale_of();
    STATE.with(|s| {
        let s = s.borrow();
        let (parts, _) = layout(&s.model, w as f32 / k - GUTTER, s.show_all);
        hit(&parts, x as f32 / k, y as f32 / k + s.scroll)
    })
}

struct Pixels<'a> {
    px: &'a mut [windows::Win32::Graphics::Gdi::RGBQUAD],
    w: i32,
    h: i32,
}

impl Pixels<'_> {
    fn round_rect(&mut self, l: f32, t: f32, r: f32, b: f32, radius: f32, color: COLORREF) {
        let (x0, y0) = ((l.floor() as i32).max(0), (t.floor() as i32).max(0));
        let (x1, y1) = ((r.ceil() as i32).min(self.w), (b.ceil() as i32).min(self.h));
        for y in y0..y1 {
            for x in x0..x1 {
                let c = crate::widgets::round_rect_coverage(x, y, l, t, r, b, radius);
                if c > 0.0 {
                    crate::widgets::blend(&mut self.px[(y * self.w + x) as usize], color, c);
                }
            }
        }
    }
}

/// Text into a rectangle of the memory DC.
///
/// # Safety
/// `dc` must be a valid memory DC.
unsafe fn text(dc: HDC, font: HFONT, s: &str, rc: RECT, color: COLORREF, flags: windows::Win32::Graphics::Gdi::DRAW_TEXT_FORMAT) {
    // An empty slice has no valid pointer to give DrawTextW: draw nothing.
    if s.is_empty() {
        return;
    }
    // SAFETY: drawing into the caller's DC with a font it keeps alive.
    unsafe {
        let old = SelectObject(dc, HGDIOBJ(font.0));
        SetTextColor(dc, color);
        let mut buf: Vec<u16> = s.encode_utf16().collect();
        let mut r = rc;
        DrawTextW(dc, &mut buf, &mut r, flags | DT_NOPREFIX | DT_SINGLELINE);
        SelectObject(dc, old);
    }
}

fn paint(hwnd: HWND, target: HDC) {
    let (w, h) = client_size(hwnd);
    if w <= 0 || h <= 0 {
        return;
    }
    let k = scale_of();
    let px = |v: f32| (v * k).round() as i32;
    let p = crate::theme::palette();
    let fonts = crate::theme::fonts();
    let card = crate::theme::mix(p.content, p.text, if p.dark { 0.05 } else { 0.035 });
    let card_hover = crate::theme::mix(p.content, p.text, if p.dark { 0.09 } else { 0.07 });
    let track = crate::theme::mix(p.content, p.text, if p.dark { 0.22 } else { 0.18 });
    STATE.with(|s| {
        let Ok(mut s) = s.try_borrow_mut() else { return };
        let (parts, content) = layout(&s.model, w as f32 / k - GUTTER, s.show_all);
        s.scroll = clamp_scroll(s.scroll, content, h as f32 / k);
        let dy = -s.scroll;
        let at = |b: &Box2| (b.l * k, (b.t + dy) * k, b.r * k, (b.b + dy) * k);
        let rect = |b: &Box2| RECT { left: px(b.l), top: px(b.t + dy), right: px(b.r), bottom: px(b.b + dy) };
        // SAFETY: a DIB section owned by this function, selected into a memory DC, blitted to the
        // paint DC and released before returning.
        unsafe {
            let mem = CreateCompatibleDC(Some(target));
            let info = BITMAPINFO {
                bmiHeader: BITMAPINFOHEADER { biSize: size_of::<BITMAPINFOHEADER>() as u32, biWidth: w, biHeight: -h, biPlanes: 1, biBitCount: 32, biCompression: BI_RGB.0, ..Default::default() },
                ..Default::default()
            };
            let mut bits: *mut core::ffi::c_void = std::ptr::null_mut();
            let Ok(dib) = CreateDIBSection(Some(mem), &info, DIB_RGB_COLORS, &mut bits, None, 0) else {
                let _ = DeleteDC(mem);
                return;
            };
            let old_bmp = SelectObject(mem, HGDIOBJ(dib.0));
            let mut canvas = Pixels { px: std::slice::from_raw_parts_mut(bits.cast(), (w * h) as usize), w, h };
            let bg = windows::Win32::Graphics::Gdi::RGBQUAD { rgbBlue: crate::theme::blue(p.content), rgbGreen: crate::theme::green(p.content), rgbRed: crate::theme::red(p.content), rgbReserved: 255 };
            canvas.px.fill(bg);
            // Shapes first, then text (GDI draws into the same bits).
            for (part, b) in &parts {
                let (l, t, r, bt) = at(b);
                match part {
                    Part::UsageBar => {
                        let radius = (bt - t) / 2.0;
                        canvas.round_rect(l, t, r, bt, radius, track);
                        let used = l + (r - l) * s.model.used_fraction;
                        if used > l + 1.0 {
                            canvas.round_rect(l, t, used.max(l + 2.0 * radius), bt, radius, p.accent);
                        }
                    }
                    Part::Category(i) | Part::Management(i) => {
                        let fill = if s.hover == Some(*part) { card_hover } else { card };
                        canvas.round_rect(l, t, r, bt, 6.0 * k, fill);
                        let item = if matches!(part, Part::Category(_)) { s.model.categories.get(*i) } else { s.model.management.get(*i) };
                        if let Some(f) = item.and_then(|i| i.fraction) {
                            let (bl, br) = (l + 58.0 * k, r - 48.0 * k);
                            let (bt0, bb0) = (t + 42.0 * k, t + 50.0 * k);
                            canvas.round_rect(bl, bt0, br, bb0, 4.0 * k, track);
                            let end = bl + (br - bl) * f;
                            if end > bl + 0.5 {
                                canvas.round_rect(bl, bt0, end.max(bl + 8.0 * k), bb0, 4.0 * k, p.accent);
                            }
                        }
                    }
                    _ => {}
                }
            }
            let _ = GdiFlush();
            SetBkMode(mem, TRANSPARENT);
            for (part, b) in &parts {
                let rc = rect(b);
                match part {
                    Part::Heading => text(mem, fonts.title, &s.model.heading, rc, p.text, DT_LEFT | DT_VCENTER | DT_END_ELLIPSIS),
                    Part::UsageText => {
                        text(mem, fonts.small, &s.model.used_text, rc, p.text_secondary, DT_LEFT | DT_VCENTER);
                        text(mem, fonts.small, &s.model.free_text, rc, p.text_secondary, DT_RIGHT | DT_VCENTER);
                    }
                    Part::Status => {
                        if let Some(st) = &s.model.status {
                            text(mem, fonts.body, st, rc, p.text_secondary, DT_LEFT | DT_VCENTER | DT_END_ELLIPSIS);
                        }
                    }
                    Part::ShowMore => {
                        let label = if s.show_all { "Show fewer categories" } else { "Show more categories" };
                        let color = if s.hover == Some(Part::ShowMore) { crate::theme::mix(p.accent, p.text, 0.3) } else { p.accent };
                        text(mem, fonts.body, label, RECT { left: rc.left + px(2.0), ..rc }, color, DT_LEFT | DT_VCENTER);
                    }
                    Part::Section => text(mem, fonts.strong, "Storage management", RECT { top: rc.bottom - px(24.0), ..rc }, p.text, DT_LEFT | DT_VCENTER),
                    Part::Category(i) | Part::Management(i) => {
                        let is_cat = matches!(part, Part::Category(_));
                        let Some(item) = (if is_cat { s.model.categories.get(*i) } else { s.model.management.get(*i) }) else { continue };
                        let g = RECT { left: rc.left + px(16.0), top: rc.top, right: rc.left + px(44.0), bottom: rc.bottom };
                        text(mem, fonts.icons_large, &item.glyph.to_string(), g, p.text, DT_CENTER | DT_VCENTER);
                        let label_box = if item.note.is_empty() && item.fraction.is_none() {
                            RECT { left: rc.left + px(58.0), top: rc.top, right: rc.right - px(150.0), bottom: rc.bottom }
                        } else {
                            RECT { left: rc.left + px(58.0), top: rc.top + px(12.0), right: rc.right - px(150.0), bottom: rc.top + px(34.0) }
                        };
                        text(mem, fonts.body, &item.label, label_box, p.text, DT_LEFT | DT_VCENTER | DT_END_ELLIPSIS);
                        if !item.note.is_empty() {
                            let note = RECT { left: rc.left + px(58.0), top: rc.top + px(34.0), right: rc.right - px(150.0), bottom: rc.top + px(54.0) };
                            text(mem, fonts.small, &item.note, note, p.text_secondary, DT_LEFT | DT_VCENTER | DT_END_ELLIPSIS);
                        }
                        let detail_box = RECT { left: rc.right - px(200.0), top: label_box.top, right: rc.right - px(48.0), bottom: label_box.bottom };
                        text(mem, fonts.body, &item.detail, detail_box, p.text_secondary, DT_RIGHT | DT_VCENTER);
                        if item.target.is_some() {
                            let c = RECT { left: rc.right - px(40.0), top: rc.top, right: rc.right - px(12.0), bottom: rc.bottom };
                            text(mem, fonts.icons, &CHEVRON.to_string(), c, p.text_secondary, DT_CENTER | DT_VCENTER);
                        }
                    }
                    Part::UsageBar => {}
                }
            }
            // A thin indicator of the scroll position when the content is taller than the view.
            let view = h as f32 / k;
            if content > view {
                let _ = GdiFlush();
                let thumb = (view / content * h as f32).max(24.0 * k);
                let top = s.scroll / (content - view) * (h as f32 - thumb);
                canvas.round_rect(w as f32 - 4.0 * k, top, w as f32 - 1.0 * k, top + thumb, 1.5 * k, track);
            }
            let _ = BitBlt(target, 0, 0, w, h, Some(mem), 0, 0, SRCCOPY);
            SelectObject(mem, old_bmp);
            let _ = DeleteObject(HGDIOBJ(dib.0));
            let _ = DeleteDC(mem);
        }
    });
}

fn set_hover(hwnd: HWND, part: Option<Part>) {
    let changed = STATE.with(|s| {
        let mut s = s.borrow_mut();
        let changed = s.hover != part;
        s.hover = part;
        changed
    });
    if changed {
        // SAFETY: valid window.
        unsafe {
            let _ = InvalidateRect(Some(hwnd), None, false);
        }
    }
}

unsafe extern "system" fn proc_(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    let x = i32::from((lparam.0 & 0xFFFF) as i16);
    let y = i32::from(((lparam.0 >> 16) & 0xFFFF) as i16);
    // SAFETY: called by the system for windows of this class; painting follows Begin/EndPaint.
    unsafe {
        match msg {
            WM_PAINT => {
                let mut ps = PAINTSTRUCT::default();
                let dc = BeginPaint(hwnd, &mut ps);
                paint(hwnd, dc);
                let _ = EndPaint(hwnd, &ps);
                LRESULT(0)
            }
            WM_ERASEBKGND => LRESULT(1),
            WM_SIZE => {
                let _ = InvalidateRect(Some(hwnd), None, false);
                LRESULT(0)
            }
            WM_MOUSEMOVE => {
                let first = STATE.with(|s| !std::mem::replace(&mut s.borrow_mut().tracking, true));
                if first {
                    let mut tme = TRACKMOUSEEVENT { cbSize: size_of::<TRACKMOUSEEVENT>() as u32, dwFlags: TME_LEAVE, hwndTrack: hwnd, dwHoverTime: 0 };
                    let _ = TrackMouseEvent(&mut tme);
                }
                set_hover(hwnd, part_at(hwnd, x, y));
                LRESULT(0)
            }
            WM_MOUSELEAVE => {
                STATE.with(|s| s.borrow_mut().tracking = false);
                set_hover(hwnd, None);
                LRESULT(0)
            }
            WM_SETCURSOR if (lparam.0 & 0xFFFF) as u32 == HTCLIENT => {
                let hot = STATE.with(|s| s.borrow().hover.is_some());
                let cursor = if hot { IDC_HAND } else { IDC_ARROW };
                SetCursor(LoadCursorW(None, cursor).ok());
                LRESULT(1)
            }
            WM_MOUSEWHEEL => {
                let delta = f32::from(((wparam.0 >> 16) & 0xFFFF) as i16) / 120.0;
                let (_, h) = client_size(hwnd);
                let (w, _) = client_size(hwnd);
                let k = scale_of();
                STATE.with(|s| {
                    let mut s = s.borrow_mut();
                    let (_, content) = layout(&s.model, w as f32 / k - GUTTER, s.show_all);
                    s.scroll = clamp_scroll(s.scroll - delta * 3.0 * (ROW + ROW_GAP) / 2.0, content, h as f32 / k);
                });
                let _ = InvalidateRect(Some(hwnd), None, false);
                LRESULT(0)
            }
            WM_LBUTTONDOWN | WM_LBUTTONDBLCLK => {
                match part_at(hwnd, x, y) {
                    Some(Part::ShowMore) => {
                        STATE.with(|s| {
                            let mut s = s.borrow_mut();
                            s.show_all = !s.show_all;
                        });
                        set_hover(hwnd, part_at(hwnd, x, y));
                        let _ = InvalidateRect(Some(hwnd), None, false);
                    }
                    Some(part @ (Part::Category(i) | Part::Management(i))) => {
                        let target = STATE.with(|s| {
                            let s = s.borrow();
                            let list = if matches!(part, Part::Category(_)) { &s.model.categories } else { &s.model.management };
                            list.get(i).and_then(|item| item.target)
                        });
                        if let (Some(t), Ok(parent)) = (target, GetParent(hwnd)) {
                            let _ = PostMessageW(Some(parent), WM_STORAGE_PICK, WPARAM(t.code()), LPARAM(0));
                        }
                    }
                    _ => {}
                }
                LRESULT(0)
            }
            _ => DefWindowProcW(hwnd, msg, wparam, lparam),
        }
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use super::*;
    use wm_disk::Node;

    fn tree(root: &str, files: &[(&str, u64)]) -> Tree {
        let node = |name: &str, dir: bool, size: u64, parent: Option<usize>| Node {
            entry_id: 0,
            object_id: 0,
            parent,
            name: name.into(),
            extension: if dir { None } else { name.rfind('.').map(|d| name[d + 1..].to_lowercase()) },
            is_directory: dir,
            size,
            allocated: size,
            files: u64::from(!dir),
            attributes: 0,
            link_count: 1,
            modified_ft: None,
            children: Vec::new(),
        };
        let mut nodes = vec![node(root, true, 0, None)];
        for (path, size) in files {
            let parts: Vec<&str> = path.split('\\').collect();
            let mut at = 0;
            for (k, part) in parts.iter().enumerate() {
                let dir = k + 1 < parts.len();
                let found = nodes[at].children.iter().copied().find(|&c| nodes[c].name == *part);
                at = match found {
                    Some(c) => c,
                    None => {
                        nodes.push(node(part, dir, if dir { 0 } else { *size }, Some(at)));
                        let c = nodes.len() - 1;
                        nodes[at].children.push(c);
                        c
                    }
                };
                if !dir {
                    let mut up = nodes[at].parent;
                    while let Some(p) = up {
                        nodes[p].size += size;
                        nodes[p].allocated += size;
                        nodes[p].files += 1;
                        up = nodes[p].parent;
                    }
                }
            }
        }
        Tree { root_path: PathBuf::from(root), nodes, allocation_estimated: 0, hard_links_skipped: 0, compressed_files: 0, sparse_files: 0, reparse_points: 0 }
    }

    const GB: u64 = 1 << 30;

    fn sample() -> Tree {
        tree(
            r"C:\",
            &[
                (r"Users\me\Videos\a.mp4", 40 * GB),
                (r"Users\me\Pictures\b.jpg", 10 * GB),
                (r"Users\me\Documents\c.pdf", 2 * GB),
                (r"Users\me\Music\d.mp3", 3 * GB),
                (r"Users\me\Downloads\setup.exe", GB),
                (r"Users\me\AppData\Local\Temp\x.dat", 5 * GB),
                (r"Program Files\App\app.dll", 20 * GB),
                (r"Windows\System32\k.dll", 30 * GB),
            ],
        )
    }

    #[test]
    fn the_whole_drive_shows_used_and_free_and_kinds_largest_first() {
        let t = sample();
        let s = Sorted::new(&t);
        let drive = Drive { name: "Local Disk (C:)".into(), total: 1000 * GB, free: 800 * GB };
        let m = build(Some(&drive), &t.root_path, true, Some(&Summary::of(&t, &s, 0)), None);
        assert_eq!(m.heading, "Local Disk (C:) – 1000.0 GB");
        assert!((m.used_fraction - 0.2).abs() < 1e-6);
        assert_eq!((m.used_text.as_str(), m.free_text.as_str()), ("200.0 GB used", "800.0 GB free"));
        let labels: Vec<&str> = m.categories.iter().map(|c| c.label.as_str()).collect();
        // 111 GB measured of 200 GB used: 89 GB the index could not see comes first.
        assert_eq!(labels[0], "Not measured (protected or not indexed)");
        assert_eq!(m.categories[0].detail, "89.0 GB");
        assert!(m.categories[0].target.is_none());
        assert_eq!(&labels[1..4], ["Videos", "Windows and system files", "Programs and app data"]);
        assert!((m.categories[1].fraction.unwrap() - 0.04).abs() < 1e-6, "bars compare with the drive's size");
        assert_eq!(m.categories[1].target, Some(Target::Kind(Kind::Videos)));
        assert_eq!(m.management.len(), 3);
        assert_eq!(m.management[0].note, "5.0 GB safe to delete, 1.0 GB probably safe");
        assert_eq!(m.management[0].target, Some(Target::Free));
    }

    #[test]
    fn a_folder_compares_with_itself_and_says_what_is_free_on_its_drive() {
        let t = tree(r"D:\Work", &[(r"a.mp4", 30 * GB), (r"b.jpg", 10 * GB)]);
        let s = Sorted::new(&t);
        let drive = Drive { name: "Data (D:)".into(), total: 400 * GB, free: 100 * GB };
        let m = build(Some(&drive), &t.root_path, false, Some(&Summary::of(&t, &s, 0)), None);
        assert_eq!(m.heading, "Work");
        assert!((m.used_fraction - 0.1).abs() < 1e-6);
        assert_eq!(m.used_text, "40.0 GB in this folder");
        assert_eq!(m.free_text, "100.0 GB free on Data (D:)");
        assert!(m.categories.iter().all(|c| c.target.is_some()), "no unmeasured row for a folder");
        assert!((m.categories[0].fraction.unwrap() - 0.75).abs() < 1e-6);
    }

    #[test]
    fn before_measuring_only_the_drive_and_status_show() {
        let drive = Drive { name: "Local Disk (C:)".into(), total: 100 * GB, free: 25 * GB };
        let m = build(Some(&drive), Path::new(r"C:\"), true, None, Some("Measuring from the index…"));
        assert_eq!(m.status.as_deref(), Some("Measuring from the index…"));
        assert!(m.categories.is_empty() && m.management.is_empty());
        let (parts, _) = layout(&m, 800.0, false);
        assert!(parts.iter().any(|(p, _)| *p == Part::Status));
        assert!(!parts.iter().any(|(p, _)| matches!(p, Part::Category(_) | Part::Section | Part::ShowMore)));
    }

    #[test]
    fn five_categories_until_show_more_then_all() {
        let t = sample();
        let s = Sorted::new(&t);
        let drive = Drive { name: "C".into(), total: 1000 * GB, free: 800 * GB };
        let m = build(Some(&drive), &t.root_path, true, Some(&Summary::of(&t, &s, 0)), None);
        assert!(m.categories.len() > FIRST_CATEGORIES);
        let count = |all| layout(&m, 800.0, all).0.iter().filter(|(p, _)| matches!(p, Part::Category(_))).count();
        assert_eq!(count(false), FIRST_CATEGORIES);
        assert_eq!(count(true), m.categories.len());
        let (parts, height) = layout(&m, 800.0, true);
        for pair in parts.windows(2) {
            assert!(pair[0].1.b <= pair[1].1.t, "{:?} overlaps {:?}", pair[0], pair[1]);
        }
        assert!(height >= parts.last().unwrap().1.b);
        assert!(layout(&m, 800.0, false).1 < height, "showing more makes the page taller");
    }

    #[test]
    fn clicks_find_rows_and_skip_gaps_and_headings() {
        let t = sample();
        let s = Sorted::new(&t);
        let m = build(None, &t.root_path, false, Some(&Summary::of(&t, &s, 0)), None);
        let (parts, _) = layout(&m, 600.0, false);
        let at = |part: Part| parts.iter().find(|(p, _)| *p == part).unwrap().1;
        let first = at(Part::Category(0));
        assert_eq!(hit(&parts, 10.0, first.t + 1.0), Some(Part::Category(0)));
        assert_eq!(hit(&parts, 10.0, first.b + ROW_GAP / 2.0), None, "the gap between rows");
        let heading = at(Part::Heading);
        assert_eq!(hit(&parts, 10.0, heading.t + 5.0), None);
        let m0 = at(Part::Management(2));
        assert_eq!(hit(&parts, 599.0, m0.t + 30.0), Some(Part::Management(2)));
        assert_eq!(hit(&parts, 600.0, m0.t + 30.0), None, "right edge is outside");
    }

    #[test]
    fn a_saved_summary_reads_back_and_builds_the_same_page() {
        let t = sample();
        let s = Sorted::new(&t);
        let summary = Summary::of(&t, &s, 1_766_000_000_000);
        assert_eq!(summary.files, 8);
        assert!(summary.kinds.iter().all(|(_, b)| *b > 0));
        let back = Summary::decode(&summary.encode()).unwrap();
        assert_eq!(back, summary);
        let drive = Drive { name: "C".into(), total: 1000 * GB, free: 800 * GB };
        assert_eq!(build(Some(&drive), &t.root_path, true, Some(&back), None), build(Some(&drive), &t.root_path, true, Some(&summary), None));
    }

    #[test]
    fn anything_but_a_whole_summary_is_not_read() {
        assert_eq!(Summary::decode(""), None);
        assert_eq!(Summary::decode("summary 2\nmeasured\t1"), None);
        assert_eq!(Summary::decode("summary 1\nmeasured\t1\nsize\t2"), None, "missing values");
        assert_eq!(Summary::decode("summary 1\nmeasured\t1\nsize\tx\nallocated\t1\nfiles\t1\nadvice\t1\t2\t3\t4"), None);
        let newer = "summary 1\nmeasured\t5\nsize\t10\nallocated\t12\nfiles\t3\nadvice\t1\t2\t3\t4\nkind\tholograms\t7\nkind\tvideos\t9\nextra\t1";
        let s = Summary::decode(newer).unwrap();
        assert_eq!(s.kinds, vec![(Kind::Videos, 9)], "an unknown kind is left out");
        assert_eq!((s.measured_ms, s.size, s.allocated, s.files, s.by_advice), (5, 10, 12, 3, [1, 2, 3, 4]));
    }

    #[test]
    fn every_kind_has_its_own_saved_name() {
        let keys: std::collections::HashSet<&str> = KINDS.iter().map(|&k| kind_key(k)).collect();
        assert_eq!(keys.len(), KINDS.len());
    }

    #[test]
    fn targets_round_trip_through_their_codes() {
        for t in KINDS.iter().map(|&k| Target::Kind(k)).chain([Target::Free, Target::Largest, Target::Duplicates]) {
            assert_eq!(Target::from_code(t.code()), Some(t));
        }
        assert_eq!(Target::from_code(99), None);
    }

    #[test]
    fn scrolling_stays_inside_the_content() {
        assert_eq!(clamp_scroll(-5.0, 1000.0, 400.0), 0.0);
        assert_eq!(clamp_scroll(900.0, 1000.0, 400.0), 600.0);
        assert_eq!(clamp_scroll(50.0, 300.0, 400.0), 0.0, "nothing to scroll");
        assert_eq!(clamp_scroll(f32::NAN, 1000.0, 400.0), 0.0);
    }
}
