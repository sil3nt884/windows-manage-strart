# 1. Technical design

Status: accepted for phase 1. Later phases may amend this document; every change to a
decision recorded here must say what evidence (benchmark, API finding) caused it.

## 1.1 Goals and constraints (summary of the brief)

* Native Windows 10/11 x64 only, target `x86_64-pc-windows-msvc`, Rust only.
* Elevated management UI (`requireAdministrator`), administrative background service.
* One persistent SQLite index shared by search, application inventory, removal and disk analysis.
* No PowerShell, `cmd.exe`, script hosts, browser engines or command-line utilities, anywhere,
  including tests and build steps. Enforced by `crates/repo-policy` (see §1.8).

## 1.2 Process model

```
 ┌──────────────────────────────┐        named pipe (SY+BA only,          ┌──────────────────────────────┐
 │ windows-manager.exe (UI)     │        remote clients rejected,         │ windows-manager-svc.exe       │
 │ elevated, user session       │◄──────────────────────────────────────►│ LocalSystem service, session 0│
 │                              │  typed, versioned requests only         │                               │
 │ • read-only SQLite connection│                                         │ • scanner (bounded queue)     │
 │   (search, browsing, disk)   │                                         │ • USN / RDCW / registry watch │
 │ • removal engine (interactive│                                         │ • application discovery       │
 │   vendor uninstallers, lock  │                                         │ • the single SQLite writer    │
 │   resolution, confirmation)  │                                         │ • checkpoints, maintenance    │
 │ • launcher (de-elevated)     │                                         │                               │
 └──────────────────────────────┘                                         └──────────────────────────────┘
                     │ read (WAL readers)                  write (one connection, batched txns) │
                     └──────────────────────────► index.sqlite3 ◄────────────────────────────────┘
                                         %ProgramData%\WindowsManager (DACL: SYSTEM + Administrators)
```

Decisions and reasons:

1. **The service owns every write to the index.** One writer thread with a bounded channel
   serialises all transactions (scanner batches, monitor deltas, discovery results, results of
   removals reported by the UI). This removes `SQLITE_BUSY` contention and makes ordering of
   journal checkpoints and the data they cover a single-thread property.
2. **The UI reads the database directly** through a read-only WAL connection. Search latency
   (target < 50 ms) must not include an IPC round trip per keystroke, and the UI is already an
   elevated administrator, which the database DACL admits.
3. **Destructive operations execute in the elevated UI process, not the service.** Vendor
   uninstallers must run on the interactive desktop (session 0 cannot show UI), the user is
   present to confirm, and the service then needs **no** delete/execute endpoint at all. The
   UI reports what it did to the service, which applies the index changes.
4. **The service exposes a closed set of IPC requests**: status, start/pause/resume/cancel scan,
   request reconciliation of a volume or registry subtree, apply removal result (validated
   against a persisted `removal_jobs` row), subscribe to status events. There is no request that
   takes a command line or an arbitrary path to delete.
5. **Development mode.** The service binary also runs as a console process (`--console`) so it
   can be debugged without installing a service; it applies the same IPC restrictions.

Phase 1 shipped the UI binary and the shared libraries. **Amended in phase 2:** phase 2 adds
`windows-manager-svc.exe` in console mode only (`--console volumes`, `--console scan`), which
hosts the scanner and is the index writer while it runs. Registration with the Service Control
Manager, the service main loop and the IPC pipe move to **phase 3**, where the monitor makes a
long-running process necessary and the pipe's ACL and request validation can be built and tested
together. Until then the UI still opens the database read-write at startup (it runs migrations
and `quick_check`, and writes nothing else); SQLite's WAL locking keeps this safe while the
console host scans. This interim state ends in phase 3, when the UI switches to read-only
connections and requests scans over IPC.

## 1.3 Native GUI selection

