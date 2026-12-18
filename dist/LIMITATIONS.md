# 8. Release status, benchmarks, security review and limitations

Recorded 2026-12-17 for the first test release. Same machine and conditions as
`07-scanner-benchmarks.md` (Ryzen 9 3900X, one NVMe disk, Windows 11 Pro 10.0.26300, **unelevated**
test runner).

## 8.1 What is implemented and how it was verified

| Phase | Implemented | Verified by |
|---|---|---|
| 1 Foundation | manifest, elevation gate, data directory, database | unit and integration tests; manifest read from the built executable |
| 2 Indexing | resumable multithreaded scanner, volumes | integration tests, `scan_bench` |
| 3 Monitoring | USN journal and directory-notification monitors, registry monitor, engine, Windows service, elevated-only control pipe | integration tests (directory notifications, registry, pipe security); **journal and service paths need elevation and were not run** |
| 4 Search | query language, cancellable searcher, trigram name index | unit and integration tests, `search_bench` |
| 5–6 Applications | Apps & Features (HKLM 64/32, HKCU, HKU), MSIX packages, Start-menu shortcuts, portable programs in the scope, uninstall command vetting, library, launching | integration tests on disposable keys; read-only pass over this computer's real inventory (the preview listed 249 applications); launching is implemented with `CreateProcessW` and the desktop shell but was only exercised by hand in development |
| 7–8 Removal | planner with evidence and confidence, modes, quarantine, registry backup, re-validation at execution, junction safety, lock diagnosis and resolution, history, restore, official uninstallers (vendor, MSI API, MSIX); file associations, context-menu entries, COM classes, type libraries, AppIDs and scheduled tasks (see 8.1.1) | end-to-end tests in a temporary folder, a disposable registry key and a disposable Task Scheduler folder (plan → execute → restore; junction swapped in after planning is refused; a file held open is diagnosed with its process); **official uninstallers were not run** (they change the computer) |
| 9 Disk | sizes (logical and on-disk, hard links once), largest, by kind with deletion advice (safe, probably safe, check first, keep) and where to free space, extension and application, empty folders, temporary files and caches, duplicates confirmed byte for byte, treemap | integration tests on a scanned temporary folder; unit tests for the kind and advice rules (Windows, program folders, AppData, Temp and cache folders, CACHEDIR.TAG, Downloads); treemap layout unit tests |
| 10 Release | repository policy check, clippy clean, release build, documentation | `cargo test --workspace`, `cargo clippy --workspace --all-targets` with no warnings |
| UI | native Win32: Search, Applications, Removal and recovery, Storage, Disk, Status and activity; first-start folder picker; `--scope` / `--computer` / `--config`; isolation switch; settings file `windows-manager.ini`; removal plan checkboxes and multi-row selection | the `preview` example opened the real window against a temporary isolated folder and captured every page: search results, application list, a leftover plan, the treemap and the duplicate list were checked on the captures |

### 8.1.1 Added after the first test release

* **File associations, context menus and COM.** Below the file-association roots
  (`HKCU\Software\Classes`, `HKLM\SOFTWARE\Classes` and its 32-bit view; in folder isolation
  `<test key>\Classes`) the planner proposes, at High confidence: ProgIDs whose commands or icon
  name the application's files (Shared and kept when they also open another application's
  program), the `Applications\<program>.exe` "Open with" entry, context-menu verbs and shell
  extensions in shared registrations (`*`, `Directory`, `Drive`, `Folder`,
  `SystemFileAssociations\…`), COM classes served by its files, their type libraries and AppIDs
  (Shared when other classes use the AppID). Shared file types such as `.txt` are never deleted:
  only the values naming a removed ProgID (`(Default)`, `OpenWithProgids`) go, after a backup.
  The registry guard now refuses deleting extension keys and the shared containers (`CLSID`,
  `TypeLib`, `AppID`, `*`, `Directory`, …) themselves. Paths are matched on name boundaries
  (`C:\Apps\Contoso` does not match `C:\Apps\Contoso Old`).
