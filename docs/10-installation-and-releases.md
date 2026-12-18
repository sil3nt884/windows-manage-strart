# 10. Installation and releases

## 10.1 What setup installs

`windows-manager-setup.exe` is a native program like the others (Rust, no installer framework,
no scripts, no command interpreter, no external tools). Its manifest asks Windows for
administrator rights. Run without options it installs or updates, for everyone on the computer:

| What | Where |
|---|---|
| `windows-manager.exe`, `windows-manager-start.exe`, `windows-manager-svc.exe`, and a copy of setup | `%ProgramFiles%\Windows Manager` |
| The indexing service `WindowsManagerEngine` (LocalSystem, delayed automatic start) | registered with its program in that folder, then started |
| The Start menu starting when anyone signs in | value `WindowsManagerStartMenu` in `HKLM\Software\Microsoft\Windows\CurrentVersion\Run` |
| The "Windows Manager" shortcut | all users' Start menu programs |
| The entry in Settings › Apps (and Programs and Features) | `HKLM\Software\Microsoft\Windows\CurrentVersion\Uninstall\WindowsManager` |

The index and the quarantine stay in `%ProgramData%\WindowsManager`, which setup never touches.

**Updating.** Setup asks the running Windows Manager and Start menu windows to close (each
finishes what it is doing), stops the service, and puts each program in place through a
temporary file and a rename. A program still running cannot be deleted but can be renamed: it is
moved aside (`<name>.old1`) and deleted when Windows restarts. An existing service registration
keeps its settings and only gets the new program path.

**Settings.** `windows-manager.ini` is read beside the programs. When the folder has none, setup
copies it from where the programs ran before: the folder of the service's previous program, or
of the signed-in user's own Start menu sign-in entry (`windows-manager-start.exe --install`). The
per-user sign-in entry and shortcut are then removed; setup's entries for everyone replace them.

**Starting the Start menu.** Setup runs as administrator, and the Start menu must not (everything
it opens would be elevated too), so setup starts it through the desktop's own shell
(`IShellDispatch2::ShellExecute`), which runs it as the signed-in user.

**Removing.** `windows-manager-setup.exe --uninstall` (what Settings › Apps runs) stops and
removes the service, the sign-in entries, the shortcut and the Apps entry, and deletes the files
setup put in the folder (files in use at the next restart). Other files in the folder are left
alone. `--quiet` asks nothing and reports only failures.

## 10.2 Building a release

Setup carries the three programs inside itself when `WM_SETUP_PAYLOAD` names the folder they
were built in. Build them first, then setup (Cargo does not order the two by itself):

```
cargo build --release -p wm-ui -p wm-start -p wm-service
```

then, with `WM_SETUP_PAYLOAD` set in the environment to
`<target folder>\x86_64-pc-windows-msvc\release`:

```
cargo build --release -p wm-setup
```

The release is that folder's `windows-manager-setup.exe`. Built without `WM_SETUP_PAYLOAD`, setup
installs the programs found beside itself instead, and says so if they are missing.

The programs are not code-signed: Windows SmartScreen warns about a downloaded setup ("Windows
protected your PC"; More info, Run anyway).

## 10.3 Verification

`crates/setup/tests/setup.rs` runs every step that does not need an administrator against a
temporary folder and a disposable key under `HKEY_CURRENT_USER\Software\WindowsManagerTests`:
putting the programs in place and replacing them, including a program mapped as a running image
(moved aside, reported for deletion at restart); bringing the settings over once; the sign-in
entry, the Apps entry and the shortcut, and removing them; removing only the files setup put
there. The service steps use `wm_windows_api::service` (`command_line` and `set_command_line`
are tested read-only against Windows' own EventLog service). Installing into Program Files,
HKEY_LOCAL_MACHINE and the service was verified by running the release setup on the development
computer (see `docs/08-status-benchmarks-and-limitations.md`).
