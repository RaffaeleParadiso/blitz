# Installing Blitz

Blitz is one program file with no data files, so installing it means copying that file somewhere sensible and adding a menu entry. The scripts here do that for the current user, without administrator rights, and can undo it again.

| File | What it is |
| --- | --- |
| `windows/install.ps1`, `windows/uninstall.ps1` | Install / remove on Windows with PowerShell |
| `windows/blitz.iss` | Inno Setup script for a normal `setup.exe` |
| `linux/install.sh`, `linux/uninstall.sh` | Install / remove on Linux |
| `linux/blitz.desktop` | The menu entry for Linux desktops |
| `blitz.svg` | The icon for Linux menus: an amber folder with a lightning bolt |
| `windows/blitz.ico` | The same icon for Windows. The build puts it into `blitz.exe`, and the window shows it on both systems |
| `windows/make-icon.py` | Draws `blitz.ico` again after a change to the drawing (needs Python with Pillow) |
| `portable/assemble.ps1` | Puts together a folder to carry around: both programs, the installers and a README (section 5) |
| `portable/README.txt`, `portable/install.cmd` | What that folder gets: its README, and a double-click starter for `install.ps1` |
| `release/release.ps1` | Builds, tests and packages both programs, and can publish them as a release on GitHub (section 6) |
| `release/build-linux.sh`, `release/package.py` | The parts of it: the Linux build, and the script that puts one package together with the licences of the libraries |
| `release/README-windows.txt`, `release/README-linux.txt` | The README each download gets |

## 1. Build the program

In the repository root:

```
cargo build --release
```

This produces `target\release\blitz.exe` on Windows and `target/release/blitz` on Linux. The install scripts look there by default.

On Linux / WSL2 the main README suggests building outside the Windows drive with `CARGO_TARGET_DIR=~/.cache/blitz-target cargo build --release`. `install.sh` also looks in `$CARGO_TARGET_DIR/release` and in `~/.cache/blitz-target/release`.

## 2. Windows

### Install

In PowerShell, from the repository root:

```powershell
powershell -ExecutionPolicy Bypass -File packaging\windows\install.ps1
```

To see what it would do without changing anything, add `-WhatIf`.

| Option | Effect |
| --- | --- |
| `-Source <file>` | The `blitz.exe` to install. Default: `target\release\blitz.exe` of this repository. |
| `-InstallDir <folder>` | Where to put it. Default: `%LOCALAPPDATA%\Programs\Blitz` |
| `-NoStartMenu` | Do not create the Start Menu shortcut. |
| `-DesktopShortcut` | Also put a shortcut on the desktop. |
| `-NoContextMenu` | Do not add "Open in Blitz" to the right-click menu of folders. |
| `-DefaultFolderHandler` | Make double-clicking a folder open it in Blitz. See below. |
| `-WhatIf` | List the actions, change nothing. |
| `-RegistryRoot <key>` | For testing only: write the registry entries under this key instead of `HKCU:\Software`. |

What gets written (all of it belongs to the current user):

| Where | What |
| --- | --- |
| `%LOCALAPPDATA%\Programs\Blitz` | `blitz.exe` and `uninstall.ps1` |
| `%APPDATA%\Microsoft\Windows\Start Menu\Programs\Blitz.lnk` | Start Menu shortcut |
| Desktop `Blitz.lnk` | Only with `-DesktopShortcut` |
| `HKCU\Software\Classes\Directory\shell\Blitz` | "Open in Blitz" when right-clicking a folder |
| `HKCU\Software\Classes\Directory\Background\shell\Blitz` | "Open in Blitz" when right-clicking the empty area of an open folder |
| `HKCU\Software\Microsoft\Windows\CurrentVersion\Uninstall\Blitz` | The entry under Settings > Apps > Installed apps |
| `HKCU\Software\Classes\Directory\shell`, default value | Only with `-DefaultFolderHandler` |
| `HKCU\Software\Blitz\Installer` | Only with `-DefaultFolderHandler`: the previous setting, kept for uninstall |

On Windows 11 the entry shows up in the full right-click menu ("Show more options", or Shift + right-click).

If Blitz is running, the script says so and stops before changing anything. Close Blitz and run it again. Running the script again later with a newer `blitz.exe` is how you update.

The shortcuts and the menu entry show the icon that the build puts into `blitz.exe`.

### Making Blitz open folders (`-DefaultFolderHandler`)

With this switch, double-clicking a folder on the desktop or in Explorer opens it in Blitz. Explorer itself is not removed or replaced: right-click a folder and choose Open to use it, and Win+E still starts Explorer.

The script saves the previous setting first. To go back, run `uninstall.ps1`, or delete the default value of `HKCU\Software\Classes\Directory\shell` in the Registry Editor. The Inno Setup installer does not offer this option.

### Uninstall

Settings > Apps > Installed apps > Blitz > Uninstall, or:

