<p align="center">
  <img src="packaging/blitz.svg" width="88" height="88" alt="Blitz logo: a folder with a lightning bolt">
</p>

<h1 align="center">Blitz</h1>

<p align="center">
  <strong>A fast, native file explorer for Windows and Linux.</strong><br>
  One program file, written in Rust. The interface never waits for the disk.
</p>

<p align="center">
  <img alt="Platforms: Windows, Linux, WSL2" src="https://img.shields.io/badge/platforms-Windows%20%7C%20Linux%20%7C%20WSL2-2f6fed?style=flat-square">
  <img alt="Written in Rust" src="https://img.shields.io/badge/written%20in-Rust-d99a1e?style=flat-square">
  <a href="LICENSE"><img alt="License: MIT" src="https://img.shields.io/badge/license-MIT-3fa66b?style=flat-square"></a>
  <a href="https://github.com/RaffaeleParadiso/blitz/releases/latest"><img alt="Latest release" src="https://img.shields.io/github/v/release/RaffaeleParadiso/blitz?style=flat-square&color=8250df&label=release"></a>
</p>

<p align="center">
  <a href="#download">Download</a> &nbsp;·&nbsp;
  <a href="#a-look-around">Screenshots</a> &nbsp;·&nbsp;
  <a href="#getting-started">Getting started</a> &nbsp;·&nbsp;
  <a href="#features">Features</a> &nbsp;·&nbsp;
  <a href="#keyboard-shortcuts">Shortcuts</a> &nbsp;·&nbsp;
  <a href="#configuration">Configuration</a> &nbsp;·&nbsp;
  <a href="#limitations-and-roadmap">Roadmap</a>
</p>

<p align="center">
  <img src="docs/screenshots/hero.png" width="920" alt="Blitz showing a folder of pictures as thumbnails, with three tabs and the preview pane open">
</p>

## Why Blitz

