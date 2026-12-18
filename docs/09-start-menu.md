# 9. Start menu (`windows-manager-start.exe`)

Added 2026-12-17. A separate, unelevated program that opens in place of Windows' Start menu. It
has the Windows 11 look (acrylic backdrop, rounded corners, Segoe UI Variable, the accent colour,
light and dark) and the Windows XP layout, and searches with Windows Manager's own index.

## 9.1 What it shows

| Area | Contents |
|---|---|
| Search box (top) | Windows Manager's query syntax. Type at once: the menu has the keyboard when it opens |
| Left column | Pinned programs (32 px icons), a divider, then the most-used programs (from this menu's own counts, seeded from Windows' UserAssist counts), "All programs" at the bottom |
| All programs | Replaces the left column with a scrolling list, as Windows 7 did: both Start Menu\Programs folders (yours and All Users, merged like XP) plus Store apps from the Applications folder that have no shortcut. Folders open and close in place, their contents indented; Back (or Esc, or ←) returns |
| Right column (accent tint) | Documents, Recent items ▸, Pictures, Music, Downloads, This PC, Network · Control Panel, Settings, Default apps, Devices and Printers · Windows Manager, Run… |
| Footer | Your account picture and name, Sign out, Power ▸ (Lock, Sign out, Sleep, Restart, Shut down) |
| While typing | Left column becomes **Programs** (up to 30, by name) and **Files and folders** (up to 40, from the index, with their folders), in one scrolling list |

Right-click on a program or file: Open, Run as administrator (not for Store apps or folders), Open
file location, Pin to / Unpin from Start menu, Move up, Remove from this list. Right-click on a
folder (a folder place such as Documents or This PC, a folder in search results, a folder of All
programs) shows Windows' own context menu, the one Explorer shows, with Shift adding its extended
commands. Its commands are Windows' own, Delete included (to the Recycle Bin, as in Explorer).

Scrolling: the mouse wheel (three rows a notch; touchpads scroll smoothly), the scroll bar at the
list's right edge (drag the thumb or click the track), Page Up / Page Down, Home / End, and the
arrow keys, which keep the selected row in view. Keyboard: arrows, Enter, → opens a submenu, All
programs or a folder, ← closes the folder (or leaves All programs), Esc clears the search, then
leaves All programs, then closes, Ctrl+Backspace deletes a word, Ctrl+V pastes, the menu key or
Shift+F10 opens the right-click menu.

Pins and counts are kept per user in `%LOCALAPPDATA%\WindowsManager\start-menu.txt` (written
atomically). The first start pins File Explorer and Settings.

## 9.2 How it opens

* **Windows key and Ctrl+Esc**: a low-level keyboard hook on its own thread. A lone tap of the
  Windows key is held back; the hook presses an unassigned key (0xE8) while Windows is still down
  (so Explorer sees Windows+key and does not open its own menu), releases Windows, then presses
  0xE8 alone, which the menu has registered as a hotkey: Windows then gives the menu the right to
  come to the front. Ctrl+Esc is swallowed and becomes Ctrl+0xE8, the second hotkey. Win+E, Win+R
  and every other Windows-key shortcut still go to Windows unchanged.
* **Start button**: a low-level mouse hook swallows clicks inside the taskbars' Start buttons,
  found through UI Automation (`StartButton` in `Shell_TrayWnd` / `Shell_SecondaryTrayWnd`) and
  re-read every 3 seconds, so moving or re-aligning the taskbar is followed.
* While a program running as administrator (Windows Manager itself, for example) is the active
  window, Windows keeps this program's keys from reaching it, so the hotkey never arrives. The
  mouse hook therefore also posts the click to the menu window; when the active window is
  elevated, the menu opens from that message. It cannot take the keyboard from an elevated
  window: click in the menu before typing.
* Windows removes hooks that answer slowly; they are installed again every 30 seconds. The
  hook thread runs at the highest thread priority, because every mouse movement and key press on
  the computer waits for it: a busy computer must not make the pointer lag.
* Speed: the program list (about half a second to read through the shell) is read when the
  program starts and again on opening only when it is more than a minute old. A list read while
  the menu is open is applied when it closes, so nothing moves under the pointer. Icons load on a
  thread of their own, and those the menu shows first are loaded before it is opened.
  `cargo run --release -p wm-start --example load_timing` times each part.
* Starting the program again while it runs opens the menu (single instance per session).
* The menu opens above the Start button of the screen the pointer is on, left-aligned or
  centred like that taskbar, and closes when another window becomes active.

