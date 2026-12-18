# Windows Manager

Native, elevated Windows 10/11 x64 utility in Rust: instant file and registry search on a
persistent SQLite index kept current in real time, application inventory and launcher, reviewed
uninstallation with quarantine and restore, and disk analysis. No PowerShell, shells, script hosts
or browser engines.

**Status: phases 1–10 implemented; first test release.** It starts isolated to one folder.
Read `docs/08-status-benchmarks-and-limitations.md` before using it on real data: it lists what
was verified, what was not (notably everything that needs elevation), the benchmark results and
the known limitations.

| Document | Contents |
|---|---|
| `docs/01-architecture.md` | process model, GUI choice, crate layout, dependency and native API assessment |
| `docs/02-database-schema.md` | index schema rationale (SQL in `migrations/`) |
| `docs/03-monitoring-and-checkpoints.md` | USN journal, directory and registry change tracking, recovery |
| `docs/04-ownership-and-removal.md` | ownership signals, confidence, removal planning |
| `docs/05-threat-model.md` | assets, threats, mitigations, sensitive-data policy |
| `docs/06-test-plan-and-acceptance.md` | test levels, phase acceptance criteria, verification records |
| `docs/07-scanner-benchmarks.md` | scanner throughput, memory bound, method and conditions |
| `docs/08-status-benchmarks-and-limitations.md` | release status, search benchmarks, security review, limitations |
| `docs/09-start-menu.md` | the Start menu program: layout, how it opens, its search pipe, verification, limitations |
| `docs/10-installation-and-releases.md` | what setup installs, updating and removing, building a release |

## Installing

Download `windows-manager-setup.exe` from the latest GitHub release and run it (Windows asks for
administrator permission). It installs Windows Manager, the Start menu and the indexing service in
`%ProgramFiles%\Windows Manager`: the service starts with Windows, the Start menu when anyone signs
in, and Windows Manager is in the Start menu's programs. Run it again to update; remove it from
Settings › Apps. The index and quarantine in `%ProgramData%\WindowsManager` are kept. The programs
are not code-signed, so SmartScreen warns first. See `docs/10-installation-and-releases.md`.

## Using it

`windows-manager.exe` asks for administrator rights. Isolation is off by default: unless the
settings file or the command line says otherwise, it works on the whole computer. Isolated to a
folder (the switch on the side pane, `isolation = on` in the settings file, or `--scope`):

* indexing, monitoring, search results for files, disk analysis and every file removal stay
  inside that folder;
* registry indexing and removal stay inside `HKEY_CURRENT_USER\Software\WindowsManagerTest`;
* scheduled tasks can be removed only from the Task Scheduler folder `\WindowsManagerTest`;
* vendor uninstallers are disabled; running programs and services are only stopped when their
  program file is inside the folder;
* reading system inventories (installed applications, volumes) is allowed.

Isolation is turned on and off with the **Isolate to a folder** switch on the side pane, or in
`windows-manager.ini` beside the programs (`isolation = on|off`, `folder = <path>`,
`theme = system|light|dark`; read by the window and the service at start, rewritten by the window
when the choice changes). The command line wins over the file: `windows-manager.exe --scope
D:\WMTest`, `--computer` for the whole computer, `--config <file>` for another settings file.

Pages: **Search** (type to search; `ext:`, `type:`, `size:`, `modified:`, `path:`, `name:`,
`regex:`, `app:`, `reg:`, `drive:`, `case:yes`, `-exclude`, `"phrase"`, `*`/`?`), **Applications**
(launch as you or as administrator, open folder, shortcut, properties, favourites, uninstall,
review leftovers, manual removal), **Removal and recovery** (review the plan with evidence and
confidence, modes, execute into quarantine, history, restore, lock resolution), **Storage** (the
drive or isolated folder at a glance, like the Storage page of Windows Settings), **Disk** (treemap,
contents, where to free space, by kind, largest files and folders, extension and application,
empty folders, temporary files and caches, duplicates, reviewed cleanup) and **Status and activity**.

The **Storage** page shows the drive's used and free space, then what the space holds by kind, largest
first, each with a bar. The first five kinds show until you click "Show more categories". On a whole
drive, space the index cannot see (protected system folders, files not indexed yet) is shown as
"Not measured". Click a kind to see its files on the Disk page. Cleanup recommendations, Largest
files and Duplicate files open the matching Disk views. Each measurement's summary is kept in the
index, so the page opens at once with the last one ("Measured …") and measures again only on
Refresh, or when a row needs the full measurement for its Disk list.

On the Disk page, **Where to free space** lists what can usually go: temporary and cache folders,
crash dumps, build caches, setup files and disk images in Downloads, logs. They are labelled
*Safe to delete* or *Probably safe*. **By kind** sorts everything into personal documents,
pictures, videos, music, archives, installers, disk images, temporary files, code and build
output, programs and app data, Windows files and other files. Double-click a kind to list its
files, largest first, each with advice. Where a file lives counts first: Windows, program folders
and application settings are always *Keep*, and your own files are always *Check first*. To delete
from these lists, select rows and choose:

* **Delete now** (or the Delete key): one confirmation, then the rows leave the list at once and
  the files move to quarantine, where Removal › History restores them. Files that are in use are
  offered for deletion at the next restart.