| Option | Native, no browser engine | Fit for 10M-row virtual lists | Accessibility (UI Automation) | Footprint / deps | Verdict |
|---|---|---|---|---|---|
| **Win32 + Common Controls v6 via `windows` crate** | Yes | `LVS_OWNERDATA` virtual ListView is purpose-built | Built in for standard controls | None beyond OS | **Selected** |
| WinUI 3 / Windows App SDK | Yes (XAML) | Good | Good | Needs Windows App SDK runtime, Rust projection immature | Rejected |
| Slint | Yes (own renderer) | Possible | Partial | Moderate; licence terms to manage | Rejected |
| egui / iced | Yes (GPU/own renderer) | Needs custom virtualisation | Limited | Moderate | Rejected |
| native-windows-gui | Yes | Yes | Yes | Unmaintained | Rejected |

Win32 is the most "genuinely native" option, has the lowest idle cost (no render loop), and its
virtual ListView needs only the visible rows, which matches "avoid loading the complete index into
memory". Custom surfaces (treemap, charts) will be drawn with Direct2D/DirectWrite. The UI is
per-monitor-DPI-aware v2 and uses the system theme. The cost is more code for layout; that is
contained in `crates/ui` behind small widget wrappers.

## 1.4 Workspace layout (as of phase 2, grows per phase)

```
windows-manager/
  Cargo.toml              workspace, shared lint and profile settings
  .cargo/config.toml      pins x86_64-pc-windows-msvc, static CRT
  clippy.toml             disallows std::process::Command and friends
  migrations/             versioned SQL migrations, embedded at compile time
  crates/
    database/             connection setup, migrations, integrity checks
    windows-api/          narrow, documented unsafe wrappers (token, privileges, secure dirs,
                          known folders, verbatim paths and file ids, volumes, directory enumeration)
    indexer/              volume inventory, resumable multithreaded scanner, index location, status
    service/              windows-manager-svc.exe: console scan host (service mode in phase 3)
    ui/                   windows-manager.exe: manifest, elevation gate, native window
    repo-policy/          tests that fail the build on prohibited runtimes or invocations
  docs/
```

Crates suggested by the brief are created in the phase that first needs them. Closely related
modules are merged where the boundary would only add ceremony; the current plan:

| Brief's crate | Lives in |
|---|---|
| core | **deferred (phase 2 amendment):** the shared types so far (`FileIdentity`, `DeviceKind`, `ScanTarget`, job states) have one owner each in `windows-api` or `indexer`; a `core` crate is created when the monitor or IPC needs types shared by crates that must not depend on each other |
| windows-api, privilege-manager, security-descriptors | `windows-api` (modules `token`, `privilege`, `security`); split if it grows past ~5k lines |
| filesystem, indexer | `indexer` (phase 2) |
| filesystem-monitor | `monitor` (phase 3, also hosts registry watches) |
| process-manager, service-manager, lock-manager | `system-control` (phase 7) |
| application-discovery, application-ownership | separate crates (phase 5): ownership logic must be testable without discovery I/O |

## 1.5 Concurrency model

* Scanner (as built in phase 2; see `docs/07-scanner-benchmarks.md`): the durable work queue is
  the `scan_pending_directories` table. One writer thread owns the read-write connection, refills
  a bounded `crossbeam-channel` of directories per job (newest first, so the walk is roughly
  depth-first and the pending set stays small) and never blocks on workers (`try_send`). Workers
  enumerate one directory each and send the result through a bounded results channel; a full
  channel blocks them (backpressure). Each directory's children, its removal from the pending
  table and the job counters commit in the same transaction, so an interrupted scan resumes
  exactly where it stopped. Volumes on one physical disk are scanned one after another; different
  disks in parallel. Worker counts per device kind: HDD and removable 2, SSD and unknown 4,
  NVMe 8 (enumeration scales with workers; indexing is bounded by the writer).
* Monitor: one thread per volume reading the USN journal with `FSCTL_READ_USN_JOURNAL`
  (blocking wait mode), plus one thread for registry watches; both feed a coalescing stage.
