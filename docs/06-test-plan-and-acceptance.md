# 6. Test plan and phase acceptance criteria

## 6.1 Test levels

| Level | Where | Runs on |
|---|---|---|
| Unit | `#[cfg(test)]` in each crate; pure logic (parsers, policies, planners, query syntax) | any developer machine, CI |
| SQLite integration | `crates/database/tests`, temporary files | any machine |
| Windows integration (non-destructive) | `crates/*/tests`, temp directories, test registry keys under `HKCU\Software\WindowsManagerTests\<uuid>` | developer machine, CI |
| Windows integration (elevated / destructive) | `#[ignore]` tests run with `cargo test -- --ignored` **only inside a disposable VM** with the `WM_DESTRUCTIVE_TESTS_VM=1` environment variable set; tests refuse to run without it | Windows 10 22H2 and Windows 11 24H2 x64 VMs |
| End-to-end UI | UI Automation client tests driving `windows-manager.exe` (phase 4 onwards) | VM |
| Benchmarks | `benchmarks/` with documented hardware and fixture generators | reference machine |
| Policy | `crates/repo-policy` | always |

Destructive tests never touch the host's installed applications or real registry data. Test
applications for uninstall tests are built from this repository (a tiny Win32 app and an MSI
built with Windows Installer APIs, no script-based tooling).

Coverage: `cargo llvm-cov` is the measurement tool (it uses the LLVM instrumentation in rustc,
no scripting). The target is 100 % line coverage for safety-critical modules (ownership,
planner, path validation, command parser, sensitive-data policy, privilege guard). FFI paths that
cannot be exercised without a VM are listed in the coverage report with the test that covers them
in the VM suite.

## 6.2 Phase acceptance criteria

### Phase 1 — design and foundation
* [x] Design, schema, monitoring, ownership, threat model and test plan documents exist.
* [x] Workspace builds for `x86_64-pc-windows-msvc` only (`compile_error!` elsewhere), static CRT.
* [x] `windows-manager.exe` embeds a `requireAdministrator` manifest (verified by reading the
      embedded resource in a test), DPI-aware, Common Controls v6.
* [x] Runtime elevation check refuses to initialise when the token is not elevated, with a native
      message box and exit code 740 (`ERROR_ELEVATION_REQUIRED`). *Decision logic unit-tested over
      all token combinations; the end-to-end refusal path (launch with `__COMPAT_LAYER=RunAsInvoker`)
      is still to be automated in the VM suite.*
* [x] Database: migrations apply on an empty file, are idempotent, refuse newer and foreign files,
      roll back on failure; WAL, foreign keys and `quick_check` verified by tests.
* [x] Data directory created with a protected SY+BA DACL (verified by reading the DACL back).
      *Junction, file-in-place and open-DACL cases are refused or repaired. The elevated branch
      (owner reset to Administrators, `AlreadySecure` on second call) has tests that run when the
      suite is elevated; the phase-1 run was unelevated, so that branch is not yet verified.*
* [x] Repository policy tests fail on prohibited invocations and dependencies (verified with
      positive and negative samples).

### Phase 2 — filesystem indexing
* Volumes discovered with mount points and device kind; unsupported volumes recorded with reason.
* Scan of a generated fixture tree (100 k entries, hard links, junction loops, access-denied dirs,
  long paths > 260 chars, case-sensitive directory) produces an index that matches a reference
  walk exactly, with no infinite recursion and recorded `scan_issues`.
* Pause/resume/cancel within 500 ms; kill-and-restart resumes without duplicates.
* Peak scanner memory bounded (documented figure) independent of tree size.
* Benchmarks of `FileIdExtdDirectoryInfo` vs `FSCTL_ENUM_USN_DATA` recorded on HDD/SSD/NVMe.
* *Amended in phase 2:* the host is a console process (`windows-manager-svc --console`); service
  registration and IPC are phase 3 criteria. The `FSCTL_ENUM_USN_DATA` comparison needs an
  elevated run and moves to phase 3 with the USN journal work.

### Phase 3 — monitoring
* Create/delete/modify/rename/move/hard-link fixture operations visible in the index < 1 s (p95).
* Journal wrap, journal recreate, service stop + changes + restart, RDCW overflow and registry
  changes while stopped each lead to a consistent index (compared with a fresh scan).
* Idle CPU < 1 % and memory < 100 MB on the reference machine.

### Phase 4 — search
* Every query form in the brief parses and returns correct results on fixtures.
* p95 < 50 ms for common queries on a 10 M-entry fixture; queries cancel within 100 ms.
* FTS5/trigram decision documented with numbers.

### Phase 5 — application discovery
* Fixtures for ARP (both views, machine and user), MSI, MSIX, shortcuts, portable apps produce the
  expected inventory without wrong merges (same name different version/arch/user stay separate).

