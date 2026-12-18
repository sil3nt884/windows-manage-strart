//! Taking over the Windows key, Ctrl+Esc and the Start button, without touching Explorer.
//!
//! Low-level keyboard and mouse hooks run on a thread of their own that does nothing else, so
//! they always answer within Windows' time limit (a hook that is too slow is removed by
//! Windows, and the normal Start menu simply comes back). They are installed again every 30
//! seconds in case Windows removed them.
//!
//! The hooks never open the menu themselves. They send an unassigned key ([`MASK_VK`]) that
//! the menu window registered as a hotkey: a hotkey lets the menu come to the front, and the
//! extra key also tells Windows the Windows key was part of a combination, so its own Start
//! menu stays closed.
//!
//! Windows does not pass keys to a hook while an administrator's window is in front (the
//! Windows key then opens the normal Start menu), and keys this program sends do not reach such a
//! window either. A click on the Start button still reaches the mouse hook, so the hook also
//! tells the menu window about it directly ([`WM_START_CLICK`]); the menu then opens without the
//! hotkey.
//!
//! Every mouse movement on the computer waits for the mouse hook, so its thread runs at the
//! highest priority: a busy computer (an index being built, for example) must not make the
//! pointer lag.

use std::cell::RefCell;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::Duration;

use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    INPUT, INPUT_0, INPUT_KEYBOARD, KEYBD_EVENT_FLAGS, KEYBDINPUT, KEYEVENTF_EXTENDEDKEY, KEYEVENTF_KEYUP, SendInput, VIRTUAL_KEY, VK_CONTROL,
    VK_ESCAPE, VK_LCONTROL, VK_LWIN, VK_RCONTROL, VK_RWIN,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CallNextHookEx, DispatchMessageW, GetMessageW, HC_ACTION, HHOOK, KBDLLHOOKSTRUCT, LLKHF_INJECTED, LLMHF_INJECTED, MSG,
    MSLLHOOKSTRUCT, PostThreadMessageW, SetTimer, SetWindowsHookExW, TranslateMessage, UnhookWindowsHookEx, WH_KEYBOARD_LL, WH_MOUSE_LL,
    WM_KEYDOWN, WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MBUTTONDOWN, WM_QUIT, WM_RBUTTONDOWN, WM_SYSKEYDOWN, WM_TIMER, WM_XBUTTONDOWN,
};

use crate::keys::{Input, Key, Tracker, Verdict};

/// The unassigned virtual key sent to mask the Windows key and registered as the menu's hotkey.
pub const MASK_VK: u16 = 0xE8;
/// Marks input this program sends, so its own hooks let it through.
const MARK: usize = 0x574D_5354;

struct Context {
    tracker: Tracker,
    swallow_up: bool,
    buttons: Arc<Mutex<Vec<RECT>>>,
    /// The menu window, told about clicks on the Start button.
    window: isize,
}

/// Posted to the menu window when the Start button is clicked (the hotkey may not arrive when an
/// administrator's window is in front).
pub const WM_START_CLICK: u32 = windows::Win32::UI::WindowsAndMessaging::WM_APP + 3;

thread_local! {
    static CONTEXT: RefCell<Option<Context>> = const { RefCell::new(None) };
}

fn key_input(vk: u16, up: bool) -> INPUT {
    let mut flags = if up { KEYEVENTF_KEYUP } else { KEYBD_EVENT_FLAGS(0) };
    if matches!(VIRTUAL_KEY(vk), VK_LWIN | VK_RWIN) {
        flags |= KEYEVENTF_EXTENDEDKEY;
    }
    INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 { ki: KEYBDINPUT { wVk: VIRTUAL_KEY(vk), wScan: 0, dwFlags: flags, time: 0, dwExtraInfo: MARK } },
    }
}

fn send(keys: &[(u16, bool)]) {
    let inputs: Vec<INPUT> = keys.iter().map(|&(vk, up)| key_input(vk, up)).collect();
    // SAFETY: a valid array of keyboard inputs.
    unsafe { SendInput(&inputs, size_of::<INPUT>() as i32) };
}

/// Sends the mask key: the menu's hotkey fires (with whatever modifiers are held).
pub fn press_mask() {
    send(&[(MASK_VK, false), (MASK_VK, true)]);
}

fn classify(vk: u32) -> Key {
    match VIRTUAL_KEY(vk as u16) {
        VK_LWIN | VK_RWIN => Key::Win,
        VK_LCONTROL | VK_RCONTROL | VK_CONTROL => Key::Ctrl,
        VK_ESCAPE => Key::Escape,
        _ => Key::Other,
    }
}