* **Scheduled tasks**, through the Task Scheduler COM interfaces: tasks that start one of the
  application's programs are High; tasks whose arguments or working folder name its folder are
  Medium; a matching task name alone is Low (display only); tasks that also start another
  application's program are Shared. Windows' own tasks (`\Microsoft\…`) and tasks that start a
  Windows program (or a bare program name found on the search path) are kept. In folder isolation
  only tasks in the Task Scheduler folder `\WindowsManagerTest` can change. The task's complete
  definition is saved before deletion and restore registers it again (never over an existing
  task); a task that stores a password is deleted but marked as not restorable.
* **Registry search case folding** covers every alphabet: value data, publishers and install
  locations are compared with the same Unicode folding as names (SQLite's `lower()` folded ASCII
  only).
* **Verified** (unelevated): end-to-end tests in a disposable registry key and Task Scheduler folder
  (plan → execute → restore for associations, COM registrations and tasks, with shared,
  unrelated and look-alike entries kept); guard unit tests; a read-only planning pass over this
  computer's whole registry and task list for an application that does not exist proposed nothing
  and took 2.4 s (release build); a read-only plan for the installed 7-Zip found its COM class in
  both views and its five shell-extension entries, and nothing else in the association roots.
  **Not run**: removing machine-wide associations, COM registrations or tasks of a real
  application (needs elevation and changes the computer).

### 8.1.2 Start menu

A separate program, `windows-manager-start.exe`, and a read-only search pipe in the engine for
it. Design, verification and limitations: `09-start-menu.md`.

### Not verified (needs an elevated session or a VM)

* Running `windows-manager.exe` elevated end to end (the preview runs the same window code
  unelevated, with the elevation gate bypassed only in that development example).
* Change-journal monitoring (tests exist, `#[ignore = "requires elevation"]`).
* Installing and running the Windows service, and the pipe round trip with an elevated client.
* Official uninstallers, ownership changes, ending programs, deletion at restart, stopping
  services: implemented and reachable only after confirmation, but not executed in tests.
* Coverage was not measured in this release (`cargo llvm-cov` was not run).

### Defects found and fixed during this phase

* The Start menu sometimes opened as an empty backdrop for a moment. It was shown before it was
  drawn: the first open made the graphics device after the window appeared (about 0.4 s on the
  development computer, measured by `a_window_is_shown_only_once_it_is_drawn`), and a frame lost
  with the device (after sleep, a driver update or a remote session) was not drawn again until
  the caret blinked, about half a second later. The device is now made when the menu starts, the
  window is cloaked while it is shown and drawn and uncloaked once drawn, and a lost frame is
  drawn again at once on a new device. Before the program list has been read once after sign-in
  (about 0.5 s warm, longer while Windows is still starting), the menu still opens with its pins
  and places but without the frequently used list, the user's name and picture, and some icons.
* Drawing the menu before it is seen then showed a white band, 6 pixels wide, inside its edge
  for about half a second on every open: activating a window that has a sizing frame (kept for
  the shadow and backdrop) makes Windows paint that frame, which used to be drawn over by the
  menu's later first paint. The menu now takes activation without the frame repaint, and has no
  frame from creation on (the size question at creation was left to Windows). Sampled on screen
  on the development computer: the white band was present from about 0.2 s to 0.6 s after the open
  before, and absent after; the menu now shows complete about 30 ms after it is asked to open.
* Setup (`windows-manager-setup.exe`, `docs/10-installation-and-releases.md`) was run on the
  development computer over an existing installation started from a build folder: the programs
  went to Program Files, the service kept its registration with the new program path (running,
  delayed automatic start), the Start menu's sign-in entry moved from the user's Run key to the
  machine's, the settings file was copied over, and the Apps entry and shortcut were made. The
  first run left no Start menu running: setup waited only for the old Start menu's window to
  close, and the new copy, started while the old process was still ending, found it running and
  left. Setup now waits for the closed programs' processes to end; run again over a running Start
  menu, the old one ended and the new one ran from Program Files as the signed-in user.
  Uninstalling was not run on this computer.
