#!/bin/sh
# Builds, tests and packages Blitz for Linux.
#
#     sh packaging/release/build-linux.sh [--out DIR] [--skip-tests]
#
# The package goes to target/packages, or to DIR. release.ps1 runs this
# inside WSL to make the Linux download from a Windows computer; on a Linux
# computer it is run directly.
set -eu

out=
tests=yes
while [ $# -gt 0 ]; do
    case $1 in
        --out) out=$2; shift 2 ;;
        --skip-tests) tests=no; shift ;;
        -h|--help) sed -n '2,8p' "$0" | sed 's/^# \{0,1\}//'; exit 0 ;;
        *) printf 'ERROR: unknown option %s\n' "$1" >&2; exit 1 ;;
    esac
done

here=$(CDPATH='' cd -- "$(dirname -- "$0")" && pwd)
repo=$(CDPATH='' cd -- "$here/../.." && pwd)
cd "$repo"

# cargo is often set up for the login shell only.
if ! command -v cargo >/dev/null 2>&1 && [ -f "$HOME/.cargo/env" ]; then
    . "$HOME/.cargo/env"
fi
command -v cargo >/dev/null 2>&1 || { echo "ERROR: cargo is not installed (https://rustup.rs)." >&2; exit 1; }
command -v python3 >/dev/null 2>&1 || { echo "ERROR: python3 is needed to put the package together." >&2; exit 1; }

# A source tree on a Windows drive, seen from WSL, builds far faster with
# its output on the Linux side.
case $repo in
    /mnt/*) : "${CARGO_TARGET_DIR:=$HOME/.cache/blitz-target}"; export CARGO_TARGET_DIR ;;
esac
target=${CARGO_TARGET_DIR:-$repo/target}

echo "== Building for Linux =="
cargo build --release --locked
if [ "$tests" = yes ]; then
    echo "== Testing on Linux =="
    cargo test --release --locked
fi

echo "== Packaging for Linux =="
if [ -n "$out" ]; then
    python3 "$here/package.py" --binary "$target/release/blitz" --out "$out"
else
    python3 "$here/package.py" --binary "$target/release/blitz"
fi