Command line: no arguments (run in the background), `--show`, `--exit` (close the running copy), `--no-takeover` (leave the keys and
button to Windows), `--install` / `--uninstall` (start at sign-in through
`HKCU\…\CurrentVersion\Run`, value `WindowsManagerStartMenu`; `--install` also adds
`Windows Manager.lnk` to the user's Start menu programs when `windows-manager.exe` is beside it), `--preview <file.png> [--dark|--light]
[--query text] [--scale n]` (draws the menu into an image and exits).

## 9.3 File search and security

The menu runs as the signed-in user and never elevated; it refuses to start elevated, so nothing
it opens runs as administrator unless "Run as administrator" is chosen (and then Windows asks).
Everything opens through `ShellExecuteExW` (the same path as Explorer): no command line, shell or
script is started.

The index belongs to the elevated engine, so the menu asks it through a new pipe,
`\\.\pipe\WindowsManager.UserSearch`:

* **Read-only and closed.** The only request is `files\t<query>` (at most 256 characters, no control
  characters). There is no command to open, change or delete anything.
* **Who may connect.** `D:P(A;;GA;;;SY)(A;;GA;;;BA)(A;;GRGW;;;IU)`: SYSTEM and administrators, and
  interactive users for reading and writing a request. Network logons have no access.
* **Files and folders only.** Registry terms are refused ("Registry search is in Windows Manager
  itself."): registry values can hold secrets and are not shown to unelevated programs.
* **What you can see.** At most 40 results. The engine impersonates the caller and keeps only paths
  that the caller could read the attributes of itself; it reverts before going on, and stops the
  process if the revert fails, rather than answering as SYSTEM.
* Served by the Windows service and by `windows-manager.exe`'s embedded engine, whichever is
  running. With neither, the menu still lists programs and says "File search needs Windows
  Manager: keep it open, or install its indexing service."

## 9.4 Verification

| What | How |
|---|---|
| Key handling (tap, chords, Ctrl+Esc, repeat, injected input ignored) | `keys` unit tests |
| UserAssist decoding, store format and pin rules, Start-menu tree merging, frequent list, program search, places, layout and keyboard order, palette | unit tests in `wm-start` |
| Search pipe: query syntax, deleted files dropped, 40-result cap, empty query, registry and malformed requests refused, production descriptor | `crates/engine/tests/user_search.rs` (a temporary folder, a unique pipe) |
| Reading this computer's applications, Start-menu folders and icons; running unelevated; finding the Start buttons | `crates/start-menu/tests/system.rs` (read-only) |
| Scrolling list: every item listed, rows and thumb moved by the offset, offsets past the end pulled back, rows outside the view neither drawn nor hit, keyboard order, bringing a row into view, dragging the thumb | `layout` unit tests |
| All programs tree (open folders, indentation, closed parents hiding open children); which rows get Windows' context menu and which Start menu folder a list folder is | `model` and `layout` unit tests |
| Drawing, light and dark, with search results and All programs scrolled | the same file renders previews into a temporary folder; previews were inspected by eye |
| The real window | opened with `--show --no-takeover` on the development machine and captured (Windows 11 backdrop, position by the left-aligned Start button) |
| Hotkey path | with the take-over running, sending the hook's key sequence opened the menu and made it the foreground window; the menu then closed as designed when another window was activated |

**Not verified yet:** a real press of the Windows key and a real click on the Start button
(the hooks ignore injected input, so they cannot be driven from a test; this needs a person at
the keyboard), whether Explorer then keeps its own menu closed, the power actions (they would
sign out or shut down the machine), launching programs from the menu, and Windows' context menu
on folders (it needs a real right-click; its commands are Windows' own). These are the first
things to try in the test run.

## 9.5 Limitations

* Windows' own Start menu is not removed or disabled; this program sits in front of it. If the
  program is closed or stops, Windows' menu is back. Win+X, Win+S, the Start button's right-click
  menu and touch-screen swipes stay Windows'.
* A full-screen game or an elevated window in front: low-level hooks do not see input sent to
  elevated windows, so there the Windows key opens Windows' Start menu. The Start button opens
  this menu, but typing needs a click in the menu first. Only a signed program with UI Access,
  installed under Program Files, could do better; this one is not.
* Live tiles, widgets, Windows' web search, Jump Lists in the menu and the Start button's own
  animation are not reproduced. Recent items lists the Recent folder.
* With a remote-desktop or tablet session, and on Windows 10, the Start button is found through
  its window rather than UI Automation; only Windows 11 was tried.
* High-contrast themes are not followed (the menu keeps its own palette).
* Accessibility: the menu draws its own rows and does not expose them to screen readers yet.