* The window took seconds to appear with isolation off: it ran the index's integrity check
  (`quick_check`, which reads the whole file) before creating the window. On a 613 MB test index
  of all of C: (1.45 million entries) that took 5.6 s cold and 3.1 s warm; every other step
  before the window took under 3 ms. The check now runs in the background and the queues that
  change the index wait for it (`docs/02-database-schema.md`); the window is on screen in about 0.18 s (debug build,
  `cargo run -p wm-ui --example startup_timing -- [index]`), most of it creating the controls.
  The scope chosen at start is saved by the window behind the check too, not before it.
* The index's write lock was held for long stretches with isolation off: the registry mirror
  read whole subtrees inside one write transaction (`HKLM\SOFTWARE`: about 45 s, and over 30 s
  even when nothing had changed, repeated on every change), and scans took the lock straight back
  after each commit. Writes from the window waited 5 s and failed ("database is locked"). The
  mirror now writes only changes in short batches, and long runs give way to waiting writers.
  Measured on a test index while another connection wrote every 20 ms: during the first mirror of
  `HKLM\SOFTWARE` the worst wait fell from 5.5 s (8 writes failed) to 0.5 s; during a mirror with
  nothing changed from 5.5 s (5 failed) to 0.1 s, and that mirror took 23–25 s instead of 32 s;
  during a 60,000-file scan from 3.3 s to 0.2 s.
* The registry monitor started watching a key only after its first mirror, so a change made
  during that mirror was missed until the next one. It now watches first.
* A crash (access violation) when the MSIX package query ran on a thread without COM while
  another thread ended its COM apartment. COM is now kept loaded for the process
  (`CoIncrementMTAUsage`) and initialised before every WinRT call.
* The control pipe could drop its reply when the server disconnected before the client read it.
  The server now waits (up to two seconds) for the client to close first.
* The Status page showed the live monitoring job as "last scan … running"; it now reports the
  last real scan.

## 8.2 Search benchmark

`cargo run --release -p wm-search --example search_bench -- C:\Windows 20`: `C:\Windows`
(262 438 entries) scanned into a fresh temporary index, each query run 20 times, limit 2 000
results, relevance order.

| Query | Results | Median | p95 |
|---|---:|---:|---:|
| `notepad` | 70 | 1.5 ms | 3.7 ms |
| `kernel32.dll` | 22 | 2.9 ms | 4.2 ms |
| `"windows defender"` | 4 | 4.5 ms | 6.0 ms |
| `zzzz-not-there` | 0 | 1.0 ms | 2.5 ms |
| `system32 ext:exe` | 0 | 1.0 ms | 1.6 ms |
| `*.exe` | 2 000 | 50 ms | 66 ms |
| `ext:dll size:>1mb` | 2 000 | 62 ms | 70 ms |
| `regex:^api-ms-win-.*\.dll$` | 484 | 122 ms | 135 ms |
| `a` | 2 000 | 211 ms | 243 ms |
| `modified:>2025-01-01` | 2 000 | 551 ms | 638 ms |

Before the trigram name index (migration 4) the same substring queries took 81–128 ms; the
result counts are identical with and without it. The index costs indexing speed: the same scan
took 31.8 s instead of 19.9 s.

**Against the 50 ms target:** substring and exact-name searches meet it with a wide margin on
262 000 entries. Queries that match a very large share of the index (one letter, broad date or
size filters, `*.exe`) and regular expressions (which must test every name) do not: they sort
every match by relevance before returning the first 2 000. **10 million entries were not
measured**; substring searches use the index and should stay fast, the broad queries above grow
roughly linearly and will be slow at that size. The search runs on its own thread and a newer
query interrupts an older one, so the interface stays responsive while typing.

Idle CPU and memory (targets < 1 % and < 100 MB) and event-to-index latency at scale were not
measured in this release. The monitor tests require each change to reach the index within their
timeouts, and the preview's Status page reported a 4 ms index latency on the small test folder;
neither is a measurement under load.

## 8.3 Security review (summary)

