# Blitz

A very fast file explorer for Windows and Linux / WSL2. One native binary, written in Rust with a GPU-rendered UI (egui).

![Blitz](screenshot.png)

## Build and run

Windows (PowerShell):

```powershell
cargo run --release
```

Linux / WSL2 (needs a C linker, e.g. `sudo apt install build-essential`; under WSL2 it opens through WSLg):

```bash
CARGO_TARGET_DIR=~/.cache/blitz-target cargo run --release
```

Open a specific folder with `blitz <folder>`. Either spelling works on either side: `C:\Users\me` and `/mnt/c/Users/me`.

## Why it is fast

- **The UI thread never touches the disk.** Listing, searching, sizing and file operations run on workers and stream results in.
- **Listing costs no extra system call per file on Windows** (`FindFirstFileExW`, basic info, large fetch). On Linux, `stat` calls are fanned out over all cores when the file system is slow, which makes `/mnt/c` about 7x faster than a plain loop.
- **The list is virtualised and painted by hand.** Only the rows on screen are laid out, so a folder with a million files costs the same per frame as one with ten.
- **Recently visited folders are kept in memory**, so Back and Up repaint instantly while a fresh listing loads behind them.
- **Nothing runs when idle.** The window only repaints on input or when a worker has news.
- Icons are a few vector triangles each: no icon font, no per-file shell lookups.
- **Thumbnails are decoded on worker threads**, newest request first, so whatever just scrolled into view appears first and the list never waits for an image.

Measure the lister on your own machine with `blitz --bench <folder>`.

## Features