unsafe extern "system" fn keyboard(code: i32, w: WPARAM, l: LPARAM) -> LRESULT {
    if code == HC_ACTION as i32 {
        // SAFETY: for HC_ACTION, lParam points to a KBDLLHOOKSTRUCT.
        let kb = unsafe { &*(l.0 as *const KBDLLHOOKSTRUCT) };
        // Injected input (ours or other programs') is not the user's key press.
        if (kb.flags & LLKHF_INJECTED).0 == 0 {
            let key = classify(kb.vkCode);
            let input = if matches!(w.0 as u32, WM_KEYDOWN | WM_SYSKEYDOWN) { Input::Down(key) } else { Input::Up(key) };
            let verdict = CONTEXT.with(|c| c.borrow_mut().as_mut().map_or(Verdict::Pass, |c| c.tracker.feed(input)));
            match verdict {
                Verdict::Pass => {}
                Verdict::WinTapped => {
                    // Hold back this release. The mask key pressed while Windows is still down
                    // is not a hotkey, so Explorer sees Windows+key and does not open its menu;
                    // after the release, the mask key alone is the menu's hotkey.
                    send(&[(MASK_VK, false), (MASK_VK, true), (kb.vkCode as u16, true), (MASK_VK, false), (MASK_VK, true)]);
                    return LRESULT(1);
                }
                Verdict::CtrlEscape => {
                    press_mask();
                    return LRESULT(1);
                }
                Verdict::Swallow => return LRESULT(1),
            }
        }
    }
    // SAFETY: passes the event on unchanged.
    unsafe { CallNextHookEx(None, code, w, l) }
}

fn inside(r: &RECT, p: POINT) -> bool {
    p.x >= r.left && p.x < r.right && p.y >= r.top && p.y < r.bottom
}

unsafe extern "system" fn mouse(code: i32, w: WPARAM, l: LPARAM) -> LRESULT {
    if code == HC_ACTION as i32 {
        // SAFETY: for HC_ACTION, lParam points to an MSLLHOOKSTRUCT.
        let m = unsafe { &*(l.0 as *const MSLLHOOKSTRUCT) };
        if m.flags & LLMHF_INJECTED == 0 {
            let message = w.0 as u32;
            let swallow = CONTEXT.with(|c| {
                let mut c = c.borrow_mut();
                let Some(c) = c.as_mut() else { return false };
                if matches!(message, WM_LBUTTONDOWN | WM_RBUTTONDOWN | WM_MBUTTONDOWN | WM_XBUTTONDOWN) {
                    c.tracker.feed(Input::Click);
                }
                match message {
                    WM_LBUTTONDOWN => {
                        // Never wait for the lock here; a click during a refresh goes to Windows.
                        let hit = c.buttons.try_lock().is_ok_and(|b| b.iter().any(|r| inside(r, m.pt)));
                        if hit {
                            c.swallow_up = true;
                            press_mask();
                            // SAFETY: posting to this program's own window.
                            let _ = unsafe {
                                windows::Win32::UI::WindowsAndMessaging::PostMessageW(Some(HWND(c.window as *mut _)), WM_START_CLICK, WPARAM(0), LPARAM(0))
                            };
                        }
                        hit
                    }
                    WM_LBUTTONUP if c.swallow_up => {
                        c.swallow_up = false;
                        true
                    }
                    _ => false,
                }
            });
            if swallow {
                return LRESULT(1);
            }
        }
    }
    // SAFETY: passes the event on unchanged.
    unsafe { CallNextHookEx(None, code, w, l) }
}

fn install() -> (Option<HHOOK>, Option<HHOOK>) {
    // SAFETY: the procedures live for the whole program; the module handle is this program's.
    unsafe {
        let module = GetModuleHandleW(None).ok().map(|m| m.into());
        let k = SetWindowsHookExW(WH_KEYBOARD_LL, Some(keyboard), module, 0).ok();
        let m = SetWindowsHookExW(WH_MOUSE_LL, Some(mouse), module, 0).ok();
        (k, m)
    }
}

fn remove(hooks: (Option<HHOOK>, Option<HHOOK>)) {
    for h in [hooks.0, hooks.1].into_iter().flatten() {
        // SAFETY: a hook installed by this thread.
        let _ = unsafe { UnhookWindowsHookEx(h) };
    }
}

/// The hook thread. Dropping it removes the hooks.
#[derive(Debug)]
pub struct Hooks {
    thread_id: u32,
    thread: Option<JoinHandle<()>>,
}

