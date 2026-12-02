#!/bin/sh
# Removes what install.sh put in place. See --help.
set -eu

usage() {
    cat <<'EOF'
Usage: uninstall.sh [options]

Removes the files install.sh installed:
  <prefix>/bin/blitz
  <prefix>/share/applications/blitz.desktop
  <prefix>/share/icons/hicolor/scalable/apps/blitz.svg

Options:
  --prefix DIR   Where Blitz was installed. Default: $HOME/.local
  --system       Remove a --system install from /usr/local. Needs root:
                 start the script with sudo yourself.
  --purge        Also delete your settings (~/.config/blitz) and the window
                 state and undo history (~/.local/share/blitz).
  --dry-run      Print what would be done, change nothing.
  -h, --help     Show this text.
EOF
}

say() { printf '%s\n' "$*"; }
die() { printf 'ERROR: %s\n' "$*" >&2; exit 1; }

prefix=""
system=0
purge=0
dry_run=0

while [ $# -gt 0 ]; do
    case $1 in
        --prefix)
            [ $# -ge 2 ] || die "--prefix needs a folder"
            prefix=$2; shift 2 ;;
        --prefix=*) prefix=${1#--prefix=}; shift ;;
        --system) system=1; shift ;;
        --purge) purge=1; shift ;;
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

remove_file() {
    if [ -e "$1" ] || [ -L "$1" ]; then
        if [ "$dry_run" -eq 0 ] && [ ! -w "$(dirname -- "$1")" ]; then
            die "cannot remove $1: its folder is not writable by $(id -un). For a --system install start this script with sudo yourself: sudo sh $0 --system"
        fi
        run "Remove $1" rm -f -- "$1"
        removed=1
    else
        say "Not there, skipped: $1"
    fi
}

remove_dir() {
    if [ -d "$1" ]; then
        run "Remove $1" rm -rf -- "$1"
    else
        say "Not there, skipped: $1"
    fi
}

refresh_desktop_database() {
    update-desktop-database -q "$1" || say "warning: update-desktop-database failed; the menu entry may linger until you log in again."
}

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

apps_dir=$prefix/share/applications

say "Removing Blitz from $prefix"
[ "$dry_run" -eq 0 ] || say "Dry run: the actions below are only listed, nothing is changed."

removed=0
remove_file "$prefix/bin/blitz"
remove_file "$apps_dir/blitz.desktop"
remove_file "$prefix/share/icons/hicolor/scalable/apps/blitz.svg"

if [ "$removed" -eq 1 ] && [ -d "$apps_dir" ] && command -v update-desktop-database >/dev/null 2>&1; then
    run "Refresh the application list (update-desktop-database $apps_dir)" refresh_desktop_database "$apps_dir"
fi

# Only a note: which program opens folders is the user's own setting.
if [ "$(id -u)" -ne 0 ] && command -v xdg-mime >/dev/null 2>&1; then
    current=$(xdg-mime query default inode/directory 2>/dev/null || true)
    if [ "$current" = blitz.desktop ]; then
        say "NOTE: Blitz is still recorded as the default file manager. Choose another one with:"
        say "  xdg-mime default <file manager>.desktop inode/directory"
        say "  (for example org.gnome.Nautilus.desktop, org.kde.dolphin.desktop or thunar.desktop)"
    fi
fi

config_dir=${XDG_CONFIG_HOME:-${HOME:?HOME is not set}/.config}/blitz
data_dir=${XDG_DATA_HOME:-$HOME/.local/share}/blitz

if [ "$purge" -eq 1 ]; then
    if [ "$(id -u)" -eq 0 ]; then
        say "note: running as root, so --purge looks at root's own folders, not those of your user."
    fi
    remove_dir "$config_dir"
    remove_dir "$data_dir"
else
    say "Your settings were kept: $config_dir and $data_dir"
    say "Run uninstall.sh --purge to delete them too."
fi

if [ "$dry_run" -eq 1 ]; then
    say "Dry run: nothing was changed."
else
    say "Done."
fi