* Writer: single thread, owns the only read-write connection, commits one transaction per batch
  and records journal checkpoints in the same transaction as the changes they cover. After each
  commit it gives way to a writer that is waiting for the lock (docs/02, *Write turns*).
* Registry mirror: reads the registry outside any write transaction and writes only keys that
  changed, in batches of at most 50 ms; a mirror where nothing changed takes no write lock.
* UI: one message-loop thread; queries run on a worker thread with a cancellation token
  (`sqlite3_interrupt` via `rusqlite::InterruptHandle`); results are posted back with
  `PostMessageW`.

## 1.6 Dependency assessment

Policy: few dependencies, no transitive dependency that spawns processes or bundles a script
engine, versions locked in `Cargo.lock`, reviewed at each phase.

| Crate | Version (locked) | Why | Risk notes |
|---|---|---|---|
| `windows` | 0.101 | Official Microsoft projection for Win32, COM, WinRT | Large; only required features are enabled |
| `rusqlite` (`bundled`) | 0.44 | SQLite with a known version compiled in (FTS5 enabled, WAL) | C compile via MSVC `cl.exe`; no system SQLite dependency |
| `thiserror` | 2 | Error types | proc-macro only |
| `tempfile` (dev) | 3 | Isolated fixtures in tests | dev-only |
| `crossbeam-channel` | 0.5 | Bounded MPMC channels with timeouts for the scanner (phase 2) | pure Rust, no unsafe I/O |

Planned (added in their phase, after review): `serde` +
`bincode`/`postcard` (IPC framing), `sha2` or `blake3` (duplicate detection), `criterion`
(benchmarks, dev-only).

## 1.7 Native API assessment

Each row records the API, what it gives, and the limitation that shapes the design. Items marked
**verify** must be proven by a Windows integration test in the named phase before the design
relies on them.

