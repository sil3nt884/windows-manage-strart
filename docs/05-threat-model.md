# 5. Security threat model

## 5.1 Assets

* The integrity of the host system (files, registry, services) — the tool can delete things.
* Administrator and SYSTEM execution — the tool holds both.
* The index: a map of every file name, path and many registry values on the machine.
* Quarantine and registry backups (may contain application data).

## 5.2 Trust boundaries and actors

| Actor | Trust | Reaches us through |
|---|---|---|
| Interactive administrator using the UI | trusted for decisions they confirm | UI |
| Standard local users / non-elevated processes | untrusted | named pipe, files they can write (`%AppData%`, `%Temp%`, user-writable dirs), registry they can write (HKCU, some HKLM keys with weak ACLs) |
| Installed software and its installer | untrusted data source | uninstall registry strings, shortcuts, service image paths, task actions, file names, version resources |
| Remote network clients | untrusted | nothing (pipe rejects remote clients, no listening sockets) |

## 5.3 Threats and mitigations (STRIDE)

| # | Threat | Mitigation | Verified by |
|---|---|---|---|
| T1 | Non-admin process connects to the service pipe and requests privileged work (EoP) | Pipe DACL `D:P(A;;GA;;;SY)(A;;GA;;;BA)`, `PIPE_REJECT_REMOTE_CLIENTS`, `FILE_FLAG_FIRST_PIPE_INSTANCE`; server checks the client token is elevated admin via `ImpersonateNamedPipeClient` + `CheckTokenMembership`; closed request set without exec/delete endpoints | IPC security tests (phase 2) |
| T2 | Pipe-name squatting by a malicious server before the service starts | Client verifies the server process id (`GetNamedPipeServerProcessId`) belongs to our service (SCM `QueryServiceStatusEx` pid) before sending | IPC tests |
| T3 | Malicious uninstall string (e.g. `cmd /c del …`, script hosts, `rundll32` with attacker DLL, unquoted path hijack) | Strict parser, executable allow rules, no shell, refuse script hosts and user-writable executables, show the parsed command for review | Parser unit tests with a malicious corpus |
| T4 | Junction / symlink swap between review and delete (TOCTOU) to redirect deletion to `C:\Windows` | Revalidate by file id immediately before acting; open with `FILE_FLAG_OPEN_REPARSE_POINT`; delete via handle (`FILE_DISPOSITION_INFO_EX`) from the opened handle, not the path; never traverse reparse points during deletion | Reparse-point fixture tests |
| T5 | Index or log leaks secrets (registry passwords, tokens) to users or logs (information disclosure) | DB directory DACL SY+BA; sensitive-value policy (§5.4); logs record ids and error codes, never value data or full command lines with arguments | Policy unit tests, DACL test |
| T6 | Tampering with the database to plant removal targets | DB writable only by SY+BA; removal plans are recomputed and revalidated against the live system before acting, the DB is never the only evidence | Revalidation tests |
| T7 | DLL planting next to our binaries | Install to `%ProgramFiles%`; `SetDefaultDllDirectories(LOAD_LIBRARY_SEARCH_SYSTEM32)` at process start; delay-loaded DLLs only from System32 | Startup test |
| T8 | Elevated UI launching user apps elevated (EoP for the app) | Launch through Explorer (unelevated) by default; explicit "Run as administrator" only | Launch tests |
| T9 | Deleting critical system items by mistake | Veto list (WRP via `SfcIsFileProtected`, critical paths, critical services/processes), identical in every mode | Planner unit tests |
| T10 | Terminating protected or critical processes | Exclude PPL, session 0 system processes, `ProcessBreakOnTermination`-critical processes; force mode only for app-owned images | Process-policy tests |
| T11 | Denial of service via event floods (mass file creation) | Bounded queues, coalescing, journal as buffer, reconciliation on overflow | Burst tests |
| T12 | Manifest bypass (`__COMPAT_LAYER=RunAsInvoker`) runs UI unelevated with partial function | Runtime elevation check before any initialisation | Phase 1 test |

## 5.4 Sensitive registry data policy

Never store value data (only name, type, size; `is_protected = 1`) for:

* `HKLM\SECURITY`, `HKLM\SAM` (normally inaccessible anyway), LSA secrets, `HKLM\SYSTEM\…\Control\Lsa`.
* Values of type `REG_BINARY`, `REG_NONE`, resource lists (too large and often opaque/secret).
* Values whose name matches credential patterns (`password`, `pwd`, `secret`, `token`, `key`,
  `credential`, `auth`, `cookie`, `license`, case-insensitive) anywhere.
* Data over 1 KiB (store size and type only).

The policy is a pure function with unit tests; changes require a test change.

## 5.5 Residual risks (accepted, disclosed in the UI)

* Vendor uninstallers run vendor code with administrator rights; we can only show what will run.
* Files locked by kernel components or protected processes may remain until restart or forever.
* Not every removal is reversible (vendor uninstallers, services' side effects).
