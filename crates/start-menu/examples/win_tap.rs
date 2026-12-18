//! Development aid, not shipped: sends a Windows key press followed by what the keyboard hook
//! sends after a lone tap (the mask key down and up, Windows up, the mask key down and up), to check from a script that
//! the running menu's hotkey opens it and takes the foreground. Injected input is ignored by the
//! hook itself, so this checks the second half of the path only.

use windows::Win32::UI::Input::KeyboardAndMouse::{INPUT, INPUT_0, INPUT_KEYBOARD, KEYBD_EVENT_FLAGS, KEYBDINPUT, KEYEVENTF_KEYUP, SendInput, VIRTUAL_KEY, VK_LWIN};

fn key(vk: u16, up: bool) -> INPUT {
    let flags = if up { KEYEVENTF_KEYUP } else { KEYBD_EVENT_FLAGS(0) };
    INPUT { r#type: INPUT_KEYBOARD, Anonymous: INPUT_0 { ki: KEYBDINPUT { wVk: VIRTUAL_KEY(vk), wScan: 0, dwFlags: flags, time: 0, dwExtraInfo: 0 } } }
}

fn main() {
    let mask = wm_start::hooks::MASK_VK;
    // `--plain`: only the hotkey, as the Start-button click sends it.
    let inputs: Vec<INPUT> = if std::env::args().any(|a| a == "--plain") {
        vec![key(mask, false), key(mask, true)]
    } else {
        vec![key(VK_LWIN.0, false), key(mask, false), key(mask, true), key(VK_LWIN.0, true), key(mask, false), key(mask, true)]
    };
    // SAFETY: a plain array of keyboard inputs.
    let sent = unsafe { SendInput(&inputs, size_of::<INPUT>() as i32) };
    println!("sent {sent} of {}", inputs.len());
}