Blitz is built around one rule: the interface never waits for the disk. Listing, searching, measuring and file operations run on worker threads and stream their results in, so the window stays responsive in folders with a million entries and on slow or remote file systems. The interface is built on [egui](https://github.com/emilk/egui) and drawn by the graphics card where there is one; a computer without one draws it on the processor.

| | |
| --- | --- |
| **Fast at any size** | A folder with a million files costs the same per frame as one with ten. Nothing runs when the window is idle. |
| **Tabs and two panes** | Tabs, a breadcrumb address bar, a configurable sidebar, and two panes side by side for copying and moving between folders. |
| **Undo for file operations** | Copy, move, rename and delete with undo and redo, including a grace period for permanent deletes. |
| **Search that keeps up** | By name, by content, with filters such as `type:image size:>10mb`, and across every fixed disk as you type. |
| **Preview without opening** | Pictures, text and PDF documents in a pane beside the list, with page navigation and search inside the file. |
| **Archives as folders** | Zip, tar, 7z and rar open like folders, with passwords where the archive asks for one; zip archives can be changed in place. |
| **Servers and OneDrive** | Folders on other computers over SFTP, signed in to by the system's own `ssh`. Optionally, OneDrive as a place on Windows and on Linux, without a sync program. |
| **Yours to carry** | Every setting in one plain-text file, and a self-contained mode that keeps everything in one folder. |

## A look around

<table>
  <tr>
    <td width="50%" valign="top">
      <img src="docs/screenshots/two-panes.png" alt="Two panes side by side, with three files selected in the left one">
      <br><strong>Two panes.</strong> F8 splits the window; F6 copies the selection to the other side and Shift+F6 moves it.
    </td>
    <td width="50%" valign="top">
      <img src="docs/screenshots/search.png" alt="Search results for type:image size:&gt;500kb, with the folder of each result">
      <br><strong>Search with filters.</strong> Type, size, extension and date narrow a search through all subfolders, on all cores.
    </td>
  </tr>
  <tr>
    <td width="50%" valign="top">
      <img src="docs/screenshots/pdf-preview.png" alt="The preview pane showing a page of a PDF document and the pages that contain a searched word">
      <br><strong>Preview pane.</strong> A PDF page by page, with a search that lists the pages holding the text.
    </td>
    <td width="50%" valign="top">
      <img src="docs/screenshots/size-map.png" alt="The size map: a folder drawn as tiles sized by what takes the space">
      <br><strong>Size map.</strong> Ctrl+3 draws the folder as tiles sized by what takes the space.
    </td>
  </tr>
  <tr>
    <td width="50%" valign="top">
      <img src="docs/screenshots/archive.png" alt="The inside of a zip archive, browsed like a folder">
      <br><strong>Archives as folders.</strong> The address bar walks straight into a zip, tar, 7z or rar file.
    </td>
    <td width="50%" valign="top">
      <img src="docs/screenshots/batch-rename.png" alt="The dialog for renaming sixteen files at once, with a preview of the new names">
      <br><strong>Rename many at once.</strong> A pattern, optional find and replace, and a preview before anything changes.
    </td>
  </tr>
  <tr>
    <td width="50%" valign="top">
      <img src="docs/screenshots/light-theme.png" alt="The light theme with a teal accent, previewing a source file">
      <br><strong>Light and dark.</strong> The theme follows the system, with a selectable accent colour.
    </td>
    <td width="50%" valign="top">
      <img src="docs/screenshots/linux.png" alt="Blitz on Linux, showing the same folder of pictures">
      <br><strong>The same on Linux.</strong> Here under WSL2, with the Windows drives in the sidebar.
    </td>
  </tr>
</table>

The pictures in these screenshots are drawn by a script, and the files are made up.

## Contents

- [Platform support](#platform-support)
- [Getting started](#getting-started)
- [Features](#features)
- [Keyboard shortcuts](#keyboard-shortcuts)
- [Configuration](#configuration)
- [Portable use and installation](#portable-use-and-installation)
- [Performance](#performance)
- [Platform notes](#platform-notes)
- [Project layout](#project-layout)
- [Testing](#testing)
- [Limitations and roadmap](#limitations-and-roadmap)
- [Contributing](#contributing)
- [License](#license)

## Platform support

| Platform | Status |
| --- | --- |
| Windows 10 and 11 | Supported |
| Linux (X11, XWayland, native Wayland) | Supported |
| WSL2 (through WSLg) | Supported |
| macOS | Not supported |

The interface is in English. No graphics card is needed: a computer without one, or without a working graphics driver, draws the window on the processor (see [Graphics](#graphics)).

## Getting started

### Download

The [latest release](https://github.com/RaffaeleParadiso/blitz/releases/latest) has a package for each system. Each holds the program, an optional installer for the current user and a short README. Nothing has to be installed to start it.

| System | Package | Start it |
| --- | --- | --- |
| Windows 10 and 11, 64-bit | `blitz-<version>-windows-x64.zip` | Unpack, then double-click `blitz.exe` |
| Linux, 64-bit Intel / AMD | `blitz-<version>-linux-x64.tar.gz` | Unpack, then run `./blitz` |

- The Windows program is not signed, so the first start may show "Windows protected your PC": choose "More info", then "Run anyway".
- The Linux program needs glibc 2.39 or newer, which means Ubuntu 24.04, Debian 13, Fedora 40 or anything more recent. On an older system, build it from source.
- `SHA256SUMS.txt` beside the packages holds their checksums, and each package carries the licences of the libraries built into the program.

### Requirements

Building from source takes a few minutes and one command. It needs:

- A recent stable Rust toolchain (edition 2024).
- A C compiler, for the cryptography under HTTPS (OneDrive). On Windows that is the Visual Studio build tools the Rust toolchain already asks for; on Linux, together with the linker, for example `sudo apt install build-essential`.

Optional programs on Linux, used when present:

| Program | Used for |
| --- | --- |
| `pdftoppm` (poppler-utils) | PDF thumbnails and previews |
| `ffmpeg` | Video and album-art thumbnails |
| `unrar` or `7z` | Reading rar archives |
| `gio` | Mounting `smb://` network places |
| `ssh` (openssh-client) | Folders on a server (`sftp://`) |
| `secret-tool` (libsecret-tools) | Keeping the OneDrive sign-in in the desktop's keyring |

On Windows, rar archives need WinRAR or 7-Zip, and `sftp://` folders need the OpenSSH Client, an optional feature of Windows that is usually installed already; everything else is built in or provided by the system.

### Build and run

Windows (PowerShell):

```powershell
cargo run --release
```

Linux and WSL2:

```bash
cargo run --release
```

When the source tree lives on a Windows drive and is built from WSL2, keep the build output on the Linux side:

```bash
CARGO_TARGET_DIR=~/.cache/blitz-target cargo run --release
```

The finished program is `target/release/blitz.exe` on Windows and `target/release/blitz` on Linux.

### Command line

```
blitz [FOLDER]
```

| Option | Effect |
| --- | --- |
| `FOLDER` | Open this folder. Windows and WSL spellings are both accepted on either side (`C:\Users\me`, `/mnt/c/Users/me`). A folder on a server is given as `sftp://user@server/folder`, one on OneDrive as `onedrive://folder`. |
| `--dark`, `--light` | Force a theme instead of following the system. |
| `--fresh` | Start with default settings and save nothing. |
| `--at X,Y`, `--size W,H` | Window position and size, in points. |
| `--wayland` | Linux: use a native Wayland window (see [Platform notes](#platform-notes)). |
| `--software` | Draw on the processor and leave the graphics card alone (see [Graphics](#graphics)). |
| `--bench FOLDER` | Time the directory lister on a folder and exit. |

## Features

### Navigation

- Tabs; opening a folder while Blitz is running adds a tab to the existing window (can be switched off).
- Back, forward and up with history; a breadcrumb address bar that turns into a path field on click.
- Two panes side by side (F8). Tab switches pane, F6 copies the selection to the other pane and Shift+F6 moves it.
- Type-to-jump, a live filter, natural name ordering, sortable and resizable columns.
- Automatic refresh when the folder changes on disk.
- Open a terminal in the current folder (Ctrl+Shift+T) or in any folder from its context menu.

### Views

- **Details** and **icons with thumbnails**. Ctrl + mouse wheel resizes the icons and slides between the two views.
- **Thumbnails.** PNG, JPEG, GIF, BMP, WebP, ICO and TIFF are decoded by Blitz. On Windows, videos, album art and documents use what the system can preview, and PDFs are rendered with the system PDF engine. On Linux, videos and album art need `ffmpeg` and PDFs need `pdftoppm`; without them those files show an icon.
- **Size map** (Ctrl+3). The current folder as tiles sized by what takes the space; double-click a tile to go in.
- **Folder sizes.** Ctrl+Shift+S fills the Size column for the folders in the current folder and remembers that choice per folder. A setting switches sizes on everywhere; a folder's own choice still wins.
- Light and dark themes that follow the system, with a selectable accent colour.

### File operations

- Copy, cut and paste that interoperate with the system clipboard; rename; new folder and new file; delete to the recycle bin or permanently; properties.
- **Drag and drop.** Drag items onto a folder, a tab, a breadcrumb or a sidebar entry to move them (hold Ctrl to copy). Items dragged in from other applications are copied into the current folder, and a drag that leaves the window continues as a normal system drag.
- **Name clashes ask first.** The dialog lists every clashing name with the size and date of both copies. Each can be replaced, skipped or kept beside the other, one by one or all at once.
- **Undo and redo** (Ctrl+Z, Ctrl+Y) for rename, move, copy, new items, recycling and replacing. The last 50 steps survive a restart. Undo never overwrites: if the old name has been taken, it stops and says so.
- **Permanent deletes can be undone for a while.** Items deleted with Shift+Del wait in a private holding folder for 10 minutes, or until Blitz closes, before they are erased. This applies to files on the same drive as the user profile; elsewhere a permanent delete is immediate, and Blitz says so.
- **Rename many at once.** Select several items and press F2: a pattern such as `Trip {n:3}` (`{name}` is the old name, `{n}` a running number), optional find and replace, and a preview before applying. One undo reverts the whole batch.
- **Transfer window.** Longer copies and moves show progress, speed and time left, and can be paused, resumed or cancelled individually.
- **Verification after copy** (off by default; Settings, Copying). Every copied file is read back and compared with its original, byte for byte, which roughly doubles the time a copy takes. On Windows the copy is read from the disk itself, past the system's file cache. A copy that differs is removed and reported. A move to another drive is checked the same way before the original is removed, and the original stays if anything could not be copied.

### Search

- **Filter as you type** in the search box; Enter searches subfolders by name, on all cores.
- **Search inside files** with Ctrl+Enter. Binary files and files over 16 MB are skipped.
- **Filters** in any search: `size:>10mb`, `size:<500kb`, `type:image` (also `video`, `audio`, `doc`, `archive`, `code`, `text`, `app`, `folder`, `file`), `ext:pdf` or `ext:jpg,png`, `modified:today` (also `yesterday`, `week`, `month`, `year`, `>2026-01-31`, `<2026-01-31`). Example: `report type:doc modified:month`.
- **Search the whole computer** with Ctrl+Shift+F: every fixed disk, by name, with results as you type. The first use reads all file names into memory; later searches take a few milliseconds. The index follows changes in open folders and is rebuilt when it is more than ten minutes old or on F5. It is also saved when a scan completes, so the first search after the next start answers at once from the saved list while the disks are read again in the background. The saved file holds names only, never contents, takes roughly 40 bytes per file, and can be switched off under Settings, Searching, which also deletes it. Network drives, removable drives and, inside WSL, the Windows drives are left out.

### Preview pane

Space or Alt+P opens a pane beside the list that shows the selected file without opening it. The pane can be dragged as wide as the window allows and keeps the width it was given.

- **Pictures and videos**: a large picture or frame.
- **PDF documents**: one page at a time, as wide as the pane.
  - Previous and next page with the arrow buttons, with Left and Right in the details view, or by scrolling past the end of a page.
  - Jump to a page by typing its number in the page box.
  - Search the text of the document. Blitz lists the pages that contain the text and shows an excerpt; Enter goes to the next of those pages and Shift+Enter to the previous one. The text is read in the background, so a search can start before a long document has been read to the end.
- **Text files**: the beginning of the file (the first 48 KB), with search. Matches are highlighted, and Enter and Shift+Enter move between them.
- **Folders**: how many items they hold.

Scanned documents hold pictures of pages rather than text and cannot be searched; password-protected documents cannot be read.

### Archives

- Zip, tar, tar.gz / tgz, 7z and rar files open like folders: open a file straight from the archive, copy items out, or extract only the selection.
- "Extract here" unpacks a whole archive into a new folder, and "Compress to" packs the selection into a zip, tar.gz or 7z archive. Both can be undone. Files packed into a zip keep their dates.
- **Passwords.** A zip or 7z archive that is protected asks for its password when it is opened or unpacked, and says so when the password is wrong. The password is kept in memory until Blitz closes and is stored nowhere. Both kinds of zip protection (AES and the older ZipCrypto) and 7z archives with hidden file names are handled.
- **Zip archives can be changed in place.** Inside a zip, paste or drop files to add them (always as a copy; a taken name gets a number), rename an item with F2, delete with Del, and create a folder with Ctrl+Shift+N. The archive is never edited directly: a new one is written beside it and takes its place only when it is complete, so an error or a cancel leaves the original untouched. Entries that stay are carried over byte for byte, without being unpacked. Files added to a protected zip are protected with the same password. These changes cannot be undone with Ctrl+Z, and deleting always asks first.
- Tar, 7z and rar archives are read-only.
- 7z is read and written by Blitz itself (LZMA, LZMA2, BZip2 and PPMd). Rar needs an external program, as listed under [Requirements](#requirements).

### Sidebar

- Known folders, drives, WSL distributions (or, inside WSL, the Windows drives), cloud folders, pinned folders, recent folders and network places.
- Pin any folder from its context menu; pinned folders can be reordered.
- Every entry can be removed and every section hidden from its context menu. The Sidebar part of the settings switches sections on and off, adds a folder by path and restores whatever was removed.

### Network and cloud

- "Add network place" accepts `\\server\share` or `smb://server/share`. On Linux an `smb://` address is mounted through the desktop with `gio`.
- **Folders on a server over SFTP.** Type `sftp://user@server/folder` in the address bar or in "Add network place" to open a folder on any computer that can be reached with `ssh`; without a folder, the home folder opens. Such a folder is browsed like a local one. Files and folders are copied to and from it by paste, drag and drop or the other pane, and can be renamed, deleted, moved within the server and created there. Opening a file fetches it to a temporary folder first.
  - **Signing in is left to `ssh`.** Blitz starts the system's `ssh` program and speaks the SFTP file protocol through it, so the keys, the agent, `~/.ssh/config` (aliases, ports, jump hosts) and the list of known servers are the ones a terminal uses. When `ssh` needs a password, the passphrase of a key or a decision about a server it has not seen before, the question appears in a dialog in `ssh`'s own words, and the answer goes to `ssh` only. Blitz stores no passwords and no keys. A server whose identity has changed is refused, as in a terminal.
  - **Nothing is overwritten.** A name that is taken gets a number, as in `report (2).pdf`, and a copy that is cancelled or fails removes the unfinished file. Dates are kept in both directions, and access bits where both sides have them.
  - **Nothing on a server can be undone**, so deleting always asks first. A link is deleted as a link; what it points to is never followed. Links inside a copied folder are left out and reported.
  - Programs and scripts are not run straight from a server: copy them to this computer first.
  - The `ssh` program found on the `PATH` is used; the environment variable `BLITZ_SSH` names another one.
- **OneDrive, on Windows and Linux alike (optional).** It is set up under "OneDrive (optional)" in the settings, and until then nothing in Blitz mentions it or asks for it: whoever does not use OneDrive never meets it. Once set up, it is a place in the sidebar under Network, and `onedrive://` can be typed in the address bar. Your OneDrive then opens as a place of its own, read straight from Microsoft's service: it is browsed like a folder, files open with their usual programs, and files and folders are copied to and from it by paste, drag and drop or the other pane, renamed, moved within OneDrive, deleted, and new folders made. This is not a sync program: nothing is mirrored to this computer and nothing runs in the background. It is the way to reach OneDrive on Linux, where Microsoft offers no program of its own, and on Windows it works beside the synced OneDrive folder.
  - **Signing in happens in your browser**, on Microsoft's own page; Blitz never sees the password. Microsoft asks whether Blitz may read and change your files, and that is all the permission it gets (`Files.ReadWrite`, plus staying signed in). Personal accounts and work or school accounts both work, as far as the organisation allows.
  - **An application ID is needed once.** Microsoft wants to know which program is asking, and Blitz has no registration of its own yet. Until it has, register one yourself: sign in at entra.microsoft.com, go to Entra ID, App registrations, New registration; under Supported account types choose "Any Entra ID Tenant + Personal Microsoft accounts" and register; under Authentication add the platform "Mobile and desktop applications" with the redirect URI `http://localhost`; then copy the "Application (client) ID" from the Overview page into the OneDrive dialog. Microsoft asks for an Azure account with a directory to register in, which is free to create; the labels are Microsoft's and change from time to time. No permissions need to be added to the registration: Blitz asks for them when you sign in. Should Microsoft answer that the application has to present a secret, set "Allow public client flows" to Yes under Authentication. The ID is not a secret; it is kept in the settings file as `onedrive_app`.
  - **The sign-in is never written to the settings file.** On Windows it is kept in a file beside the settings that Windows locks to your user account (DPAPI). On Linux it goes into the desktop's keyring through `secret-tool`; without a keyring it is kept in `~/.config/blitz/onedrive.key`, readable by you alone. "Sign out" in the OneDrive dialog makes this computer forget it. Access can also be taken back at any time in the Microsoft account, under the apps that were given access.
  - **Nothing is overwritten.** A name that is taken gets a number, a file appears on OneDrive only once it has arrived completely, and a rename onto an existing name is refused. Large files are sent in pieces, and a connection that breaks is picked up where it stopped, in both directions. Dates are kept in both directions.
  - **Deleting moves to OneDrive's own recycle bin**, always after a question. Blitz cannot undo it, but onedrive.com can restore from there for a while.
- Folders of OneDrive, Dropbox, Google Drive, iCloud Drive, Nextcloud, pCloud and MEGA that a sync program keeps on this computer are listed under Cloud when present. On Windows, online-only files carry a cloud badge and are never downloaded just to draw a thumbnail or a preview.
- **Sync status on Linux.** In a folder that Dropbox, Nextcloud, ownCloud or MEGA keeps in sync, every file and folder carries a small mark: green for up to date, blue while it is being sent or fetched, red when it could not be synced, grey when it is left out of syncing or syncing is paused, and a cloud for a Nextcloud or ownCloud file that is kept online only. With one item selected, the status bar says the same in words. The marks come from the sync program itself, which Blitz asks on the socket that program opens for file managers; it must be running, and the marks follow it within a few seconds. Nothing is asked when none of these programs is running, and only for the rows on screen.

### System integration

- **File icons.** Each file type shows the icon the system has for it: the shell's icons on Windows, the icons of the desktop's icon theme on Linux (the theme set in GNOME, GTK or KDE, then the themes it builds on). Where the system has none, Blitz draws its own. This can be switched off in the settings.
- **Open with.** On Windows, "Open with" opens the system chooser for files; for folders it lists File Explorer and the programs registered in the Windows folder menu (an editor, a terminal and so on). On Linux it lists the installed programs that say they open that kind of file or folder, the preferred one first, including programs installed as Flatpaks or snaps.

### Session

Window size and position, sidebar width, view, icon size, column widths, sort order, pinned folders and the preview pane are restored on the next start.

## Keyboard shortcuts

These are the defaults. All but the clipboard keys can be changed in the settings.

| Keys | Action |
| --- | --- |
| Enter, double-click | Open |
| Alt+Left, Backspace / Alt+Right / Alt+Up | Back / forward / up |
| Ctrl+L, Alt+D, F4 | Edit the address |
| Ctrl+F, Ctrl+E, F3 | Search box: typing filters, Enter searches subfolders, Esc clears |
| Ctrl+Enter in the search box | Search inside files |
| Ctrl+Shift+F | Search the whole computer |
| Ctrl+T / Ctrl+W / Ctrl+Tab | New tab / close tab / next tab |
| Middle-click a folder | Open in a new tab |
| Ctrl+C / Ctrl+X / Ctrl+V | Copy / cut / paste |
| Ctrl+Shift+C | Copy path |
| F2 | Rename |
| Del / Shift+Del | Recycle / delete permanently |
| Ctrl+Shift+N | New folder |
| Ctrl+Z / Ctrl+Y, Ctrl+Shift+Z | Undo / redo the last file operation |
| Ctrl+A | Select all |
| Ctrl+1 / Ctrl+2 / Ctrl+3 | Details view / icon view / size map |
| Ctrl + mouse wheel | Resize icons |
| Ctrl+Shift+S | Folder sizes on or off for the current folder |
| F8 / Tab | Two panes on or off / switch pane |
| F6 / Shift+F6 | Copy / move the selection to the other pane |
| Ctrl+H | Show hidden items |
| Alt+Enter | Properties |
| Ctrl+Shift+T | Open a terminal in the current folder |
| F5 | Refresh |
| Space, Alt+P | Show or hide the preview pane |
| Left / Right (details view, PDF in the preview pane) | Previous / next page |
| Enter / Shift+Enter in the preview search box | Next / previous match |
| Ctrl+, | Settings |
| R / S / K in the name-clash dialog | Replace / skip / keep both |

## Configuration

Ctrl+, or the gear button opens the settings screen: theme, accent colour, row height, interface size, date format, file icons, start folder, folder sizes, hidden files, recycle-bin confirmation, how long a permanent delete stays undoable, verification after copy, the saved search index, the one-window behaviour, the sidebar, and the keyboard shortcuts. Changes apply immediately.

<p align="center">
  <img src="docs/screenshots/settings.png" width="760" alt="The settings screen">
</p>

All settings are stored in one plain-text file, which can also be edited by hand. Use "Reload from file" in the settings screen, or restart, to apply manual edits.

| System | Settings file |
| --- | --- |
| Windows | `%APPDATA%\blitz\settings.conf` |
| Linux | `~/.config/blitz/settings.conf` |

<details>
<summary>An example settings file</summary>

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
# read every copied file back and compare it with the original
verify_copies = on
# keep the list of file names for whole-computer search between runs
keep_index = on
network = \\nas\media
# sidebar: a section switched off, and an entry taken out of it
sidebar_hide_section = recent
sidebar_remove = C:\Users\me\Music
# only shortcuts that differ from the defaults are written
key.new_tab = Ctrl+T, Ctrl+Shift+U
```

</details>

Window geometry and the undo history are kept separately in `app.ron`, under `%APPDATA%\blitz\data` on Windows and `~/.local/share/blitz` on Linux. The saved search index is `index.bin`, under `%LOCALAPPDATA%\blitz` on Windows and `~/.cache/blitz` on Linux. Nothing is written into the program file.

## Portable use and installation

### Self-contained folder

When a file named `settings.conf` (an empty one is enough) lies beside the program, Blitz keeps everything it saves in that folder instead of the locations above:

```
Blitz\
  blitz.exe
  settings.conf      settings
  data\app.ron       window geometry and undo history
  index.bin          saved search index
  data\held\         permanently deleted items while they can still be undone
```

The folder can be moved or copied as a whole, to another disk or a USB stick. Only short-lived working files, such as a file opened straight from an archive, still go to the system's temporary folder.

`packaging/portable/assemble.ps1` creates or updates such a folder without touching the settings in it. The result holds the Windows program, the Linux program in a `linux` subfolder with its own settings, the install scripts and a README for whoever receives the folder.

### Installers

`packaging/` holds per-user install and uninstall scripts for Windows (PowerShell, and an Inno Setup script for a conventional `setup.exe`) and for Linux (a shell script and a desktop entry). They copy the program file and add a menu entry, and need no administrator rights. There are no automatic updates. See [packaging/README.md](packaging/README.md).

## Performance

- **The interface thread never touches the disk.** Listing, searching, measuring and file operations run on workers and stream results in.
- **Listing costs no extra system call per file on Windows** (`FindFirstFileExW` with basic information and large fetches). On Linux, `stat` calls are spread over all cores when the file system is slow, which makes `/mnt/c` about seven times faster than a plain loop.
- **The list is virtualised and painted directly.** Only the rows on screen are laid out, so a folder with a million files costs the same per frame as one with ten.
- **Recently visited folders are kept in memory**, so Back and Up repaint at once while a fresh listing loads behind them.
- **Nothing runs when idle.** The window repaints only on input or when a worker has news.
- **Icons cost nothing per file.** The built-in icons are vector shapes, and a system icon is fetched once per file type on a worker thread, never per file in the list.
- **Thumbnails and previews are decoded on worker threads**, newest request first, so whatever just scrolled into view appears first.

`blitz --bench <folder>` measures the lister on your own machine.

## Platform notes

### Graphics

The window is drawn by the graphics card through OpenGL, which any graphics chip of the last fifteen years can do. Where OpenGL does not start, Blitz tries the next way by itself, so that it opens on any computer:

| Order | Windows | Linux |
| --- | --- | --- |
| 1 | OpenGL | OpenGL |
| 2 | Direct3D 12: with a graphics card if there is one, otherwise on the processor (WARP, part of Windows 10 and 11) | Vulkan or OpenGL ES: with a graphics card if there is one, otherwise on the processor (Mesa's lavapipe or llvmpipe) |
| 3 | | A second start with the graphics card left out: Mesa's OpenGL on the processor |

- **Typical cases:** a Windows PC without a graphics driver (a fresh installation, a virtual machine, some remote desktop sessions) offers only the OpenGL of 1997 and is drawn through Direct3D 12. A Linux desktop without a graphics card already gets OpenGL on the processor from Mesa at the first step; the later steps are for a graphics driver that is installed but broken.
- **`blitz --software`** skips the graphics card on purpose, for a driver that starts but draws wrongly.
- **Settings** names what is drawing the window, at the end of the list under Graphics.
- **When nothing works**, a message box says so and lists what each way answered; this needs a system with neither a working OpenGL nor Direct3D 12 or Vulkan.

A failed step costs a fraction of a second at the start and nothing afterwards.

### Linux

Blitz runs as an X11 application whenever an X server is available, which includes XWayland on Wayland desktops and WSLg. X11 is what allows a file drag to continue into other applications. `blitz --wayland` gives a native Wayland window instead, without drag-out. Under WSLg, drags reach other Linux applications but not Windows applications.

File types, icons and programs come from the freedesktop.org files every desktop shares (`mime/globs2`, icon themes, `.desktop` entries, `mimeapps.list`). Programs that need a terminal are not offered under "Open with".

### Windows

Blitz does not change which program opens folders; `packaging/windows/install.ps1` offers that as an opt-in switch.

## Project layout

<details>
<summary>Where things are in the source tree</summary>

| Path | Contents |
| --- | --- |
| `src/main.rs` | Entry point, command line, scripted self-test options |
| `src/draw.rs` | Opening the window: OpenGL, and the other ways of drawing when it does not start |
| `src/app.rs` | Application state, actions and keyboard handling |
| `src/view.rs` | Everything drawn on screen |
| `src/tab.rs`, `src/loader.rs`, `src/fsx.rs` | Tabs, directory listing, entries and formatting |
| `src/ops.rs`, `src/history.rs`, `src/rename.rs` | File operations, undo history, batch rename |
| `src/index.rs`, `src/dirsize.rs` | Whole-computer index and folder sizes |
| `src/preview.rs`, `src/thumbs.rs` | Preview pane content and thumbnails |
| `src/archive.rs`, `src/arcview.rs`, `src/zipedit.rs` | Reading, writing and changing archives, and browsing inside them |
| `src/cloud.rs` | Sync status of cloud folders on Linux, asked from the Dropbox, Nextcloud, ownCloud and MEGA programs |
| `src/remote.rs` | Folders on a server: the SFTP protocol over the system's `ssh`, and the copy and delete work there and on OneDrive |
| `src/onedrive.rs` | OneDrive as a place: signing in through the browser, keeping the sign-in, and Microsoft Graph's file service |
| `src/settings.rs`, `src/keys.rs` | Settings file and keyboard shortcuts |
| `src/platform.rs`, `src/xdg.rs`, `src/xdnd.rs`, `src/instance.rs` | System integration, the Linux desktop's file types, icons and programs, X11 drag and drop, single-window behaviour |
| `src/icons.rs`, `src/fonts.rs` | Vector icons and fonts |
| `packaging/` | Installers, the portable folder script, the release script and the application icon |
| `tools/xfake` | Test helper that performs a real mouse drag between two X11 windows |

</details>

## Testing

```
cargo test --release
```

<details>
<summary>What the tests cover</summary>

- Sorting, matching, search filters, path handling, the settings file, keyboard shortcuts, the undo history file and batch-rename patterns.
- Archives (zip, tar, 7z and rar), including names that try to escape the target folder, passwords, and changing a zip in place; listings inside archives.
- The whole-computer index and its saved file, and folder sizes.
- File types, programs and theme icons of a Linux desktop.
- Text detection and text search for previews, reading the pages and text of a PDF, and thumbnail decoding.
- The copy / move / delete engine (clashes, replace and merge, verification, the holding area, undo and redo), recycle-and-restore, and the data handed to other applications during a drag.
- The SFTP client against a small server that runs inside the tests: addresses, copies in both directions and within a server, short answers, names that try to leave the target folder, a lost connection, a cancelled copy.
- The sync status of cloud folders against stand-ins for the Dropbox, Nextcloud and MEGA programs: the three ways of asking, names that try to slip a second request in, a program that stops answering, a folder no program syncs.
- The order in which the ways of drawing the window are tried.
- OneDrive against a stand-in for Microsoft's service that is strict about its published rules: signing in through the browser with a one-time secret, listings that come in pages, sending in pieces of the required size, fetching through an address that must not be shown the sign-in, a download that breaks off, a piece that is refused, a busy service, a sign-in that has lapsed, names that are taken, an upload that is given up.

</details>

For looking at OneDrive in the window without an account, the environment variable `BLITZ_ONEDRIVE_STAND_IN` names such a stand-in on this computer (`http://127.0.0.1:PORT`). Only an address of this computer is accepted, and with one set no saved sign-in is read or written.

The interface can also be driven by script and checked from screenshots; the options are listed at the top of `src/main.rs`.

## Limitations and roadmap

Not implemented:

- macOS support.
- Automatic updates.
- Translations.

Known gaps:

- Dragging files out of the window needs X11 on Linux.
- Documents other than PDF get a thumbnail on Windows only when a preview handler is installed.
- A search in a PDF finds the pages that contain the text; the matches are not marked on the page itself.
- Held permanent deletes do not work across drives.
- A rar archive is unpacked as a whole each time something is taken out of it, and one that asks for a password cannot be opened.
- Only zip archives can be changed in place, and a zip that is split over several files or carries a program in front of it is refused.
- The saved search index can be out of date for the first seconds after a start, until the fresh scan has finished.
- Searching inside an archive only filters the folder on screen.
- Drawing on the processor through Direct3D 12 is slow: about ten frames a second in a window of normal size on the development machine, against sixty with a graphics card. Mesa's OpenGL on the processor, on Linux, keeps up with a graphics card for this kind of window. The fallback has been tried by making OpenGL fail on purpose, not yet on a computer that really has no graphics driver.
- Sync status on Linux covers Dropbox, Nextcloud, ownCloud and MEGA. Other ways of reaching a cloud (OneDrive clients, Insync, pCloud, rclone or desktop mounts) show no marks, and search results show none either. The three ways of asking were written from the published sources of those programs and are tested against stand-ins that answer the same way, not yet against the programs themselves.
- OneDrive as a place has only been tried against a stand-in for Microsoft's service that follows its published rules, not yet against the service itself; the first real sign-in needs an application ID (see Network and cloud). One account at a time. Only the signed-in person's own drive is reached: no SharePoint libraries, and a folder someone else shared may refuse to open. A OneNote notebook shows as a file that cannot be fetched. A copy from one OneDrive folder to another passes through this computer (a move does not), and a folder with very many small files is slow, since each file is asked about separately. The limits of a server, in the next point, apply here too.
- On a server (`sftp://`): no thumbnails, previews, folder sizes, search below the folder or properties; a folder does not refresh by itself when it changes there (F5 does); a copy is not verified after it is made; an archive on a server is fetched and opened by its usual program instead of opening like a folder; and what a program saves after a file was opened from a server stays in the temporary copy. On Windows, files there show the drawn icons, and names that Windows cannot hold (with a backslash, or reserved ones such as `NUL`) are left out of a listing or of a download.

## Contributing

The project is not yet open to outside contributions. When it is, the working rules are short:

- Keep disk access off the interface thread.
- Add or update tests for behaviour that can be tested without a window, and run `cargo test --release` before submitting.
- Keep interface text in plain English.

## License

Blitz is released under the MIT License. See [LICENSE](LICENSE).
