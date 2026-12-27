#!/bin/sh
# Installs Blitz on Linux: the program, a menu entry and an icon.
# Per user by default (under ~/.local), no root needed. See --help.
set -eu

usage() {
    cat <<'EOF'
Usage: install.sh [options]

Installs Blitz for the current user (no root needed):
  <prefix>/bin/blitz
  <prefix>/share/applications/blitz.desktop
  <prefix>/share/icons/hicolor/scalable/apps/blitz.svg

Options:
  --prefix DIR            Install under DIR. Default: $HOME/.local
  --system                Install for all users under /usr/local. Needs root:
                          start the script with sudo yourself.
  --source FILE           The blitz binary to install. Default: the release
                          build of this repository (target/release/blitz).
  --default-file-manager  Also make Blitz the program that opens folders
                          (xdg-mime default blitz.desktop inode/directory).
  --dry-run               Print what would be done, change nothing.
  -h, --help              Show this text.
EOF
}

say() { printf '%s\n' "$*"; }
die() { printf 'ERROR: %s\n' "$*" >&2; exit 1; }

script_dir=$(CDPATH='' cd -- "$(dirname -- "$0")" && pwd)

prefix=""
system=0
source_bin=""
dry_run=0
default_fm=0

while [ $# -gt 0 ]; do
    case $1 in
        --prefix)
            [ $# -ge 2 ] || die "--prefix needs a folder"
            prefix=$2; shift 2 ;;
        --prefix=*) prefix=${1#--prefix=}; shift ;;
        --source)
            [ $# -ge 2 ] || die "--source needs a file"
            source_bin=$2; shift 2 ;;
        --source=*) source_bin=${1#--source=}; shift ;;
        --system) system=1; shift ;;
        --default-file-manager) default_fm=1; shift ;;
        --dry-run) dry_run=1; shift ;;
        -h|--help) usage; exit 0 ;;
        *) die "unknown option: $1 (try --help)" ;;
    esac
done

# Prints the action; runs it unless --dry-run was given.
run() {
    desc=$1; shift
    if [ "$dry_run" -eq 1 ]; then
        say "[dry-run] $desc"
    else
        say "$desc"
        "$@"
    fi
}

# The closest folder above $1 that already exists.
nearest_existing() {
    d=$1
    while [ ! -d "$d" ]; do d=$(dirname -- "$d"); done
    printf '%s\n' "$d"
}

# Copies to a temporary name first and renames, so a running blitz can be
# replaced and a half-written file is never left behind.
install_file() {
    mode=$1; src=$2; dst=$3
    mkdir -p -- "$(dirname -- "$dst")"
    tmp="$dst.tmp.$$"
    cp -- "$src" "$tmp"
    chmod "$mode" "$tmp"
    mv -f -- "$tmp" "$dst"
}

# Writes the desktop entry, pointing Exec and TryExec at the installed binary.
write_desktop() {
    dst=$1
    cr=$(printf '\r')
    mkdir -p -- "$(dirname -- "$dst")"
    tmp="$dst.tmp.$$"
    while IFS= read -r line || [ -n "$line" ]; do
        line=${line%"$cr"}
        case $line in
            '#'*) ;;
            Exec=*) printf 'Exec=%s %%f\n' "$exec_value" ;;
            TryExec=*) printf 'TryExec=%s\n' "$bin_dir/blitz" ;;
            *) printf '%s\n' "$line" ;;
        esac
    done < "$desktop_template" > "$tmp"
    chmod 644 "$tmp"
    mv -f -- "$tmp" "$dst"
}

refresh_desktop_database() {
    update-desktop-database -q "$1" || say "warning: update-desktop-database failed; the menu entry may only appear after logging in again."
}

# ------------------------------------------------------------- settings ---

if [ -z "$prefix" ]; then
    if [ "$system" -eq 1 ]; then
        prefix=/usr/local
    else
        prefix=${HOME:?HOME is not set, pass --prefix}/.local
    fi