impl Hooks {
    /// `buttons`: where the Start buttons are on screen (see [`watch_start_buttons`]); empty
    /// leaves the Start button to Windows.
    pub fn start(buttons: Arc<Mutex<Vec<RECT>>>, window: HWND) -> Result<Self, String> {
        let (tx, rx) = std::sync::mpsc::channel();
        let window = window.0 as isize;
        let thread = std::thread::Builder::new()
            .name("wm-start-hooks".into())
            .spawn(move || {
                // The whole computer's mouse and keyboard wait for these hooks.
                // SAFETY: plain calls on this thread.
                unsafe {
                    use windows::Win32::System::Threading::{GetCurrentThread, SetThreadPriority, THREAD_PRIORITY_TIME_CRITICAL};
                    let _ = SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_TIME_CRITICAL);
                }
                CONTEXT.with(|c| *c.borrow_mut() = Some(Context { tracker: Tracker::default(), swallow_up: false, buttons, window }));
                let mut hooks = install();
                let ok = hooks.0.is_some();
                // SAFETY: plain call; the id identifies this thread for PostThreadMessageW.
                let _ = tx.send((unsafe { windows::Win32::System::Threading::GetCurrentThreadId() }, ok));
                // SAFETY: a thread timer (no window); message loop below.
                unsafe { SetTimer(None, 0, 30_000, None) };
                let mut msg = MSG::default();
                // SAFETY: standard message loop for this thread.
                while unsafe { GetMessageW(&mut msg, None, 0, 0) }.as_bool() {
                    if msg.message == WM_TIMER {
                        // New hooks first, then the old ones go, so no key falls between.
                        let fresh = install();
                        remove(hooks);
                        hooks = fresh;
                    }
                    // SAFETY: as above.
                    unsafe {
                        let _ = TranslateMessage(&msg);
                        DispatchMessageW(&msg);
                    }
                }
                remove(hooks);
            })
            .map_err(|e| e.to_string())?;
        let (thread_id, ok) = rx.recv().map_err(|e| e.to_string())?;
        let hooks = Self { thread_id, thread: Some(thread) };
        if ok { Ok(hooks) } else { Err("Windows refused the keyboard hook".into()) }
    }
}

impl Drop for Hooks {
    fn drop(&mut self) {
        // SAFETY: plain call to a thread of this process.
        let _ = unsafe { PostThreadMessageW(self.thread_id, WM_QUIT, WPARAM(0), LPARAM(0)) };
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

/// Finds the Start buttons on every taskbar (UI Automation on Windows 11's taskbar, the
/// "Start" window on Windows 10), in screen pixels.
pub fn find_start_buttons() -> Vec<RECT> {
    use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, CoCreateInstance};
    use windows::Win32::UI::Accessibility::{CUIAutomation, IUIAutomation, TreeScope_Descendants, UIA_AutomationIdPropertyId};
    use windows::Win32::UI::WindowsAndMessaging::{FindWindowExW, FindWindowW, GetWindowRect};
    use windows::core::{BSTR, w};

    let mut trays = Vec::new();
    // SAFETY: plain window lookups.
    unsafe {
        if let Ok(t) = FindWindowW(w!("Shell_TrayWnd"), None) {
            trays.push(t);
        }
        let mut after: Option<HWND> = None;
        while let Ok(t) = FindWindowExW(None, after, w!("Shell_SecondaryTrayWnd"), None) {
            trays.push(t);
            after = Some(t);
        }
    }
    let mut out = Vec::new();
    // SAFETY: COM calls on UI Automation objects; window handles from above.
    unsafe {
        let uia: Option<IUIAutomation> = CoCreateInstance(&CUIAutomation, None, CLSCTX_INPROC_SERVER).ok();
        for tray in trays {
            let mut rect = None;
            if let Ok(start) = FindWindowExW(Some(tray), None, w!("Start"), None) {
                let mut r = RECT::default();
                if GetWindowRect(start, &mut r).is_ok() {
                    rect = Some(r);
                }
            }
            if rect.is_none()
                && let Some(uia) = &uia
                && let Ok(element) = uia.ElementFromHandle(tray)
                && let Ok(condition) = uia.CreatePropertyCondition(UIA_AutomationIdPropertyId, &BSTR::from("StartButton").into())
                && let Ok(button) = element.FindFirst(TreeScope_Descendants, &condition)
                && let Ok(r) = button.CurrentBoundingRectangle()
            {
                rect = Some(r);
            }
            if let Some(r) = rect.filter(|r| r.right > r.left && r.bottom > r.top) {
                out.push(r);
            }
        }
    }
    out
}

/// Keeps `buttons` current (taskbars move, appear with monitors, change alignment) until
/// `stop` is set.
pub fn watch_start_buttons(buttons: Arc<Mutex<Vec<RECT>>>, stop: Arc<AtomicBool>) -> Option<JoinHandle<()>> {
    std::thread::Builder::new()
        .name("wm-start-taskbar".into())
        .spawn(move || {
            // UI Automation from the process-wide multithreaded apartment (no message loop here).
            let _ = wm_windows_api::shell::keep_com_loaded();
            while !stop.load(Ordering::Acquire) {
                let found = find_start_buttons();
                if let Ok(mut b) = buttons.lock() {
                    *b = found;
                }
                for _ in 0..30 {
                    if stop.load(Ordering::Acquire) {
                        return;
                    }
                    std::thread::sleep(Duration::from_millis(100));
                }
            }
        })
        .ok()
}
