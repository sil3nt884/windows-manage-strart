# Windows Manager: first test run (isolated to one folder)

These three programs are an unsigned test build. Windows may show a SmartScreen warning
("Windows protected your PC"); choose More info, then Run anyway, only if you trust this build.

## 1. Make a test folder

Create an empty folder, for example `C:\WMTest`, and copy some files into it: a few documents,
two copies of the same file (to see duplicate detection), and if you like a small portable
program in its own subfolder (`C:\WMTest\Tools\SomeTool\sometool.exe`) to try leftover review
and removal. Do not point it at a folder whose contents you cannot lose: removal moves items to
quarantine, from where they can be restored, but this is a first test release.

## 2. Start it isolated

Isolation is **off by default**: a first start with no settings works on the whole computer.
To test safely, isolate it first: start it, turn on the **Isolate to a folder** switch at the
bottom of the side pane and pick `C:\WMTest`; or put `isolation = on` and `folder = C:\WMTest`
in `windows-manager.ini`; or, from a terminal:

    windows-manager.exe --scope C:\WMTest

The folder must already exist. While isolated:

* indexing, monitoring, file search results, disk analysis and every file removal stay inside the
  folder;
* registry indexing and removal stay inside `HKEY_CURRENT_USER\Software\WindowsManagerTest`
  (created for you; put test keys there if you want to try registry search or removal);
* scheduled tasks can be removed only from the Task Scheduler folder `\WindowsManagerTest`
  (create a task there, running a program inside the folder, to try task removal and restore);
* vendor uninstallers are disabled;
* the Applications page still lists this computer's installed applications (reading is allowed),
  but removal plans for them can only touch items inside the folder.

The window title, the side pane and the Status page show the scope.

## Turning isolation on and off

* **In the window:** the **Isolate to a folder** switch at the bottom of the side pane. Turning it
  off asks first, then works on the whole computer; turning it on goes back to the folder used
  last (or asks for one). Clicking the scope badge below it picks a different folder.
* **In the settings file** `windows-manager.ini`, beside `windows-manager.exe` (created at first
  start; edit it with Notepad while the program is closed):

      # on, or off for the whole computer
      isolation = on
      # the folder to isolate to; kept while isolation is off
      folder = C:\WMTest
      # system, light or dark
      theme = system

  Comments go on their own lines, starting with `#`.

  The file wins over the choice saved by the window; the command line (`--scope`, `--computer`)
  wins over the file. The window rewrites the file when you change isolation or the theme, so
  the next start agrees with what you chose last. A mistake in the file (say `isolation = maybe`)
  stops the start with a message naming the line, rather than guessing. The service reads the
  same file (beside `windows-manager-svc.exe`) when it starts. `--config <file>` uses another file.

## 3. Things to try

1. **Search**: type part of a file name. Try `ext:txt`, `size:>1mb`, `modified:today`, `"two words"`,
   `-exclude`, `regex:^report.*`. Create, rename or delete a file in Explorer and search again:
   the index follows within about a second.
2. **Storage**: the page measures the folder when first opened. Click a kind, "Cleanup
   recommendations", "Largest files" or "Duplicate files" to open that list on the Disk page.
   **Disk**: Analyse, click treemap tiles (double-click to go in), use the view list (where to free
   space, by kind, largest files, empty folders, duplicates…). In "By kind", double-click a kind to
   see its files; Up goes back. "Review cleanup…" builds a removal plan; nothing is removed
   until you confirm on the Removal page. "Delete now" (Delete key) moves the selected rows to
   quarantine after one confirmation; restore them from Removal › History. "Delete at
   restart…" (Shift+Delete) is for files in use and cannot be undone. Close and reopen Windows
   Manager: Storage shows the last measurement at once ("Measured …").
3. **Applications**: launch something; filter; for a portable program inside the folder, "Review
   leftovers" or "Manual removal" shows the plan with evidence and confidence. With isolation off,
   select several applications (Shift or Ctrl+click) and press Uninstall: one question lists them
   all, then their uninstallers run one after another (each may show its own window). While they
   run the button reads "Stop after this one"; a report at the end says what happened to each.
   This really uninstalls them: try it only with programs you mean to remove.
4. **Removal and recovery**: tick or clear items with one click on their checkbox. For several
   at once, select rows (Shift or Ctrl+click, Ctrl+A for all) and press Include or Exclude, or the
   space bar. Then "Remove ticked…", then Restore from the history (several items can be selected
   there too). Hold a file open (e.g. in an editor) and remove it to see lock diagnosis and the retry
   options.
5. **Status and activity**: index state, pause/resume/rescan, recent activity.
6. **Look**: the theme button at the bottom of the side pane switches between as-Windows, light
   and dark.

## 4. Where its data lives, and resetting

`%ProgramData%\WindowsManager` (administrators only): the index (`index.sqlite3`), settings including
the saved scope, and `Quarantine\` with removed items. To start over, close the program and delete
that folder (anything still in quarantine is then gone for good). Delete
`HKEY_CURRENT_USER\Software\WindowsManagerTest` to remove the test registry key.

## 5. Optional: the background service

Not needed for testing: indexing runs inside the application while it is open. To keep the index
current all the time, run:

    windows-manager-start.exe --install-service

Windows asks for administrator permission. From an administrator prompt,
`windows-manager-svc.exe --install` does the same. Either way the service is registered if
needed and started. It does not start by itself after a restart: run the command again, or start
"Windows Manager indexing engine" in Services. `windows-manager-svc.exe --uninstall` removes it. The service reads the scope (and `windows-manager.ini`) when it starts, so restart it
after changing the scope.

## 6. The Start menu (`windows-manager-start.exe`)

A separate program that opens in place of Windows' Start menu. Start it by double-clicking it
(normally, **not** as administrator: it refuses to run elevated). Nothing changes until it runs,
and it is not set to start at sign-in unless you ask for that.

1. **Open it**: tap the Windows key, press Ctrl+Esc, or click the Start button. Check that only
   this menu opens, not Windows' own as well, and that Win+E, Win+R and other Windows-key
   shortcuts still work.
2. **Search**: type straight away. Programs match by name; files and folders come from Windows
   Manager's index with the same syntax (`ext:txt`, `size:>1mb`…). File results need
   `windows-manager.exe` open (or the service installed); the menu says so otherwise.
3. **Browse**: "All programs" shows every program in a list that scrolls with the mouse wheel,
   the scroll bar or Page Up/Down; click a folder to open it in place, Back to return. Right-click
   a program to pin, unpin, move up, open its folder or run it as administrator; right-click a
   folder (Documents, This PC, a folder in All programs or in search results) for Windows' own
   menu.
4. **Close it**: Esc, or click elsewhere. To stop the program and get Windows' own Start menu
   back, run `windows-manager-start.exe --exit` (Win+R, or a terminal), or end it in Task Manager.
5. **Start at sign-in** (optional): `windows-manager-start.exe --install`. This also adds a
   "Windows Manager" shortcut to your Start menu programs. `--uninstall` undoes both.

Pins and counts are kept in `%LOCALAPPDATA%\WindowsManager\start-menu.txt`. Not yet tried with a
real keyboard: the Windows-key and Start-button take-over, and whether Windows' own menu stays
closed; please report what happens. Power ▸ Restart and Shut down really do that.

## 7. What has not been tested yet

All automated tests run without administrator rights. Elevated paths (running the real
`windows-manager.exe`, the change journal, the service, the pipe round trip with an elevated
client) are implemented but were not run before this release. See `LIMITATIONS.md` for the full
list, benchmark results and known limitations. Please report anything that misbehaves, together
with the Status page's activity list.
