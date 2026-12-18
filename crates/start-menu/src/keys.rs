//! When the Windows key, Ctrl+Esc or the Start button should open this menu instead of
//! Windows' own. Pure logic, fed by the low-level hooks with real (not injected) input.
//!
//! A tap of the Windows key on its own opens the menu; the key used with anything else
//! (Win+E, Win+drag, Win+click) is left entirely to Windows. To stop Windows' Start menu
//! from opening on the release, the hook holds back that one key-up and sends it again after
//! an unassigned key, so Windows sees a combination and does nothing.

/// The keys the logic tells apart.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Key {
    Win,
    Ctrl,
    Escape,
    Other,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Input {
    Down(Key),
    Up(Key),
    /// A mouse button went down anywhere.
    Click,
}

/// What the hook does with the event it was given.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Verdict {
    /// Let it through untouched.
    Pass,
    /// The Windows key was tapped alone: hold back this key-up, send the mask key and the
    /// key-up again, and open the menu.
    WinTapped,
    /// Ctrl+Esc: swallow the Escape press and open the menu.
    CtrlEscape,
    /// Swallow (the Escape release that belongs to a swallowed Ctrl+Esc press).
    Swallow,
}

#[derive(Debug, Default, Clone)]
pub struct Tracker {
    win_down: bool,
    combined: bool,
    ctrl_down: bool,
    escape_swallowed: bool,
}

impl Tracker {
    pub fn feed(&mut self, input: Input) -> Verdict {
        match input {
            Input::Down(Key::Win) => {
                if !self.win_down {
                    self.win_down = true;
                    // Ctrl+Win… is a combination too.
                    self.combined = self.ctrl_down;
                }
                Verdict::Pass
            }
            Input::Up(Key::Win) => {
                let tapped = self.win_down && !self.combined;
                self.win_down = false;
                self.combined = false;
                if tapped { Verdict::WinTapped } else { Verdict::Pass }
            }
            Input::Down(Key::Ctrl) => {
                self.ctrl_down = true;
                if self.win_down {
                    self.combined = true;
                }
                Verdict::Pass
            }
            Input::Up(Key::Ctrl) => {
                self.ctrl_down = false;
                Verdict::Pass
            }
            Input::Down(Key::Escape) if self.ctrl_down && !self.win_down => {
                self.escape_swallowed = true;
                Verdict::CtrlEscape
            }
            Input::Up(Key::Escape) if self.escape_swallowed => {
                self.escape_swallowed = false;
                Verdict::Swallow
            }
            Input::Down(_) | Input::Click => {
                if self.win_down {
                    self.combined = true;
                }
                Verdict::Pass
            }
            Input::Up(_) => Verdict::Pass,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use Input::{Click, Down, Up};

    fn run(inputs: &[Input]) -> Vec<Verdict> {
        let mut t = Tracker::default();
        inputs.iter().map(|&i| t.feed(i)).collect()
    }

    #[test]
    fn a_tap_of_the_windows_key_opens_the_menu() {
        assert_eq!(run(&[Down(Key::Win), Up(Key::Win)]), [Verdict::Pass, Verdict::WinTapped]);
        // Auto-repeat while held changes nothing.
        assert_eq!(run(&[Down(Key::Win), Down(Key::Win), Down(Key::Win), Up(Key::Win)]).last(), Some(&Verdict::WinTapped));
        // Twice in a row works twice.
        let v = run(&[Down(Key::Win), Up(Key::Win), Down(Key::Win), Up(Key::Win)]);
        assert_eq!(v.iter().filter(|&&x| x == Verdict::WinTapped).count(), 2);
    }

    #[test]
    fn combinations_stay_with_windows() {
        for second in [Key::Other, Key::Ctrl, Key::Escape] {
            let v = run(&[Down(Key::Win), Down(second), Up(second), Up(Key::Win)]);
            assert!(v.iter().all(|&x| x == Verdict::Pass), "Win+{second:?}: {v:?}");
        }
        // Win+click (e.g. Win+drag) and Ctrl+Win.
        assert!(run(&[Down(Key::Win), Click, Up(Key::Win)]).iter().all(|&x| x == Verdict::Pass));
        assert!(run(&[Down(Key::Ctrl), Down(Key::Win), Up(Key::Win), Up(Key::Ctrl)]).iter().all(|&x| x == Verdict::Pass));
        // A combination does not leak into the next tap.
        let v = run(&[Down(Key::Win), Down(Key::Other), Up(Key::Other), Up(Key::Win), Down(Key::Win), Up(Key::Win)]);
        assert_eq!(v.last(), Some(&Verdict::WinTapped));
    }

    #[test]
    fn a_release_without_a_press_is_ignored() {
        // E.g. the hook started while the key was held.
        assert_eq!(run(&[Up(Key::Win)]), [Verdict::Pass]);
    }

    #[test]
    fn ctrl_escape_opens_the_menu_and_its_release_is_swallowed() {
        let v = run(&[Down(Key::Ctrl), Down(Key::Escape), Up(Key::Escape), Up(Key::Ctrl)]);
        assert_eq!(v, [Verdict::Pass, Verdict::CtrlEscape, Verdict::Swallow, Verdict::Pass]);
        // Escape alone is left alone.
        assert_eq!(run(&[Down(Key::Escape), Up(Key::Escape)]), [Verdict::Pass, Verdict::Pass]);
    }
}