### Phase 6 — library and launcher
* Win32, shortcut and packaged-app launches start unelevated by default (token checked in test);
  explicit elevated launch works.

### Phase 7 — privileged management
* Privilege guard enables and restores; Restart Manager reports a fixture lock; critical process
  and service policy tests pass.

### Phase 8 — uninstallation
* Test app: official uninstall verified by state, leftovers reviewed, manual removal with
  quarantine and full restore, locked file → delete-on-restart → verified after VM reboot,
  malicious uninstall string corpus refused.

### Phase 9 — disk analyser
* Sizes reconcile with filesystem totals within documented tolerance; hard links counted once;
  duplicates confirmed by full-content comparison; no automatic deletion.

### Phase 10 — release
* Installer (built in Rust), security review against this threat model, coverage report,
  benchmark report, documentation, acceptance run on both Windows versions.

## 6.3 Phase 1 verification record (2026-12-17)

* Host: Windows 11 Pro 10.0.26300 x64, Rust 1.98.0, MSVC 14.44, test runner **unelevated**
  (split admin token, Medium integrity).
* `cargo test --workspace`: 57 passed, 0 failed (database 26, windows-api 19, ui 5, policy 7).
* `cargo clippy --workspace --all-targets`: no warnings (`undocumented_unsafe_blocks` and the
  `std::process::Command` ban are errors).
* `cargo build --release -p wm-ui`: `windows-manager.exe` 2.0 MB, static CRT, AMD64 PE.
* The unit-test harness of the binary target could not start unelevated (os error 740) because
  it inherited the manifest. This confirmed the embedded `requireAdministrator` request; the
  logic was moved into a library target so tests run without elevation.
* Not yet verified: the application window and startup sequence when launched elevated; the
  elevated branches of the secure-directory and privilege tests.

## 6.4 Phase 2 verification record (2026-12-17)

Same host and toolchain as 6.3; test runner **unelevated**. Benchmarks are in
`docs/07-scanner-benchmarks.md`.

* `cargo test --workspace`: 112 passed, 0 failed, 1 ignored (database 30, windows-api 40,
  indexer 24, service 6, ui 5, policy 7).
* The ignored test, `cargo test --release -p wm-indexer --test scan -- --ignored`: passed. A
  103 600-entry fixture matched the reference walk exactly; scanned in 3.3 s.
* `cargo clippy --workspace --all-targets`: no warnings.
* `cargo build --release -p wm-ui -p wm-service`: `windows-manager.exe` 2.1 MB,
  `windows-manager-svc.exe` 2.3 MB; both embed `requireAdministrator` (manifest tests).

| Criterion | Result |
|---|---|
| Volumes with mount points and device kind; unsupported ones with a reason | Met. `real_volumes_are_recorded…` records this machine's three volumes (two NTFS, one FAT32 EFI partition; all NVMe). FAT and exFAT get root identities through `GetFileInformationByHandle`, since they lack `FileIdInfo` (found by this test) |
| Fixture matches a reference walk; hard links, junction loops, access-denied directories, long paths, case-sensitive directory | Met. `full_scan_matches_the_reference_walk` and four related tests. The case-sensitive directory was created and exercised (`Readme` and `README` both indexed). Junctions are indexed as entries and never followed (a loop to the root and a junction outside the tree). The protected directory is recorded as one `access_denied` issue |
| Rescans apply deletions, renames, replaced files and directories that became files or junctions | Met. Two rescan tests; no orphaned objects or stale directory paths remain |
| Pause/resume/cancel within 500 ms | Met. Pause stops progress (no change across 400 ms after 500 ms); cancel returns in under 500 ms, clears the pending queue and marks the volume `needs_reconcile` |
| Kill-and-restart resumes without duplicates | Met with a simulated stop: an interrupted job, and a job left `running` as after a crash, both resume as the same job and enumerate each of 401 or 201 directories exactly once. A real process kill was not tested, because stopping a process needs a launcher the project's rules exclude from tests |
| Memory bounded independent of tree size | Met: at most `queue_per_job + workers + results_capacity` directories per job (100 by default, measured exactly 100 on the 100 k fixture) |
| Benchmarks on HDD/SSD/NVMe, `FileIdExtdDirectoryInfo` vs `FSCTL_ENUM_USN_DATA` | **Partly met.** `FileIdExtdDirectoryInfo` on NVMe only (no other disk types on this machine). `FSCTL_ENUM_USN_DATA` was not measured (needs elevation) |

Not verified in this phase:

* Anything elevated: running `windows-manager-svc --console scan` against real volumes, the
  `SeBackupPrivilege` path (the tests take the unelevated branch), USN journal positions recorded
  at job start, and the UI's new per-volume rows on screen (they are covered by unit tests only).
* Cloud placeholder directories (skipped and reported as `unsupported`): no cloud provider on the
  test machine, so the path is untested.
* Volumes other than NTFS and FAT32, removable media, and network or offline transitions.
