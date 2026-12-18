//! A small toolkit over plain Win32 controls: creation, text, fonts, dialogs, the clipboard and
//! a virtual (owner-data) ListView whose rows live in Rust.

use std::cell::RefCell;
use std::collections::HashMap;
use std::path::PathBuf;
use std::rc::Rc;

use windows::Win32::Foundation::{HANDLE, HGLOBAL, HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::Graphics::Gdi::{CreateFontIndirectW, HFONT};
use windows::Win32::System::DataExchange::{CloseClipboard, EmptyClipboard, OpenClipboard, SetClipboardData};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Memory::{GMEM_MOVEABLE, GlobalAlloc, GlobalLock, GlobalUnlock};
use windows::Win32::UI::Controls::{
    LVCF_FMT, LVCF_TEXT, LVCF_WIDTH, LVCFMT_LEFT, LVCFMT_RIGHT, LVCOLUMNW, LVIF_TEXT, LVIS_FOCUSED, LVIS_SELECTED,
    LVITEMW, LVM_DELETECOLUMN, LVM_ENSUREVISIBLE, LVM_GETNEXTITEM, LVM_INSERTCOLUMNW, LVM_SETEXTENDEDLISTVIEWSTYLE,
    LVM_SETITEMCOUNT, LVM_SETITEMSTATE, LVNI_SELECTED, LVS_EX_DOUBLEBUFFER, LVS_EX_FULLROWSELECT,
    LVS_EX_HEADERDRAGDROP, LVS_OWNERDATA, LVS_REPORT, LVS_SHOWSELALWAYS, LVSICF_NOSCROLL, NMLVDISPINFOW,
    WC_BUTTONW, WC_COMBOBOXW, WC_EDITW, WC_LISTVIEWW, WC_STATICW,
};
use windows::Win32::UI::HiDpi::SystemParametersInfoForDpi;
use windows::Win32::UI::Input::KeyboardAndMouse::EnableWindow;
use windows::Win32::UI::Controls::LIST_VIEW_ITEM_STATE_FLAGS;
use windows::Win32::UI::WindowsAndMessaging::{
    BS_AUTOCHECKBOX, BS_PUSHBUTTON, BM_GETCHECK, BM_SETCHECK, CB_ADDSTRING, CB_GETCURSEL, CB_RESETCONTENT, CB_SETCURSEL,
    CBS_DROPDOWNLIST, CreateWindowExW, ES_AUTOHSCROLL, GetWindowTextLengthW, GetWindowTextW, HMENU, IDYES,
    MB_DEFBUTTON2, MB_ICONERROR, MB_ICONINFORMATION, MB_ICONWARNING, MB_OK, MB_YESNO, MESSAGEBOX_STYLE, MessageBoxW,
    MoveWindow, NONCLIENTMETRICSW, SPI_GETNONCLIENTMETRICS, SW_HIDE, SW_SHOW, SendMessageW, SetWindowTextW,
    ShowWindow, WINDOW_EX_STYLE, WINDOW_STYLE, WM_SETFONT, WS_CHILD, WS_TABSTOP,
    WS_VSCROLL,
};
use windows::core::{PCWSTR, PWSTR};

pub const BASE_DPI: i32 = 96;

pub fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain([0]).collect()
}

pub fn scale(value: i32, dpi: u32) -> i32 {
    value * dpi as i32 / BASE_DPI
}

/// The system message font at `dpi`.
pub fn message_font(dpi: u32) -> HFONT {
    let mut metrics = NONCLIENTMETRICSW { cbSize: size_of::<NONCLIENTMETRICSW>() as u32, ..Default::default() };
    // SAFETY: metrics is a correctly sized out-parameter.
    let ok = unsafe {
        SystemParametersInfoForDpi(SPI_GETNONCLIENTMETRICS.0, metrics.cbSize, Some((&mut metrics as *mut NONCLIENTMETRICSW).cast()), 0, dpi)
    };
    if ok.is_err() {
        return HFONT::default();
    }
    // SAFETY: the LOGFONTW was filled by the system.
    unsafe { CreateFontIndirectW(&metrics.lfMessageFont) }
}

pub fn send(hwnd: HWND, msg: u32, wparam: usize, lparam: isize) -> LRESULT {
    // SAFETY: messages sent to controls this thread created; pointer arguments are the
    // callers' responsibility and are always valid for the duration of the call.
    unsafe { SendMessageW(hwnd, msg, Some(WPARAM(wparam)), Some(LPARAM(lparam))) }
}

