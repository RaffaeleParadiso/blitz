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

Tabs, back / forward / up with history, breadcrumb address bar (click to type a path), sidebar with known folders, drives and WSL distros (or, inside WSL, the Windows drives), sortable and resizable columns, natural name ordering, multi-selection (click, Ctrl, Shift, drag a box, keyboard), type-to-jump, live filter, recursive search on all cores, copy / cut / paste that interoperates with the system clipboard, rename, new folder / file, delete to the recycle bin or permanently, properties with folder sizes, hidden-file toggle, open terminal here, automatic refresh when the folder changes, light and dark themes following the system.

- **Two views.** Details, or icons with thumbnails. Ctrl + mouse wheel resizes the icons and slides between the two.
- **Thumbnails.** Images (PNG, JPEG, GIF, BMP, WebP, ICO, TIFF) are decoded by Blitz itself. On Windows, videos, album art and documents use whatever the system can preview, and PDFs are rendered with the built-in PDF engine. On Linux, videos and album art need `ffmpeg` and PDFs need `pdftoppm` (poppler-utils); without them those files show an icon.
- **Drag and drop.** Drag files by their icon or name onto a folder, a tab, a breadcrumb or a sidebar entry to move them (hold Ctrl to copy). Files dragged in from other applications are copied into the current folder. Dragging past the edge of the window continues as a normal system drag, so files can be dropped on the desktop, another file manager, an editor, a browser upload box and so on.
- **Name clashes ask first.** When a copy, move or drop meets an existing name you choose: Replace (files are swapped, folders merged), Skip, Keep both (the new item gets a number), or Cancel. Duplicating inside one folder just makes "name - Copy".
- **Undo and redo.** Ctrl+Z / Ctrl+Y cover rename, move, copy, new folder / file, delete to the recycle bin, and replace. The last 50 steps are remembered across restarts. Undo never overwrites: if something else has taken the old name, it stops and says so.
- **Even "delete permanently" can be undone for a while.** Shift+Del skips the recycle bin, but the items (and any file you chose to replace) wait in a private holding folder for 10 minutes or until Blitz closes, whichever comes first; then they are erased. This only works for files on the same drive as your user profile. On other drives a permanent delete is immediate and final, and Blitz says so.
- **Preview pane.** Space (or Alt+P) opens a side pane showing the selected file: a large picture for images, videos and PDFs, the beginning of a text file, or how many items a folder holds.
- **Pinned and recent folders.** Right-click any folder and choose "Pin to sidebar"; the folders you visited last are listed under Recent.
- **Real file icons and "Open with"** (Windows). Each file type shows its own system icon, and the right-click menu offers the system's "Open with" chooser. On Linux the drawn icons are used.
- **Archives.** "Extract here" unpacks zip, tar and tar.gz / tgz files into a new folder; "Compress to zip" packs the selection. Both can be undone.
- **Rename many at once.** Select several items and press F2: type a pattern such as `Trip {n:3}` (`{name}` is the old name, `{n}` a running number), optionally with find and replace, and check the preview before applying. One Ctrl+Z undoes the whole batch.
- **Search inside files.** In the search box, Enter searches subfolders by name and Ctrl+Enter searches the text inside files (binary files and files over 16 MB are skipped).
- **One window.** Opening another folder while Blitz is running adds a tab to the existing window instead of starting a second one (can be switched off).
- **Remembers how you left it.** Window size and position, sidebar width, view, icon size, column widths, sort order, pinned folders and the preview pane are restored on the next start.

## Settings

Press Ctrl+, (or the gear button) for the settings screen: theme, accent colour, row height, interface size, date format, the start folder, hidden files, recycle-bin confirmation, how long a permanent delete stays undoable, and the one-window behaviour. Changes apply immediately.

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
```

Window geometry and the undo history are kept separately in `app.ron` under `%APPDATA%\blitz\data` (Windows) or `~/.local/share/blitz` (Linux). Nothing is stored in the program file itself. `blitz --fresh` starts with default settings and saves nothing.

## Linux notes

Blitz runs as an X11 application whenever an X server is available (that includes XWayland on Wayland desktops, and WSLg), because that is the only way this kind of window can start a file drag to other applications. `blitz --wayland` gives a native Wayland window instead, without drag-out. Under WSLg, drags reach other Linux apps but not Windows apps.

## Keyboard

| Keys | Action |
| --- | --- |
| Enter / double-click | Open |
| Alt+Left, Backspace / Alt+Right / Alt+Up | Back / forward / up |
| Ctrl+L, Alt+D, F4 | Edit the address |
| Ctrl+F, Ctrl+E, F3 | Search box: typing filters, Enter searches subfolders, Esc clears |
| Ctrl+T / Ctrl+W / Ctrl+Tab | New tab / close tab / next tab |
| Ctrl+C / Ctrl+X / Ctrl+V | Copy / cut / paste |
| Ctrl+Shift+C | Copy path |
| F2 | Rename |
| Del / Shift+Del | Recycle / delete permanently |
| Ctrl+Shift+N | New folder |
| Ctrl+Z / Ctrl+Y (or Ctrl+Shift+Z) | Undo / redo the last file operation |
| Ctrl+A | Select all |
| Ctrl+1 / Ctrl+2 | Details view / icon view |
| Ctrl + mouse wheel | Resize icons |
| Ctrl+H | Show hidden items |
| Alt+Enter | Properties |
| F5 | Refresh |
| Middle-click a folder | Open in a new tab |
| Space, Alt+P | Show or hide the preview pane |
| Ctrl+, | Settings |
| Ctrl+Enter in the search box | Search inside files |
| R / S / K in the name-clash dialog | Replace / skip / keep both |

## Roadmap

Done so far from the earlier plan: preview pane, pinned and recent folders, real icons and "Open with" on Windows, one window, zip / tar archives, bulk rename, search inside files, and the settings screen.

Still planned, roughly in this order:

1. **Everyday use.** Make Blitz the default folder handler (optional). Real icons and "Open with" on Linux. Looking inside archives like folders, and 7z / rar.
2. **Power tools.** A split, two-pane view. Size / date / type filters for search. A folder-size column and a disk-usage map.
3. **Bigger operations.** A transfer window with speed, time left and pause; per-file choices on a name clash (compare sizes and dates); verify after copy.
4. **Instant search.** An index of the whole drive, kept current from the file system's change journal, so any file name is found as you type.
5. **Reach.** Network locations (SMB, SFTP), cloud-folder sync status, custom keyboard shortcuts, translations, installers and automatic updates.

Known gaps today: drag-out needs X11 on Linux (native Wayland support depends on the windowing library), documents other than PDF only get a thumbnail on Windows when a preview handler is installed, and held deletes do not work across drives.

## Tests

`cargo test` covers sorting, matching, path handling, the settings file, the undo history file, bulk-rename patterns, archives, text detection for previews, thumbnail decoding, the copy / move / delete engine (clashes, replace and merge, the holding area, undo and redo), recycle-and-restore, and the data handed to other applications during a drag.

The UI can be driven by script and checked from screenshots; see the options at the top of `src/main.rs`. `tools/xfake` is a small helper that performs a real mouse drag between two windows on an X server, used to test drag-out on Linux.
