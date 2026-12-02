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

- **Two views.** Details, or icons with image thumbnails (PNG, JPEG, GIF, BMP, WebP, ICO, TIFF). Ctrl + mouse wheel resizes the icons and slides between the two.
- **Drag and drop.** Drag files by their icon or name onto a folder, a tab, a breadcrumb or a sidebar entry to move them (hold Ctrl to copy). Files dragged in from other applications are copied into the current folder. On Windows, dragging past the edge of the window continues as a normal system drag, so files can be dropped on the desktop, another explorer, an editor, a browser upload box and so on.
- **Undo.** Ctrl+Z reverses the last rename, move, copy, new folder / file, or delete to the recycle bin (the items are restored). Undoing a copy sends the copies to the recycle bin rather than erasing them. A permanent delete cannot be undone.
- **Remembers how you left it.** Window size and position, sidebar width, view, icon size, column widths, sort order and the hidden-files setting are restored on the next start.

File operations never overwrite: a name clash produces `name (2).ext` instead.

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
| Ctrl+Z | Undo the last file operation |
| Ctrl+A | Select all |
| Ctrl+1 / Ctrl+2 | Details view / icon view |
| Ctrl + mouse wheel | Resize icons |
| Ctrl+H | Show hidden items |
| Alt+Enter | Properties |
| F5 | Refresh |
| Middle-click a folder | Open in a new tab |

## Not there yet

An overwrite / merge prompt, redo, thumbnails for videos and documents, and dragging files out to other applications on Linux (there, drags stay inside the window).

## Tests

`cargo test` covers sorting, matching, path handling, settings, thumbnail decoding, the copy / move / delete engine, recycle-and-restore, and (on Windows) the data handed to other applications during a drag. The UI can be driven by script and checked from screenshots; see the options at the top of `src/main.rs`.