fn create(parent: HWND, ex: WINDOW_EX_STYLE, class: PCWSTR, text: &str, style: WINDOW_STYLE, id: u16) -> HWND {
    let text = wide(text);
    // SAFETY: a child control of a valid parent; the strings outlive the call.
    unsafe {
        let instance = GetModuleHandleW(None).ok();
        CreateWindowExW(
            ex,
            class,
            PCWSTR(text.as_ptr()),
            WS_CHILD | style,
            0,
            0,
            0,
            0,
            Some(parent),
            Some(HMENU(id as usize as *mut _)),
            instance.map(Into::into),
            None,
        )
        .unwrap_or_default()
    }
}

/// A child control without extended styles.
pub fn create_control(parent: HWND, class: PCWSTR, text: &str, style: WINDOW_STYLE, id: u16) -> HWND {
    create(parent, WINDOW_EX_STYLE(0), class, text, style, id)
}

pub fn button(parent: HWND, text: &str, id: u16) -> HWND {
    create(parent, WINDOW_EX_STYLE(0), WC_BUTTONW, text, WS_TABSTOP | WINDOW_STYLE(BS_PUSHBUTTON as u32), id)
}

pub fn checkbox(parent: HWND, text: &str, id: u16) -> HWND {
    create(parent, WINDOW_EX_STYLE(0), WC_BUTTONW, text, WS_TABSTOP | WINDOW_STYLE(BS_AUTOCHECKBOX as u32), id)
}

pub fn label(parent: HWND, text: &str) -> HWND {
    create(parent, WINDOW_EX_STYLE(0), WC_STATICW, text, WINDOW_STYLE(0), 0)
}

/// A single-line edit box with grey placeholder text shown while it is empty.
pub fn edit(parent: HWND, id: u16, placeholder: &str) -> HWND {
    // No border of its own: the window paints the field around it.
    let h = create(parent, WINDOW_EX_STYLE(0), WC_EDITW, "", WS_TABSTOP | WINDOW_STYLE(ES_AUTOHSCROLL as u32), id);
    let cue = wide(placeholder);
    // EM_SETCUEBANNER, shown also while focused.
    send(h, 0x1501, 1, cue.as_ptr() as isize);
    h
}

pub fn combo(parent: HWND, id: u16, items: &[&str]) -> HWND {
    let h = create(parent, WINDOW_EX_STYLE(0), WC_COMBOBOXW, "", WS_TABSTOP | WS_VSCROLL | WINDOW_STYLE(CBS_DROPDOWNLIST as u32), id);
    set_combo_items(h, items);
    h
}

pub fn set_combo_items(h: HWND, items: &[&str]) {
    send(h, CB_RESETCONTENT, 0, 0);
    for item in items {
        let w = wide(item);
        send(h, CB_ADDSTRING, 0, w.as_ptr() as isize);
    }
    send(h, CB_SETCURSEL, 0, 0);
}

pub fn combo_index(h: HWND) -> usize {
    send(h, CB_GETCURSEL, 0, 0).0.max(0) as usize
}

pub fn set_combo_index(h: HWND, i: usize) {
    send(h, CB_SETCURSEL, i, 0);
}

pub fn is_checked(h: HWND) -> bool {
    crate::widgets::is_selected(h).unwrap_or_else(|| send(h, BM_GETCHECK, 0, 0).0 == 1)
}

pub fn set_checked(h: HWND, on: bool) {
    if crate::widgets::is_widget(h) {
        crate::widgets::set_selected(h, on);
    } else {
        send(h, BM_SETCHECK, usize::from(on), 0);
    }
}

pub fn set_text(h: HWND, text: &str) {
    let w = wide(text);
    // SAFETY: valid window; NUL-terminated text.
    unsafe {
        let _ = SetWindowTextW(h, PCWSTR(w.as_ptr()));
    }
}

pub fn text(h: HWND) -> String {
    // SAFETY: valid window; the buffer is sized from the reported length.
    unsafe {
        let n = GetWindowTextLengthW(h);
        let mut buf = vec![0u16; n as usize + 1];
        let got = GetWindowTextW(h, &mut buf);
        String::from_utf16_lossy(&buf[..got as usize])
    }
}

