//! Development aid, not shipped: reports for two seconds whether the running Start menu's window
//! is visible and which window is in front, every 25 ms, to follow it opening and closing.

use windows::Win32::UI::WindowsAndMessaging::{GetClassNameW, GetForegroundWindow, IsWindowVisible};

fn main() {
    let menu = wm_start::ui::running_window().expect("the Start menu is not running");
    let mut last = String::new();
    let start = std::time::Instant::now();
    while start.elapsed().as_millis() < 2000 {
        // SAFETY: plain window queries.
        let line = unsafe {
            let fg = GetForegroundWindow();
            let mut name = [0u16; 128];
            let n = GetClassNameW(fg, &mut name);
            format!("menu visible={} front={}", IsWindowVisible(menu).as_bool(), String::from_utf16_lossy(&name[..n as usize]))
        };
        if line != last {
            println!("{:>5} ms {line}", start.elapsed().as_millis());
            last = line;
        }
        std::thread::sleep(std::time::Duration::from_millis(25));
    }
}