* **Delete at restart…** (or Shift+Delete): Windows deletes them when it next restarts, for files
  that are in use now. This cannot be undone; they do not go to quarantine.
* **Review cleanup…**: builds a removal plan to review item by item first.

The last copy in a group of duplicates is always kept. Sizes on the page are measured again by
Analyse.

The window never waits for the database or for deletion. Writes (activity, settings, favourites),
slow reads (index counts, the service's status) and operations (deleting, restoring,
uninstalling, reading the installed applications) each go through a queue with its own thread
and connection, one at a time in the order they were asked for. When the window closes, the
operation running finishes, queued operations are dropped and queued writes are made.

Indexing runs inside the application while it is open. To keep the index current all the time,
install the service: run `windows-manager-start.exe --install-service` (Windows asks for
administrator permission), or `windows-manager-svc.exe --install` from an administrator prompt.
Both register the service if needed, set it to start with Windows and start it (or restart it,
so it reads changed settings), and the application then uses it. It is a delayed automatic
start: Windows starts it shortly after the services needed to sign in, so it does not slow down
starting the computer; Start menu file search answers once it runs.

## Start menu

`windows-manager-start.exe` is a separate program, run as you (never as administrator), that
opens in place of Windows' Start menu on the Windows key, Ctrl+Esc or the Start button. It looks
like Windows 11's Start and is laid out like Windows XP's: pinned and most-used programs on the
left, "All programs" as a scrolling list with folders that open in place, your folders and system places on the right, Sign out
and Power at the bottom. Typing searches programs and, with the same query language,
Windows Manager's file index (through a read-only pipe that answers files and folders the caller
may see; see `docs/09-start-menu.md`). `--install` starts it at sign-in and puts a "Windows Manager" shortcut in your Start menu
programs when `windows-manager.exe` is beside it; `--uninstall` undoes both.

## Build and test

Requires Rust (stable, `x86_64-pc-windows-msvc`) and the Visual Studio C++ build tools.

```
cargo test --workspace
cargo clippy --workspace --all-targets
cargo build --release -p wm-ui -p wm-start -p wm-service
```

A release setup that carries the programs is built after them, with `WM_SETUP_PAYLOAD` naming
their folder: see `docs/10-installation-and-releases.md`.

The executables are in `target/x86_64-pc-windows-msvc/release/`. Both request administrator
rights through their manifests and refuse to start without them. On first run they create
`%ProgramData%\WindowsManager` (SYSTEM and Administrators only): the index database, and
`Quarantine\` for removed items.

`windows-manager-svc.exe`:

* `--install` / `--uninstall`: registers (if needed), sets to start with Windows (delayed
  automatic start) and starts, or stops and removes, the Windows service;
* `--console run`: runs the indexing engine in the console until Ctrl+C;
* `--console status`: asks the running engine for its status;
* `--console volumes`, `--console scan [--volume C:] [--low-impact]`: as in phase 2.

Tests that need elevation are marked `#[ignore = "requires elevation"]`; run them from an
elevated prompt with `cargo test --workspace -- --ignored`. Benchmarks and previews (read-only on
the given tree; indexes go to the temporary folder):

```
cargo run --release -p wm-indexer --example scan_bench -- "C:\Program Files" 1 2 4 8
cargo run --release -p wm-search --example search_bench -- "C:\Windows" 20
cargo run -p wm-ui --example preview -- <folder for screenshots>
```

`preview` opens the real window without elevation against a temporary index and saves a picture
of each page; it is a development aid and is not shipped.

If the checkout lives in a very deep folder, linker output paths can exceed 260 characters
(`LNK1104`); set `CARGO_TARGET_DIR` to a short path.

## Crates

| Crate | Purpose |
|---|---|
| `wm-database` | SQLite connection policy, migrations, integrity checks |
| `wm-windows-api` | documented Win32/WinRT wrappers: token, privileges, secure directories, known folders, volumes, enumeration, change notifications, USN journal, registry, named pipes, services, shell, Restart Manager, Windows Installer, package manager |
| `wm-core` | scope (folder isolation), path and registry guards, settings and activity log |
| `wm-indexer` | volume inventory, resumable multithreaded scanner, index writer, status summaries |
| `wm-registry` | registry indexing with sensitive-value protection |
| `wm-monitor` | live file (USN journal or directory notifications) and registry monitoring |
| `wm-engine` | scan-then-monitor engine, control and the elevated-only named-pipe protocol |
| `wm-search` | query language and cancellable search over the index |
| `wm-apps` | application discovery (Apps & Features, MSIX, shortcuts, portable), uninstall command vetting, library |
| `wm-removal` | removal planning with evidence, execution with quarantine and backups, lock resolution, history, restore, official uninstallers |
| `wm-disk` | sizes, types, applications, empty folders, temporary files, duplicates, treemap layout |
| `wm-service` | `windows-manager-svc.exe`: Windows service and console host |
| `wm-ui` | `windows-manager.exe`: manifest, elevation gate, native Win32 interface |
| `wm-setup` | `windows-manager-setup.exe`: installs, updates and removes the programs, the Start menu sign-in entry and the service |
| `wm-start` | `windows-manager-start.exe`: the Start menu (unelevated) |
| `wm-repo-policy` | fails `cargo test` on prohibited runtimes, invocations or dependencies |