pub fn set_font(h: HWND, font: HFONT) {
    send(h, WM_SETFONT, font.0 as usize, 1);
}

pub fn place(h: HWND, x: i32, y: i32, w: i32, height: i32) {
    // SAFETY: valid window.
    unsafe {
        let _ = MoveWindow(h, x, y, w.max(0), height.max(0), true);
    }
}

pub fn show(h: HWND, visible: bool) {
    // SAFETY: valid window.
    unsafe {
        let _ = ShowWindow(h, if visible { SW_SHOW } else { SW_HIDE });
    }
}

pub fn enable(h: HWND, on: bool) {
    // SAFETY: valid window.
    unsafe {
        let _ = EnableWindow(h, on);
    }
}

fn message_box(owner: HWND, text: &str, caption: &str, style: MESSAGEBOX_STYLE) -> i32 {
    let (t, c) = (wide(text), wide(caption));
    // SAFETY: NUL-terminated strings alive for the call.
    unsafe { MessageBoxW(Some(owner), PCWSTR(t.as_ptr()), PCWSTR(c.as_ptr()), style).0 }
}

pub fn info(owner: HWND, text: &str) {
    message_box(owner, text, crate::APP_TITLE, MB_OK | MB_ICONINFORMATION);
}

pub fn error(owner: HWND, text: &str) {
    message_box(owner, text, crate::APP_TITLE, MB_OK | MB_ICONERROR);
}

/// Asks a yes/no question; "No" is the default button.
pub fn confirm(owner: HWND, text: &str) -> bool {
    message_box(owner, text, crate::APP_TITLE, MB_YESNO | MB_ICONWARNING | MB_DEFBUTTON2) == IDYES.0
}

pub fn copy_to_clipboard(owner: HWND, text: &str) -> bool {
    let w = wide(text);
    let bytes = w.len() * 2;
    // SAFETY: standard clipboard sequence; on success the clipboard owns the memory.
    unsafe {
        if OpenClipboard(Some(owner)).is_err() {
            return false;
        }
        let _ = EmptyClipboard();
        let ok = (|| -> windows::core::Result<()> {
            let mem: HGLOBAL = GlobalAlloc(GMEM_MOVEABLE, bytes)?;
            let p = GlobalLock(mem).cast::<u16>();
            if p.is_null() {
                return Err(windows::core::Error::from_thread());
            }
            std::ptr::copy_nonoverlapping(w.as_ptr(), p, w.len());
            let _ = GlobalUnlock(mem);
            SetClipboardData(13 /* CF_UNICODETEXT */, Some(HANDLE(mem.0)))?;
            Ok(())
        })()
        .is_ok();
        let _ = CloseClipboard();
        ok
    }
}

/// The folder picker (Common Item Dialog). `None` when cancelled.
pub fn pick_folder(owner: HWND, title: &str) -> Option<PathBuf> {
    use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, CoCreateInstance, CoTaskMemFree};
    use windows::Win32::UI::Shell::{FOS_FORCEFILESYSTEM, FOS_PICKFOLDERS, FileOpenDialog, IFileOpenDialog, SIGDN_FILESYSPATH};
    let t = wide(title);
    // SAFETY: COM is initialised on this (UI) thread; the dialog is modal to `owner`.
    unsafe {
        let dialog: IFileOpenDialog = CoCreateInstance(&FileOpenDialog, None, CLSCTX_INPROC_SERVER).ok()?;
        let options = dialog.GetOptions().ok()?;
        dialog.SetOptions(options | FOS_PICKFOLDERS | FOS_FORCEFILESYSTEM).ok()?;
        let _ = dialog.SetTitle(PCWSTR(t.as_ptr()));
        dialog.Show(Some(owner)).ok()?;
        let item = dialog.GetResult().ok()?;
        let name = item.GetDisplayName(SIGDN_FILESYSPATH).ok()?;
        let path = name.to_string().ok();
        CoTaskMemFree(Some(name.0 as *const _));
        path.map(PathBuf::from)
    }
}

// ---------------------------------------------------------------------------------------------
// Virtual ListView

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Align {
    Left,
    Right,
}

#[derive(Debug, Default)]
struct TableData {
    rows: Vec<Vec<String>>,
    /// System image list index per row (-1: none).
    icons: Vec<i32>,
    /// Checkbox state per row, for tables with checkboxes (empty: none).
    checks: Vec<bool>,
}