fi
case $prefix in
    /*) ;;
    *) prefix=$(pwd)/$prefix ;;
esac
while [ "$prefix" != / ] && [ "${prefix%/}" != "$prefix" ]; do prefix=${prefix%/}; done

bin_dir=$prefix/bin
apps_dir=$prefix/share/applications
icon_dir=$prefix/share/icons/hicolor/scalable/apps
desktop_template=$script_dir/blitz.desktop
icon_source=$script_dir/../blitz.svg
# In a download everything lies in one folder, the icon next to this script.
[ -f "$icon_source" ] || icon_source=$script_dir/blitz.svg

if [ -z "$source_bin" ]; then
    # The repository's own build folder first, then the places the README
    # suggests for CARGO_TARGET_DIR, then a binary lying next to this script.
    for candidate in \
        "$script_dir/../../target/release/blitz" \
        "${CARGO_TARGET_DIR:+$CARGO_TARGET_DIR/release/blitz}" \
        "${HOME:+$HOME/.cache/blitz-target/release/blitz}" \
        "$script_dir/blitz"
    do
        if [ -n "$candidate" ] && [ -f "$candidate" ]; then
            source_bin=$candidate
            break
        fi
    done
    [ -n "$source_bin" ] || die "cannot find the blitz binary. Build it first with 'cargo build --release', or pass --source FILE."
fi

[ -f "$source_bin" ] || die "$source_bin does not exist. Build Blitz first with 'cargo build --release', or pass --source FILE."
[ -f "$desktop_template" ] || die "$desktop_template is missing; it has to lie next to install.sh."
[ -f "$icon_source" ] || die "$icon_source is missing."

# The Exec line needs quotes if the path holds anything but plain characters.
exec_value=$bin_dir/blitz
case $exec_value in
    *[!A-Za-z0-9_./@+,:=-]*)
        escaped=$(printf '%s' "$exec_value" | sed -e 's/[\\"`$]/\\&/g' -e 's/%/%%/g')
        exec_value="\"$escaped\""
        ;;
esac

if [ ! -w "$(nearest_existing "$prefix")" ]; then
    if [ "$dry_run" -eq 1 ]; then
        say "note: $prefix is not writable by $(id -un); a real run needs root."
    elif [ "$system" -eq 1 ]; then
        die "--system installs under $prefix, which needs root. Start this script with sudo yourself: sudo sh $0 --system"
    else
        die "$prefix is not writable by $(id -un). Pick another --prefix, or start this script with sudo yourself."
    fi
fi

say "Installing Blitz under $prefix"
[ "$dry_run" -eq 0 ] || say "Dry run: the actions below are only listed, nothing is changed."

# -------------------------------------------------------------- install ---

run "Install $source_bin as $bin_dir/blitz" install_file 755 "$source_bin" "$bin_dir/blitz"
run "Install menu entry $apps_dir/blitz.desktop (Exec=$exec_value %f)" write_desktop "$apps_dir/blitz.desktop"
run "Install icon $icon_dir/blitz.svg" install_file 644 "$icon_source" "$icon_dir/blitz.svg"

if command -v update-desktop-database >/dev/null 2>&1; then
    run "Refresh the application list (update-desktop-database $apps_dir)" refresh_desktop_database "$apps_dir"
else
    say "update-desktop-database not found, skipped. The menu entry may only appear after logging in again."
fi

# ------------------------------------------------- default file manager ---

if [ "$default_fm" -eq 1 ]; then
    if [ "$(id -u)" -eq 0 ]; then
        say "Default file manager: skipped, because that is a per-user setting and this is root."
        say "  As your own user run: xdg-mime default blitz.desktop inode/directory"
    elif ! command -v xdg-mime >/dev/null 2>&1; then
        say "Default file manager: skipped, xdg-mime is not installed (package xdg-utils)."
    else
        previous=$(xdg-mime query default inode/directory 2>/dev/null || true)
        run "Make Blitz the default file manager (xdg-mime default blitz.desktop inode/directory)" \
            xdg-mime default blitz.desktop inode/directory
        say "NOTE: this changes what opens folders: \"Show in folder\" in other programs and 'xdg-open <folder>' start Blitz."
        if [ -n "$previous" ] && [ "$previous" != blitz.desktop ]; then
            say "  To undo: xdg-mime default $previous inode/directory"
        else
            say "  To undo: xdg-mime default <file manager>.desktop inode/directory"
            say "  (for example org.gnome.Nautilus.desktop, org.kde.dolphin.desktop or thunar.desktop)"
        fi
    fi
fi

# ---------------------------------------------------------------- notes ---

case ":${PATH:-}:" in
    *":$bin_dir:"*) ;;
    *)
        say "warning: $bin_dir is not on your PATH, so typing 'blitz' in a terminal will not find it."
        say "  Add this line to ~/.profile (or your shell's start file) and log in again:"
        say "    export PATH=\"$bin_dir:\$PATH\""
        ;;
esac

data_home=${XDG_DATA_HOME:-${HOME:-}/.local/share}
case ":$data_home:${XDG_DATA_DIRS:-/usr/local/share:/usr/share}:" in
    *":$prefix/share:"* | *":$prefix/share/:"*) ;;
    *) say "warning: $prefix/share is not in XDG_DATA_HOME or XDG_DATA_DIRS, so the desktop will not show the menu entry or the icon." ;;
esac

if [ "$dry_run" -eq 1 ]; then
    say "Dry run: nothing was changed."
else
    say "Done. Start Blitz from the application menu, or run: $bin_dir/blitz"
    say "To remove it again: sh $script_dir/uninstall.sh --prefix $prefix"
fi