Tabs, back / forward / up with history, breadcrumb address bar (click to type a path), sidebar with known folders, drives and WSL distros (or, inside WSL, the Windows drives), sortable and resizable columns, natural name ordering, multi-selection (click, Ctrl, Shift, drag a box, keyboard), type-to-jump, live filter, recursive search on all cores, copy / cut / paste that interoperates with the system clipboard, rename, new folder / file, delete to the recycle bin or permanently, properties with folder sizes, hidden-file toggle, open terminal here (Ctrl+Shift+T, or "Open in terminal" on a folder's right-click menu), automatic refresh when the folder changes, light and dark themes following the system.

- **Two views.** Details, or icons with thumbnails. Ctrl + mouse wheel resizes the icons and slides between the two.
- **Thumbnails.** Images (PNG, JPEG, GIF, BMP, WebP, ICO, TIFF) are decoded by Blitz itself. On Windows, videos, album art and documents use whatever the system can preview, and PDFs are rendered with the built-in PDF engine. On Linux, videos and album art need `ffmpeg` and PDFs need `pdftoppm` (poppler-utils); without them those files show an icon.
- **Drag and drop.** Drag files by their icon or name onto a folder, a tab, a breadcrumb or a sidebar entry to move them (hold Ctrl to copy). Files dragged in from other applications are copied into the current folder. Dragging past the edge of the window continues as a normal system drag, so files can be dropped on the desktop, another file manager, an editor, a browser upload box and so on.
- **Name clashes ask first.** When a copy, move or drop meets an existing name you choose: Replace (files are swapped, folders merged), Skip, Keep both (the new item gets a number), or Cancel. Duplicating inside one folder just makes "name - Copy".
- **Undo and redo.** Ctrl+Z / Ctrl+Y cover rename, move, copy, new folder / file, delete to the recycle bin, and replace. The last 50 steps are remembered across restarts. Undo never overwrites: if something else has taken the old name, it stops and says so.
- **Even "delete permanently" can be undone for a while.** Shift+Del skips the recycle bin, but the items (and any file you chose to replace) wait in a private holding folder for 10 minutes or until Blitz closes, whichever comes first; then they are erased. This only works for files on the same drive as your user profile. On other drives a permanent delete is immediate and final, and Blitz says so.
- **Preview pane.** Space (or Alt+P) opens a side pane showing the selected file: a large picture for images, videos and PDFs, the beginning of a text file, or how many items a folder holds.
- **Pinned and recent folders.** Right-click any folder and choose "Pin to sidebar"; the folders you visited last are listed under Recent.
- **A sidebar you decide.** Right-click any sidebar entry to remove it (Music, a drive, a cloud folder, a recent folder...), and right-click the title of a section to hide the whole section. Pinned folders can be moved up and down. The Sidebar part of the settings switches sections on and off, adds a folder by its path, reorders the pinned ones and brings back whatever was removed.
- **Real file icons and "Open with"** (Windows). Each file type shows its own system icon, and the right-click menu offers the system's "Open with" chooser. For a folder, "Open with" lists File Explorer and the programs that have added themselves to the folder menu of Windows (an editor, Git Bash, a terminal and so on); the list is read when Blitz starts. On Linux the drawn icons are used.
- **Archives open like folders.** Double-click a zip, tar, tar.gz / tgz, 7z or rar file to look inside: open a file straight from it, copy items out (Ctrl+C then paste, drag onto a folder, or F6 to the other pane), or extract just the selection. Archives are read-only: nothing inside can be renamed, deleted or added. "Extract here" still unpacks a whole archive into a new folder and "Compress to zip" packs the selection; both can be undone. 7z is read by Blitz itself (LZMA, LZMA2, BZip2 and PPMd; no passwords). Rar needs a program that can read it: WinRAR or 7-Zip on Windows, `unrar` or `7z` on Linux.
- **Rename many at once.** Select several items and press F2: type a pattern such as `Trip {n:3}` (`{name}` is the old name, `{n}` a running number), optionally with find and replace, and check the preview before applying. One Ctrl+Z undoes the whole batch.
- **Search inside files.** In the search box, Enter searches subfolders by name and Ctrl+Enter searches the text inside files (binary files and files over 16 MB are skipped).
- **Two panes.** F8 splits the window into two folders side by side. Tab switches between them, F6 copies the selection to the other pane and Shift+F6 moves it; dragging between the panes works too.
- **Search filters.** Add filters to any search or filter text: `size:>10mb`, `size:<500kb`, `type:image` (also `video`, `audio`, `doc`, `archive`, `code`, `text`, `app`, `folder`, `file`), `ext:pdf` or `ext:jpg,png`, `modified:today` (also `yesterday`, `week`, `month`, `year`, `>2026-01-31`, `<2026-01-31`). Example: `report type:doc modified:month`.
- **Search the whole computer.** Ctrl+Shift+F turns the search box into a search of every fixed disk by name, with results as you type. The first use reads all file names into memory (about 18 seconds for 4.7 million files on the machine it was developed on); after that a search takes a few milliseconds. The index lives only while Blitz runs, follows changes in the folders you have open, and is read again when it is more than ten minutes old or when you press F5. Network drives, removable drives and, inside WSL, the Windows drives are left out.
- **Folder sizes and a size map.** Ctrl+Shift+S fills the Size column for the folders in the folder you are in, and that choice is remembered for that folder; press it again to switch it off there. Working out a size means reading every subfolder, so nothing is measured until you ask. An option in the settings switches sizes on everywhere instead, and a folder's own choice still wins. Ctrl+3 shows the current folder as a map of tiles sized by what takes the space; double-click a tile to go in.
- **Transfer window.** Longer copies and moves show progress, speed and the time left, and can be paused, resumed or cancelled one by one.
- **Name clashes, file by file.** The clash question lists every clashing name with the size and date of both copies, and each can get its own answer (replace, skip, keep both); the buttons decide for the rest.
- **Network and cloud places.** "Add network place…" in the sidebar takes `\\server\share` or `smb://server/share` (on Linux the address is mounted through the desktop with `gio`, and `sftp://` addresses work the same way). There is no built-in SFTP client on Windows. Folders of OneDrive, Dropbox, Google Drive, iCloud Drive, Nextcloud, pCloud and MEGA are listed under Cloud when present; on Windows, files that are online-only carry a small cloud badge and are never downloaded just to draw a thumbnail.
- **Your own shortcuts.** Every command's keys can be changed in the settings screen (Change, Add, Clear, or restore the defaults).
- **One window.** Opening another folder while Blitz is running adds a tab to the existing window instead of starting a second one (can be switched off).
- **Remembers how you left it.** Window size and position, sidebar width, view, icon size, column widths, sort order, pinned folders and the preview pane are restored on the next start.

## Settings

Press Ctrl+, (or the gear button) for the settings screen: theme, accent colour, row height, interface size, date format, the start folder, folder sizes, hidden files, recycle-bin confirmation, how long a permanent delete stays undoable, the one-window behaviour, what the sidebar shows, and the keyboard shortcuts. Changes apply immediately.

Everything is stored in one plain-text file that you can also edit by hand (then use "Reload from file" in the settings screen, or restart):

| System | Settings file |
| --- | --- |
| Windows | `%APPDATA%\blitz\settings.conf` |
| Linux | `~/.config/blitz/settings.conf` |

```
theme = dark
# a named colour, or any colour as #rrggbb
accent = teal
row_height = compact
interface_size = 110
date_format = day_first
# home, last, or a folder
start_in = D:\Projects
pin = D:\Projects\website
# folder sizes everywhere, and folders with their own choice
folder_sizes = off
sizes_on = D:\Projects
sizes_off = C:\Windows
two_panes = on
network = \\nas\media
# sidebar: a section switched off, and an entry taken out of it
sidebar_hide_section = recent
sidebar_remove = C:\Users\me\Music
# only shortcuts that differ from the defaults are written
key.new_tab = Ctrl+T, Ctrl+Shift+U
```

Window geometry and the undo history are kept separately in `app.ron` under `%APPDATA%\blitz\data` (Windows) or `~/.local/share/blitz` (Linux). Nothing is stored in the program file itself. `blitz --fresh` starts with default settings and saves nothing.

### Everything in one folder

Put the program file in a folder of its own together with a file named `settings.conf` (an empty one will do) and Blitz keeps everything it saves in that folder instead of the places above:

```
Blitz\
  blitz.exe
  settings.conf      your settings
  data\app.ron       window size and position, undo history
  data\held\         permanently deleted items while they can still be undone
```

The folder can be moved or copied as a whole, to another disk or a USB stick. Without a `settings.conf` beside the program, the usual locations are used. Only short-lived working files (a file opened straight from an archive, for example) still go to the system's temporary folder.

`packaging/portable/assemble.ps1` puts such a folder together, or updates one, without touching the settings in it: the Windows program, the Linux program in a `linux` subfolder with its own settings, the install scripts and a README for whoever receives the folder. See `packaging/README.md`.

## Installing

`packaging/` holds per-user install and uninstall scripts for Windows (PowerShell, plus an Inno Setup script for a regular `setup.exe`) and Linux (shell script and menu entry); see `packaging/README.md`. They copy the one program file and add a menu entry, without administrator rights. There are no automatic updates.

## Linux notes

Blitz runs as an X11 application whenever an X server is available (that includes XWayland on Wayland desktops, and WSLg), because that is the only way this kind of window can start a file drag to other applications. `blitz --wayland` gives a native Wayland window instead, without drag-out. Under WSLg, drags reach other Linux apps but not Windows apps.

## Keyboard

These are the defaults; all but the clipboard keys can be changed in the settings.

| Keys | Action |
| --- | --- |
| Enter / double-click | Open |
| Alt+Left, Backspace / Alt+Right / Alt+Up | Back / forward / up |
| Ctrl+L, Alt+D, F4 | Edit the address |
| Ctrl+F, Ctrl+E, F3 | Search box: typing filters, Enter searches subfolders, Esc clears |
| Ctrl+Shift+F | Search the whole computer |
| Ctrl+T / Ctrl+W / Ctrl+Tab | New tab / close tab / next tab |
| Ctrl+C / Ctrl+X / Ctrl+V | Copy / cut / paste |
| Ctrl+Shift+C | Copy path |
| F2 | Rename |
| Del / Shift+Del | Recycle / delete permanently |
| Ctrl+Shift+N | New folder |
| Ctrl+Z / Ctrl+Y (or Ctrl+Shift+Z) | Undo / redo the last file operation |
| Ctrl+A | Select all |
| Ctrl+1 / Ctrl+2 / Ctrl+3 | Details view / icon view / size map |
| Ctrl+Shift+S | Folder sizes on or off for the current folder (remembered per folder) |
| F8 / Tab | Two panes on or off / switch pane |
| F6 / Shift+F6 | Copy / move the selection to the other pane |
| Ctrl + mouse wheel | Resize icons |
| Ctrl+H | Show hidden items |
| Alt+Enter | Properties |
| Ctrl+Shift+T | Open a terminal in the current folder |
| F5 | Refresh |
| Middle-click a folder | Open in a new tab |
| Space, Alt+P | Show or hide the preview pane |
| Ctrl+, | Settings |
| Ctrl+Enter in the search box | Search inside files |
| R / S / K in the name-clash dialog | Replace / skip / keep both |

## Roadmap

Everything from the earlier plan is in, except the parts listed here.

Not built:

- **Default folder handler.** `packaging/windows/install.ps1` offers it as an opt-in switch; Blitz itself does not change what opens folders.
- **Real icons and "Open with" on Linux.**
- **Changing archives in place**, password-protected archives, and creating anything but zip.
- **A saved index.** The whole-computer index is rebuilt in memory on first use instead of being stored and kept current from the file system's change journal, so the first search after starting Blitz waits for the scan.
- **A built-in SFTP client**, and sync status for cloud folders on Linux.
- **Verify after copy**, and automatic updates.
- **Translations.** The interface is English only.

Known gaps today: drag-out needs X11 on Linux (native Wayland support depends on the windowing library), documents other than PDF only get a thumbnail on Windows when a preview handler is installed, held deletes do not work across drives, a rar archive is unpacked as a whole each time something is taken out of it, and searching inside an archive only filters the folder on screen.

## Tests

`cargo test` covers sorting, matching, search filters, path handling, the settings file, keyboard shortcuts, the undo history file, bulk-rename patterns, archives (zip, tar, 7z, rar, including names that try to escape the target folder), listings inside archives, the whole-computer index, folder sizes, text detection for previews, thumbnail decoding, the copy / move / delete engine (clashes, replace and merge, the holding area, undo and redo), recycle-and-restore, and the data handed to other applications during a drag.

The UI can be driven by script and checked from screenshots; see the options at the top of `src/main.rs`. `tools/xfake` is a small helper that performs a real mouse drag between two windows on an X server, used to test drag-out on Linux.