* **No shells or scripts.** No `std::process::Command`; the two process starts use
  `CreateProcessW` with an explicit application name. Registered uninstall commands are parsed
  and refused when they would start an interpreter, a script host, a DLL entry point or anything
  that is not an existing absolute `.exe`; MSI removal uses the Windows Installer API, not
  `msiexec.exe`. `wm-repo-policy` fails the build's tests on prohibited names, script files and
  dependencies (the one list of refused programs lives in that reviewed crate).
* **Elevation.** `requireAdministrator` manifest plus a token check before anything else. Programs
  the user launches run as the signed-in user through the desktop shell unless "Run as
  administrator" is chosen and confirmed. Per-user uninstallers run as the user; a machine
  uninstaller in a user-writable folder is refused.
* **IPC.** The control pipe admits only SYSTEM and Administrators (DACL), rejects remote clients,
  checks that the connected process is elevated, accepts six fixed commands (status, pause, resume, cancel scan, rescan, stop) of at most 64 bytes,
  and exposes no execution or deletion.
* **Removal.** Every target is checked by the path or registry guard when planned and again just
  before it is touched (final path, reparse points, scope, protected Windows and program locations,
  the data directory). Files go to an administrators-only quarantine; registry data is backed up
  before deletion; ownership changes save the previous security descriptor. Critical processes,
  services and programs outside what may be changed are never ended; Windows Manager never closes
  handles in other processes.
* **Sensitive data.** Registry values whose names suggest secrets, binary values and protected
  hives are indexed as names only; their data is not stored or searchable. Activity log entries
  contain paths and outcomes, not file or value contents.