thread_local! {
    /// Row data of every table, by ListView handle, for LVN_GETDISPINFO. Kept apart from the
    /// application state so the ListView can ask for text while that state is busy.
    static TABLES: RefCell<HashMap<isize, Rc<RefCell<TableData>>>> = RefCell::new(HashMap::new());
}

/// A report-mode ListView in owner-data mode: Windows asks for visible cells only.
#[derive(Debug, Clone)]
pub struct Table {
    pub hwnd: HWND,
    data: Rc<RefCell<TableData>>,
    columns: usize,
}

impl Table {
    pub fn new(parent: HWND, id: u16, multi_select: bool) -> Self {
        // The system image list is shared: the ListView must never destroy it.
        let mut style = WINDOW_STYLE(LVS_REPORT | LVS_OWNERDATA | LVS_SHOWSELALWAYS | windows::Win32::UI::Controls::LVS_SHAREIMAGELISTS) | WS_TABSTOP;
        if !multi_select {
            style |= WINDOW_STYLE(windows::Win32::UI::Controls::LVS_SINGLESEL);
        }
        let hwnd = create(parent, WINDOW_EX_STYLE(0), WC_LISTVIEWW, "", style, id);
        let ext = LVS_EX_FULLROWSELECT | LVS_EX_DOUBLEBUFFER | LVS_EX_HEADERDRAGDROP;
        send(hwnd, LVM_SETEXTENDEDLISTVIEWSTYLE, ext as usize, ext as isize);
        let data = Rc::new(RefCell::new(TableData::default()));
        TABLES.with(|t| t.borrow_mut().insert(hwnd.0 as isize, Rc::clone(&data)));
        // SAFETY: subclassing our own control; removed on WM_NCDESTROY.
        unsafe {
            let _ = windows::Win32::UI::Shell::SetWindowSubclass(hwnd, Some(table_proc), TABLE_SUBCLASS, 0);
        }
        Self { hwnd, data, columns: 0 }
    }

    pub fn set_columns(&mut self, columns: &[(&str, i32, Align)], dpi: u32) {
        for _ in 0..self.columns {
            send(self.hwnd, LVM_DELETECOLUMN, 0, 0);
        }
        for (i, (title, width, align)) in columns.iter().enumerate() {
            let mut t = wide(title);
            let col = LVCOLUMNW {
                mask: LVCF_TEXT | LVCF_WIDTH | LVCF_FMT,
                fmt: if *align == Align::Right { LVCFMT_RIGHT } else { LVCFMT_LEFT },
                cx: scale(*width, dpi),
                pszText: PWSTR(t.as_mut_ptr()),
                ..Default::default()
            };
            send(self.hwnd, LVM_INSERTCOLUMNW, i, &col as *const _ as isize);
        }
        self.columns = columns.len();
    }

    /// Shows icons from the system image list in the first column.
    pub fn use_icons(&self) {
        let list = crate::icons::system_list();
        send(self.hwnd, windows::Win32::UI::Controls::LVM_SETIMAGELIST, windows::Win32::UI::Controls::LVSIL_SMALL as usize, list.0);
    }

    /// Replaces every row, with an icon per row (see [`Table::use_icons`]). Selection is cleared.
    pub fn set_rows_with_icons(&self, rows: Vec<Vec<String>>, icons: Vec<i32>) {
        self.data.borrow_mut().icons = icons;
        self.set_rows_keeping_icons(rows);
    }

    /// Replaces every row. Selection is cleared.
    /// Shows a checkbox in front of every row; its state comes from [`Table::set_checks`].
    /// (An owner-data list asks for the state like it asks for text.)
    pub fn use_checkboxes(&self) {
        use windows::Win32::UI::Controls::{LVIS_STATEIMAGEMASK, LVM_SETCALLBACKMASK, LVS_EX_CHECKBOXES};
        send(self.hwnd, LVM_SETEXTENDEDLISTVIEWSTYLE, LVS_EX_CHECKBOXES as usize, LVS_EX_CHECKBOXES as isize);
        send(self.hwnd, LVM_SETCALLBACKMASK, LVIS_STATEIMAGEMASK.0 as usize, 0);
    }

