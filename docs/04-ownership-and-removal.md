# 4. Application ownership model and removal planning

## 4.1 Signals

Each candidate item (file, directory, registry key/value, shortcut, service, task) collects
signals. Signals are typed, stored as evidence, and shown to the user verbatim.

| Signal | Strength | Example |
|---|---|---|
| `InstallerRecord` | definitive | MSI component key path; MSIX package install folder |
| `UnderInstallLocation` | strong | path is inside the registered `InstallLocation`, and that location is not a shared root |
| `ShortcutTarget` | strong | shortcut target resolves into the install location |
| `ServiceImage` | strong | service `ImagePath` executable is inside the install location |
| `RegistryReference` | medium | a value under the app's uninstall key or vendor key references the path |
| `SignatureMatch` | medium | Authenticode signer equals the app's signer, and publisher matches |
| `VersionInfoMatch` | medium | `ProductName`/`CompanyName` in the executable's version resource match the app |
| `VendorPathConvention` | weak | `%ProgramData%\<Publisher>\<Product>`, `%AppData%\<Product>` |
| `NameSimilarity` | weak | folder name resembles the display name |
| `ReferencedByOther` | negative | another installed app, service or shortcut references the item |
| `SharedLocation` | veto | known shared roots: `%SystemRoot%`, `Common Files`, `%ProgramFiles%` itself, `WinSxS`, driver store, user profile roots |
| `UserDocument` | veto (default) | user content folders and documents (Documents, Pictures, …, OneDrive) |
| `Protected` | veto | Windows Resource Protection (`SfcIsFileProtected`), protected registry keys, critical services |

## 4.2 Confidence

1. Any veto → `shared` or `protected`; excluded from plans; never deletable in any mode.
2. Any negative signal → at most `low`.
3. Definitive → `confirmed`.
4. Two independent strong signals, or one strong + one medium → `high`.
5. One strong, or two medium → `medium`.
6. Otherwise `low`. Weak signals alone never exceed `low` (name matching never proves
   ownership).

The calculation is a pure function in `application-ownership`, unit-tested exhaustively over the
signal combinations.

## 4.3 Registry granularity

Registry scanning may cover the entire accessible registry, but removal targets are individual
keys or values that carry `confirmed`/`high` evidence. If a key contains values owned by another
application (or of unknown ownership), only the owned values are targeted and the key is kept.

## 4.4 Plan and execution

A removal plan is persisted in `removal_jobs` / `removal_items` before anything executes:

1. **Plan**: collect candidates, compute confidence, mark default selection
   (`confirmed` and `high` selected, `medium` listed unselected, `low` displayed only).
2. **Review**: the user sees each item with evidence, size, and action
   (`quarantine`, `delete`, `stop`, `disable`, `delete_on_restart`).
3. **Approve**: approval is recorded per item.
4. **Revalidate just before each action**: the path still resolves to the same volume and file
   id, no component is a reparse point that leaves the approved tree, the item is not newly
   referenced, vetoes are re-evaluated.
5. **Back up**: registry keys exported to our own binary format with values and security
   descriptor; files moved to quarantine on the same volume when possible (rename is atomic and
   preserves ACLs and streams), otherwise copied with `BackupRead`-style stream preservation and
   free-space checks.
6. **Act**, report per item, update the index through the service.
7. **Verify**: the item is gone (or scheduled), the application is no longer registered.

## 4.5 Removal modes

Implemented exactly as the brief's matrix; every mode runs the same veto and revalidation
checks. Force mode only adds approval-gated termination of non-critical, application-owned
processes (image inside the confirmed install location, not a critical process, not protected).

## 4.6 Official uninstallers

* `UninstallString` / `QuietUninstallString` are parsed by a strict parser (quoted or unquoted
  executable path, longest existing-file prefix for unquoted paths with spaces, arguments kept
  as an opaque string passed to `CreateProcessW` with an explicit `lpApplicationName`).
* `MsiExec.exe /X{GUID}` and `/I{GUID}` are recognised and executed through
  `MsiConfigureProductExW` instead of launching `msiexec`.
* Refused: shell or script-host executables, script files, executables outside fixed local
  volumes, relative paths, and paths that resolve through a reparse point to a user-writable
  location.
* Success is decided by re-checking the registration and install location, not by exit code.