Isolation is off by default (owner's decision, 2026-12-18): with no saved choice, no settings
file and no command-line option the first start uses the whole computer and writes
`isolation = off` to the settings file. `isolation = on` without a folder asks for one (or uses
the folder saved earlier). Unit-tested in `wm-core` (`start_choice`); not yet tried as a real
first start on a clean machine.

## 8.3.1 Interface

Native Win32 only (no browser engine): a navigation pane with icons on the Mica backdrop, page
titles, command bars of owner-drawn icon buttons (primary actions in the accent colour, removals
in red), an on/off switch, the scope badge (click to change the scope) and a theme button
(as Windows, light, dark; saved in settings). Lists show the shell's own icons: file types by
name, programs by their executable or packaged-app entry, registry, scheduled tasks and
activity levels by stock icons. The controls stay real buttons, so keyboard use, focus and
screen readers work as before.

The removal plan has a checkbox per row (one click ticks or clears it) and multi-row selection
(Shift/Ctrl+click, Ctrl+A) for Include, Exclude and the space bar; History restores and retries
several selected items at once. The settings file and the isolation switch are described in the
README.

Several applications can be selected on the Applications page and uninstalled as a queue: one
confirmation lists them (and those left out, such as applications with no supported
uninstaller), the uninstallers run strictly one after another, the status line shows "Uninstalling
2 of 5: …", "Stop after this one" lets the current one finish and starts no more, and a report
lists each outcome. Per-user uninstallers are started as the user and not waited for (as for one
application), so the next one in the queue can start while such an uninstaller is still open.
**The queue was not run against real uninstallers**: that changes the computer, and adding
disposable test registrations to this computer's list of installed programs was not done. The
queue rules (selection order, duplicates, unsupported uninstallers, the question, the report)
and the queue loop (order, progress, stop after the current item) have unit tests with a
stand-in uninstaller; the window check below confirms that with isolation on, Uninstall with
several applications selected starts nothing.

The `preview` example also drives the window like a user and checks the result: a click on a
row's checkbox ticks it; Exclude with both rows selected clears both; the space bar ticks them
again; with isolation on, Uninstall with three applications selected only explains that
uninstallers are off; the isolation switch turned off (answering Yes) shows "whole computer" in the title and
writes `isolation = off` (keeping the folder line) to the settings file; turned on again it returns
to the same folder without asking and writes `isolation = on`. Restoring several history items
at once was not exercised by it (the preview removes nothing). The settings file parser, writer
and scope rules have unit tests (comments kept, mistakes reported with their line, a bad folder
changes nothing).

Verified with the `preview` example (same window code, the same visual-styles manifest without
the elevation request) in the light and dark themes on Windows 11 at 96 DPI; palette contrast
(WCAG ratios for body text, secondary text and filled buttons over several accent colours),
the rounded-shape rasteriser and the toolbar wrapping have unit tests. Not checked: other DPI
settings, Windows 10, screen readers.

## 8.4 Known limitations

* A folder with tens of thousands of entries (`C:\Windows\WinSxS`, `WinSxS\Manifests`) is saved
  in one transaction, so that a stopped scan resumes cleanly; while it is saved (up to about 5 s
  for 25,000 entries) other writes wait, and one may still fail with "database is locked". A
  folder that appears with many files (a copy or unpacked archive) is likewise read from disk
  inside one transaction by the monitor (about 2.5 s for 40,000 files).
* While another writer waits, the first mirror of the registry is slower (79 s instead of 49 s for
  `HKLM\SOFTWARE` with a write every 20 ms, an extreme case); it is unchanged when nothing waits.
* Removal planning does not look at firewall rules, drivers, Explorer's per-user choices
  (`FileExts\…\UserChoice`, `OpenWithList`) or other users' registry hives; on the whole
  computer it reads the current user's and the machine's file associations.
* Shell extensions registered below another application's ProgID (`<ProgID>\shellex\…`) are not
  proposed; those below the shared registrations (`*`, `Directory`, `Folder`, …) are.
* Path terms (`path:` or terms with `\`) are matched case-insensitively even with `case:yes`.
* Folder scope still lists the whole computer's installed applications (reading is allowed);
  removal plans for them show their files as protected unless they are inside the folder.
* Duplicate detection reads file content and can take a long time on large folders (it can be
  cancelled). Hard links are not reported as duplicates.
* Disk analysis reflects the index; after removing items, press Analyse again.
* Deletion advice on the Disk page comes from where a file lives and its extension, not from its
  contents or whether a program still uses it. "Safe to delete" covers temporary and cache folders,
  crash dumps and build caches. A program that keeps important data in a folder called `cache` or
  `temp` would be advised wrongly. Everything below the system Temp folder counts as temporary, so
  analysing a folder inside `%TEMP%` labels all of it safe. "Delete now" asks once and goes to
  quarantine, where it can be restored; "Review cleanup…" reviews item by item.
* Disk deletions run as Advanced-mode removal jobs, so a file in use can be scheduled for
  deletion at restart. That is not restorable. The plan holds only the files and folders picked,
  so the mode changes nothing else.
* After a deletion the deleted rows leave the Disk lists, but the treemap and the sizes stay as
  measured until Analyse runs again.
* The Storage page's saved summary is kept in the index's settings table (one value per folder),
  not in a table of its own, so the running service, built for the same schema, keeps working. It
  shows what was measured then; files changed since are counted after Refresh.
* Closing the window while a deletion or uninstall runs lets it finish in the background (the
  process ends afterwards); operations still queued are dropped.
* The Storage page uses the mouse only: its rows cannot be reached with the keyboard yet. The Disk
  page offers the same lists with full keyboard access.
* The Storage page's "Not measured" row is the drive's used space minus what the index measured.
  It includes protected system folders, the page file, and anything not indexed yet.
* Changing the scope while the service runs takes effect for indexing when the service restarts.
* `windows-manager.ini` is read from the program's folder. If that folder can be written by
  ordinary users (Downloads, Desktop), another program running as you could change the isolation
  choice for the next start. It cannot remove anything by itself (every removal is still reviewed
  and confirmed in the window), but for a lasting install keep the programs in a folder only
  administrators can write, such as `C:\Program Files\Windows Manager`.
* There is no MSI installer in this release: the program is a folder with two executables; the
  service is registered with `windows-manager-svc.exe --install`.
* The interface draws its own buttons, switches and navigation pane. It follows the Windows light
  or dark setting (or a fixed choice from the theme button) but not **high-contrast themes**: in
  high contrast the standard lists and edit boxes follow the system colours, the custom-drawn
  parts keep the normal palette. Mica (title bar and navigation pane) needs Windows 11 22H2 or
  later; elsewhere the pane is a solid colour.