    /// The ticked state of every row (rows beyond the list are unticked).
    pub fn set_checks(&self, checks: Vec<bool>) {
        self.data.borrow_mut().checks = checks;
        // SAFETY: repainting our own control.
        unsafe {
            let _ = windows::Win32::Graphics::Gdi::InvalidateRect(Some(self.hwnd), None, false);
        }
    }

    /// Selects every row (Ctrl+A).
    pub fn select_all(&self) {
        let set = LVITEMW { stateMask: LVIS_SELECTED, state: LVIS_SELECTED, ..Default::default() };
        send(self.hwnd, LVM_SETITEMSTATE, usize::MAX, &set as *const _ as isize);
    }

    /// The row whose checkbox is at `point` (client coordinates), if any.
    pub fn checkbox_at(&self, point: windows::Win32::Foundation::POINT) -> Option<usize> {
        use windows::Win32::UI::Controls::{LVHITTESTINFO, LVHT_ONITEMSTATEICON, LVM_HITTEST};
        if self.data.borrow().checks.is_empty() {
            return None;
        }
        let mut hit = LVHITTESTINFO { pt: point, ..Default::default() };
        let r = send(self.hwnd, LVM_HITTEST, 0, &mut hit as *mut _ as isize).0;
        (r >= 0 && hit.flags & LVHT_ONITEMSTATEICON == LVHT_ONITEMSTATEICON).then_some(r as usize)
    }

    pub fn set_rows(&self, rows: Vec<Vec<String>>) {
        self.data.borrow_mut().icons.clear();
        self.set_rows_keeping_icons(rows);
    }

    fn set_rows_keeping_icons(&self, rows: Vec<Vec<String>>) {
        let n = rows.len();
        self.data.borrow_mut().rows = rows;
        // The borrow is released before the ListView asks for text.
        send(self.hwnd, LVM_SETITEMCOUNT, n, LVSICF_NOSCROLL as isize);
        self.select(None);
        // SAFETY: valid window.
        unsafe {
            let _ = windows::Win32::Graphics::Gdi::InvalidateRect(Some(self.hwnd), None, true);
        }
    }

    /// Replaces rows keeping the count and selection (for in-place updates).
    pub fn update_rows(&self, rows: Vec<Vec<String>>) {
        self.update_rows_with_icons(rows, None);
    }

    /// As [`Table::update_rows`], replacing the icons too when given.
    pub fn update_rows_with_icons(&self, rows: Vec<Vec<String>>, icons: Option<Vec<i32>>) {
        if let Some(icons) = icons {
            self.data.borrow_mut().icons = icons;
        }
        let n = rows.len();
        let same = self.data.borrow().rows.len() == n;
        self.data.borrow_mut().rows = rows;
        if same {
            // SAFETY: valid window.
            unsafe {
                let _ = windows::Win32::Graphics::Gdi::InvalidateRect(Some(self.hwnd), None, false);
            }
        } else {
            send(self.hwnd, LVM_SETITEMCOUNT, n, LVSICF_NOSCROLL as isize);
        }
    }