| Capability | API | Limitations that matter |
|---|---|---|
| Elevation check | `GetTokenInformation(TokenElevation, TokenElevationType, TokenIntegrityLevel)` | A filtered admin token reports `TokenElevationTypeLimited`; the manifest can be bypassed with `__COMPAT_LAYER=RunAsInvoker`, so the runtime check is mandatory |
| Privileges | `AdjustTokenPrivileges`, `LookupPrivilegeValueW` | Succeeds with `ERROR_NOT_ALL_ASSIGNED` when the privilege is not held; must check `GetLastError` |
| Secure storage | `ConvertStringSecurityDescriptorToSecurityDescriptorW`, `CreateDirectoryW` with `SECURITY_ATTRIBUTES` | Must use a protected DACL (`P`) so inherited ACEs from `%ProgramData%` (which grants Users read) do not apply |
| Volume discovery | `FindFirstVolumeW`, `GetVolumePathNamesForVolumeNameW`, `GetVolumeInformationW`, `IOCTL_STORAGE_QUERY_PROPERTY` (seek penalty, bus type) | Seek-penalty query needs a handle to the physical device; may be denied on some controllers → device kind `unknown`, default to SSD settings |
| Directory enumeration | `NtQueryDirectoryFile` or `GetFileInformationByHandleEx(FileIdExtdDirectoryInfo)` | `FileIdExtdDirectoryInfo` gives 128-bit file id + attributes + sizes in one call (no per-file open); FAT/exFAT lack stable file ids |
| NTFS fast enumeration | `FSCTL_ENUM_USN_DATA` on the volume handle | Requires admin and an NTFS/ReFS volume with a journal; gives names + parent ids only (no sizes) → still needs a metadata pass. **verify** benefit in phase 2 benchmark |
| Change journal | `FSCTL_QUERY_USN_JOURNAL`, `FSCTL_READ_USN_JOURNAL` | Journal can wrap (`ERROR_JOURNAL_ENTRY_DELETED`) or be deleted/recreated (journal id changes) → reconciliation (see monitoring doc) |
| Non-NTFS volumes | `ReadDirectoryChangesW` | Buffer overflow returns zero bytes → full reconcile of that subtree; not durable across restarts |
| Registry enumeration | `RegOpenKeyExW` with `KEY_WOW64_64KEY` / `KEY_WOW64_32KEY`, `RegEnumKeyExW`, `RegEnumValueW`, `RegQueryInfoKeyW` | Only the `SOFTWARE` subtree (and a few others) is redirected; shared keys must not be indexed twice. Per-user hives exist only for loaded profiles under `HKU` |
| Registry watch | `RegNotifyChangeKeyValue` (`REG_NOTIFY_THREAD_AGNOSTIC`) | Says *that* something changed under a key, not what; one-shot, must be re-armed; not durable |
| Processes | `CreateToolhelp32Snapshot`, `OpenProcess`, `QueryFullProcessImageNameW`, `TerminateProcess` | Protected processes deny access; critical processes must be excluded by policy, not just by failure |
| Services | `OpenSCManagerW`, `EnumServicesStatusExW`, `QueryServiceConfigW`, `ControlService` | Service image paths are unquoted strings; parse with the same validated parser as uninstall commands |
| Locks | Restart Manager `RmStartSession`, `RmRegisterResources`, `RmGetList`, `RmShutdown` | Reports applications/services, not handles; cannot identify kernel or protected holders |
| Delayed delete | `MoveFileExW(MOVEFILE_DELAY_UNTIL_REBOOT)` | Admin only; stored in `PendingFileRenameOperations`; must verify after reboot |
| Ownership / ACLs | `GetNamedSecurityInfoW`, `SetNamedSecurityInfoW`, `ConvertSecurityDescriptorToStringSecurityDescriptorW` | Take-ownership requires `SeTakeOwnershipPrivilege`; the previous SDDL is stored as recovery metadata first |
| MSI | `MsiEnumProductsExW`, `MsiGetProductInfoExW`, `MsiConfigureProductExW` | `MsiConfigureProductEx` runs the uninstall in-process via the Windows Installer service; UI level set by `MsiSetInternalUI` |
| MSIX | WinRT `Windows.Management.Deployment.PackageManager` (`FindPackagesForUserWithPackageTypes`, `RemovePackageAsync`) | Enumerating all users' packages requires admin; removing for other users has extra restrictions. **verify** in phase 5 |
| Launch de-elevated | `IShellWindows` → desktop `IShellView` → `IShellDispatch2::ShellExecute` (Explorer launches it) | Runs in the interactive user's unelevated context; Explorer must be running, otherwise report it instead of launching elevated |
| Launch packaged app | `IApplicationActivationManager::ActivateApplication` | Activation from an elevated process may be refused; route through the Explorer path above with `shell:AppsFolder\<AUMID>`. **verify** in phase 6 |
| Shortcuts | `IShellLinkW` + `IPersistFile` | Advertised (MSI) shortcuts resolve through `MsiGetShortcutTargetW` |
| Scheduled tasks | Task Scheduler 2.0 COM (`ITaskService`) | Task actions are command lines; parsed, never executed |
| Disk space | `GetDiskFreeSpaceExW`, `GetCompressedFileSizeW`, `FILE_STANDARD_INFO.AllocationSize` | Allocation for very small (MFT-resident) files reports 0; hard links share allocation |

## 1.8 Enforcement of the scripting prohibition

* `crates/repo-policy` runs with `cargo test --workspace` and fails if any Rust, TOML, SQL or
  manifest file in the workspace references PowerShell, `cmd.exe`, script hosts, batch or
  script files, `std::process::Command`, or a denylisted crate appears in `Cargo.lock`.
* `clippy.toml` disallows `std::process::Command::new` (Rust's `Command` routes `.bat`/`.cmd`
  targets through `cmd.exe`). Processes are created only through a single audited
  `CreateProcessW` wrapper (phase 6) that refuses script-host and shell images.
* Registered uninstall commands are parsed into (executable, arguments). If the executable is a
  shell or script host, or a script file, the uninstaller is marked unsupported with a reason and
  a reviewed manual plan is offered instead.