```powershell
powershell -ExecutionPolicy Bypass -File "$env:LOCALAPPDATA\Programs\Blitz\uninstall.ps1"
```

| Option | Effect |
| --- | --- |
| `-RemoveSettings` | Also delete your settings, see below. |
| `-InstallDir <folder>` | Only needed if the Installed apps entry is gone and Blitz is not in the default folder. |
| `-WhatIf` | List the actions, change nothing. |
| `-RegistryRoot <key>` | The same value that was given to `install.ps1`, if any. |
| `-Pause` | Wait for Enter at the end (used by the Installed apps entry so the window stays readable). |

It removes everything in the table above. A shortcut is only removed if it points at this installation, and the folder setting is only put back if it still says Blitz. Files in the install folder that Blitz did not put there are kept.

Your settings are kept unless you pass `-RemoveSettings`:

| Folder | Contents |
| --- | --- |
| `%APPDATA%\blitz` | `settings.conf`, and window state and undo history in `data` |
| `%LOCALAPPDATA%\blitz` | Temporary state |

### Building a setup.exe with Inno Setup

1. Install [Inno Setup 6](https://jrsoftware.org/isinfo.php).
2. Build the program (`cargo build --release`).
3. Open `packaging\windows\blitz.iss` in the Inno Setup Compiler and press Compile, or run `iscc packaging\windows\blitz.iss`.

The installer is written to `target\installer\blitz-0.1.0-setup.exe`. It installs for the current user without administrator rights: the program, a Start Menu shortcut, an optional desktop shortcut and the optional "Open in Blitz" menu entries, plus its own uninstaller.

Before publishing, check the lines at the top of `blitz.iss`: `AppVersion` (keep it equal to `version` in `Cargo.toml`) and `AppPublisher`. Leave `AppId` alone once an installer is out, because Windows uses it to recognise upgrades. The script says `x64compatible`, which needs Inno Setup 6.3 or newer.

The setup.exe and `install.ps1` register themselves separately. Use one or the other on a machine, not both.

## 3. Linux

### Install

```sh
sh packaging/linux/install.sh
```

To see what it would do without changing anything, add `--dry-run`.

| Option | Effect |
| --- | --- |
| `--prefix DIR` | Install under `DIR`. Default: `~/.local` |
| `--system` | Install for all users under `/usr/local`. The script never calls sudo; start it as `sudo sh packaging/linux/install.sh --system`. |
| `--source FILE` | The `blitz` binary to install. Default: the release build of this repository. |
| `--default-file-manager` | Make Blitz the program that opens folders. See below. |
| `--dry-run` | List the actions, change nothing. |

What gets written:

| Where | What |
| --- | --- |
| `<prefix>/bin/blitz` | The program |
| `<prefix>/share/applications/blitz.desktop` | The menu entry, with `Exec` pointing at the installed program |
| `<prefix>/share/icons/hicolor/scalable/apps/blitz.svg` | The icon |

Afterwards the script runs `update-desktop-database` if it is installed, and warns if `<prefix>/bin` is not on your `PATH`.

With `sudo` the home folder is root's, so if your build lives in `~/.cache/blitz-target`, pass it: `sudo sh packaging/linux/install.sh --system --source ~/.cache/blitz-target/release/blitz`.

### Making Blitz open folders (`--default-file-manager`)

This runs `xdg-mime default blitz.desktop inode/directory`. From then on "Show in folder" in other programs and `xdg-open <folder>` start Blitz. The script prints the command that undoes it, with the name of the file manager that was the default before, for example:

```sh
xdg-mime default org.gnome.Nautilus.desktop inode/directory
```

It is a per-user setting, so it is skipped when the script runs as root.

### Uninstall

```sh
sh packaging/linux/uninstall.sh
```

Use the same `--prefix` or `--system` as for the install. `--dry-run` lists the actions only. `--purge` also deletes your settings (`~/.config/blitz`) and the window state and undo history (`~/.local/share/blitz`); without it they are kept. If Blitz is still set as the default file manager, the script says so and shows how to choose another.

## 4. A .deb package with cargo-deb

[cargo-deb](https://github.com/kornelski/cargo-deb) builds a Debian / Ubuntu package straight from `Cargo.toml`. A maintainer can add this section to `Cargo.toml` (fill in the maintainer line):

```toml
[package.metadata.deb]
maintainer = "Your Name <you@example.com>"
section = "utils"
priority = "optional"
extended-description = "A very fast file explorer. One native binary with a GPU-rendered interface."
assets = [
    ["target/release/blitz", "usr/bin/", "755"],
    ["packaging/linux/blitz.desktop", "usr/share/applications/", "644"],
    ["packaging/blitz.svg", "usr/share/icons/hicolor/scalable/apps/", "644"],
]
```

Then:

```sh
cargo install cargo-deb
cargo deb
```

The package appears in `target/debian/`. The desktop file is used as it is: its `Exec=blitz %f` line works because the package puts `blitz` in `/usr/bin`. cargo-deb also expects a `license` (or `license-file`) entry in the `[package]` section, which `Cargo.toml` does not have yet.

## 5. A folder to carry around

Blitz keeps everything beside itself when a `settings.conf` lies next to the program (see "Everything in one folder" in the main README). `portable/assemble.ps1` builds such a folder for both systems, or updates an existing one:

```powershell
powershell -ExecutionPolicy Bypass -File packaging\portable\assemble.ps1 -LinuxBinary \wsl.localhost\Ubuntu\home\me\.cache\blitz-target\release\blitz
```

| Option | Effect |
| --- | --- |
| `-Folder <folder>` | The folder to fill. Default: `Blitz` on the desktop. |
| `-Exe <file>` | The Windows program. Default: `target\release\blitz.exe` of this repository. |
| `-LinuxBinary <file>` | The Linux program. Without it, the one already in the folder is left as it is. |

What the folder holds afterwards:

| File | What it is |
| --- | --- |
| `blitz.exe`, `settings.conf`, `data\` | Blitz for Windows with its settings |
| `linux/blitz`, `linux/settings.conf`, `linux/data/` | Blitz for Linux with its own settings (folders are named differently there, so the two cannot share pins and recents) |
| `install.cmd`, `install.ps1`, `uninstall.ps1` | The Windows installer; `install.cmd` is `install.ps1` for a double-click, and takes the `blitz.exe` next to it |
| `linux/install.sh`, `linux/uninstall.sh`, `linux/blitz.desktop`, `blitz.svg` | The Linux installer, which takes the `blitz` next to it |
| `README.txt` | What the folder is and how to use it |

Settings and data already in the folder are never overwritten; an empty `settings.conf` is created where one is missing. The script stops before changing anything if Blitz is running from the folder. The shell scripts are written with Linux line ends whatever the checkout has.

A file copied through Windows loses its "executable" mark, so on Linux the first step is `chmod +x linux/blitz`. The Linux program needs the C library of the system it was built on, or a newer one: built on Ubuntu 24.04 it needs glibc 2.39.

There is no macOS program: Blitz has not been ported to it.

## 6. A release

`release/release.ps1` makes the downloads of a version: it builds and tests Blitz on Windows, does the same for Linux inside WSL, and puts a package together for each.

```powershell
powershell -ExecutionPolicy Bypass -File packaging\release\release.ps1
```

The result lies in `target\packages`:

| File | What it holds |
| --- | --- |
| `blitz-<version>-windows-x64.zip` | `blitz.exe`, `install.cmd` with `install.ps1` and `uninstall.ps1`, a README and the licences |
| `blitz-<version>-linux-x64.tar.gz` | `blitz`, `install.sh` and `uninstall.sh`, the menu entry and the icon, a README and the licences |
| `SHA256SUMS.txt` | The checksums of both packages |

Each package carries `LICENSE.txt` and `THIRD-PARTY-LICENSES.txt`. The second is written by `release/package.py` from what `cargo metadata` says is built into the program on that system: every library with its licence, and each licence text once. A library that ships no text gets the standard text of its licence, and the script says so in its output if it ever meets one it has no text for.

Nothing leaves the computer unless `-Publish` is given. To publish a version:

1. Raise `version` in `Cargo.toml`, build once so that `Cargo.lock` follows, commit and push.
2. Write the text of the release in a Markdown file (optional).
3. Run the script with `-Publish`:

```powershell
powershell -ExecutionPolicy Bypass -File packaging\release\release.ps1 -Publish -Notes notes.md
```

Before the long part it checks that everything is committed and pushed and that the tag `v<version>` does not exist yet, and stops with a plain message otherwise. Then it creates the tag on that commit and the release, and uploads the three files.

| Option | Effect |
| --- | --- |
| `-Publish` | Create the tag and the release on GitHub. Needs `gh`, signed in. |
| `-Notes <file>` | The text of the release. Without it GitHub writes the notes from the commits since the last release. |
| `-Draft` | With `-Publish`: create the release as a draft, to look at it before it is public. |
| `-SkipLinux` | Make the Windows package only. |
| `-SkipTests` | Do not run the tests before packaging. |
| `-Distro <name>` | The WSL distribution to build the Linux program in. Default: the default one. |

It needs `cargo` and `python` on Windows, and a WSL distribution with `cargo` and `python3`. On a Linux computer, `sh packaging/release/build-linux.sh` makes the Linux package alone.

Two things to know about the result:

- The Linux program needs the C library (glibc) of the system it was built on, or a newer one. The script reads the version from the program and writes it into the README of the package; building in an older distribution makes a program that runs in more places.
- The programs are not signed. Windows shows "Windows protected your PC" on the first start of a downloaded `blitz.exe`; the README of the package says how to go on.