    pub fn len(&self) -> usize {
        self.data.borrow().rows.len()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    pub fn selected(&self) -> Option<usize> {
        let r = send(self.hwnd, LVM_GETNEXTITEM, usize::MAX, LVNI_SELECTED as isize).0;
        (r >= 0).then_some(r as usize)
    }

    pub fn selected_all(&self) -> Vec<usize> {
        let mut out = Vec::new();
        let mut at = usize::MAX;
        loop {
            let r = send(self.hwnd, LVM_GETNEXTITEM, at, LVNI_SELECTED as isize).0;
            if r < 0 {
                break;
            }
            out.push(r as usize);
            at = r as usize;
        }
        out
    }

    pub fn select(&self, index: Option<usize>) {
        let both = LIST_VIEW_ITEM_STATE_FLAGS(LVIS_SELECTED.0 | LVIS_FOCUSED.0);
        let clear = LVITEMW { stateMask: both, state: Default::default(), ..Default::default() };
        send(self.hwnd, LVM_SETITEMSTATE, usize::MAX, &clear as *const _ as isize);
        if let Some(i) = index {
            let set = LVITEMW { stateMask: both, state: both, ..Default::default() };
            send(self.hwnd, LVM_SETITEMSTATE, i, &set as *const _ as isize);
            send(self.hwnd, LVM_ENSUREVISIBLE, i, 0);
        }
    }
}

const TABLE_SUBCLASS: usize = 0x574D_5442; // "WMTB"

/// Colours the column header text with the theme (the dark header theme keeps dark text).
unsafe extern "system" fn table_proc(h: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM, _id: usize, _data: usize) -> LRESULT {
    use windows::Win32::Graphics::Gdi::SetTextColor;
    use windows::Win32::UI::Controls::{CDDS_ITEMPREPAINT, CDDS_PREPAINT, CDRF_DODEFAULT, CDRF_NOTIFYITEMDRAW, NM_CUSTOMDRAW, NMCUSTOMDRAW, NMHDR};
    use windows::Win32::UI::Shell::{DefSubclassProc, RemoveWindowSubclass};
    use windows::Win32::UI::WindowsAndMessaging::{WM_NCDESTROY, WM_NOTIFY};
    match msg {
        WM_NOTIFY => {
            // SAFETY: WM_NOTIFY carries an NMHDR.
            let hdr = unsafe { &*(lparam.0 as *const NMHDR) };
            if hdr.code == NM_CUSTOMDRAW {
                // SAFETY: NM_CUSTOMDRAW from the header carries an NMCUSTOMDRAW.
                let cd = unsafe { &*(lparam.0 as *const NMCUSTOMDRAW) };
                if cd.dwDrawStage == CDDS_PREPAINT {
                    return LRESULT(CDRF_NOTIFYITEMDRAW as isize);
                }
                if cd.dwDrawStage == CDDS_ITEMPREPAINT {
                    // SAFETY: the header's paint DC.
                    unsafe { SetTextColor(cd.hdc, crate::theme::palette().text_secondary) };
                    return LRESULT(CDRF_DODEFAULT as isize);
                }
            }
        }
        WM_NCDESTROY => {
            TABLES.with(|t| t.borrow_mut().remove(&(h.0 as isize)));
            // SAFETY: removing the subclass installed in Table::new.
            unsafe {
                let _ = RemoveWindowSubclass(h, Some(table_proc), TABLE_SUBCLASS);
            }
        }
        _ => {}
    }
    // SAFETY: default processing for the subclassed control.
    unsafe { DefSubclassProc(h, msg, wparam, lparam) }
}

/// Answers LVN_GETDISPINFO for any [`Table`]. Returns `true` if it was one of ours.
///
/// # Safety
/// `info` must be the NMLVDISPINFOW the ListView sent.
pub unsafe fn answer_display_info(info: *mut NMLVDISPINFOW) -> bool {
    // SAFETY: guaranteed by the caller.
    let info = unsafe { &mut *info };
    let Some(data) = TABLES.with(|t| t.borrow().get(&(info.hdr.hwndFrom.0 as isize)).cloned()) else { return false };
    let Ok(data) = data.try_borrow() else { return true };
    let item = &mut info.item;
    if item.mask & LVIF_TEXT == LVIF_TEXT && !item.pszText.is_null() && item.cchTextMax > 0 {
        let text = data.rows.get(item.iItem as usize).and_then(|r| r.get(item.iSubItem as usize)).map_or("", String::as_str);
        let max = item.cchTextMax as usize - 1;
        let mut n = 0;
        for unit in text.encode_utf16().take(max) {
            // SAFETY: the ListView's buffer holds cchTextMax units; at most max are written plus NUL.
            unsafe { *item.pszText.0.add(n) = unit };
            n += 1;
        }
        // SAFETY: as above.
        unsafe { *item.pszText.0.add(n) = 0 };
    }
    if item.mask & windows::Win32::UI::Controls::LVIF_STATE == windows::Win32::UI::Controls::LVIF_STATE && !data.checks.is_empty() {
        let on = data.checks.get(item.iItem as usize).copied().unwrap_or(false);
        // State image 1 is the empty box, 2 the ticked one.
        item.state = windows::Win32::UI::Controls::LIST_VIEW_ITEM_STATE_FLAGS(if on { 2 << 12 } else { 1 << 12 });
        item.stateMask = windows::Win32::UI::Controls::LVIS_STATEIMAGEMASK;
    }
    if item.mask & windows::Win32::UI::Controls::LVIF_IMAGE == windows::Win32::UI::Controls::LVIF_IMAGE && item.iSubItem == 0 {
        item.iImage = data.icons.get(item.iItem as usize).copied().unwrap_or(-1);
    }
    true
}
