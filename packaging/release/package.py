#!/usr/bin/env python3
"""Puts together the download of Blitz for the system this runs on.

    python packaging/release/package.py [--binary FILE] [--out DIR]

On Windows the result is blitz-<version>-windows-x64.zip, on Linux
blitz-<version>-linux-x64.tar.gz. Each holds the program, the installer for
the current user, a README, the licence of Blitz and the licences of every
library that is built into the program. SHA256SUMS.txt in the same folder is
written again to cover every package of this version found there.

Build the program first (cargo build --release --locked). Nothing but Python
and cargo is needed; release.ps1 runs all of it for both systems.
"""
import argparse
import gzip
import hashlib
import io
import json
import os
import re
import subprocess
import sys
import tarfile
import time
import zipfile

HERE = os.path.dirname(os.path.abspath(__file__))
REPO = os.path.dirname(os.path.dirname(HERE))
WINDOWS = os.name == "nt"
SYSTEM = "Windows" if WINDOWS else "Linux"
TARGET = "x86_64-pc-windows-msvc" if WINDOWS else "x86_64-unknown-linux-gnu"
PROGRAM = "blitz.exe" if WINDOWS else "blitz"


def fail(message):
    sys.exit(f"package.py: {message}")


def metadata():
    """What cargo knows about Blitz and its libraries on this system."""
    asked = subprocess.run(
        ["cargo", "metadata", "--format-version", "1", "--locked", "--filter-platform", TARGET],
        cwd=REPO, capture_output=True,
    )
    if asked.returncode != 0:
        fail("cargo metadata did not work:\n" + asked.stderr.decode("utf-8", "replace"))
    return json.loads(asked.stdout.decode("utf-8"))


def find_binary(given):
    places = [given] if given else [
        os.path.join(REPO, "target", "release", PROGRAM),
        os.path.join(os.environ.get("CARGO_TARGET_DIR", ""), "release", PROGRAM) if os.environ.get("CARGO_TARGET_DIR") else "",
        os.path.join(os.path.expanduser("~"), ".cache", "blitz-target", "release", PROGRAM),
    ]
    # The newest build wins: an old one in another place must not be packaged.
    found = [place for place in places if place and os.path.isfile(place)]
    if not found:
        fail("no built program found. Run 'cargo build --release --locked' first, or pass --binary FILE.")
    return max(found, key=os.path.getmtime)


def text(path, **fill):
    """A text file with plain line ends, and its {placeholders} filled in."""
    content = open(path, encoding="utf-8").read().replace("\r\n", "\n")
    for name, value in fill.items():
        content = content.replace("{" + name + "}", value)
    # A title line keeps an underline of its own length.
    lines = content.split("\n")
    for at in range(1, len(lines)):
        if lines[at] and set(lines[at]) <= {"="} and lines[at - 1].strip():
            lines[at] = "=" * len(lines[at - 1])
    return "\n".join(lines)


def needs_glibc(binary):
    """The newest version of the C library the Linux program asks for."""
    try:
        listed = subprocess.run(["objdump", "-T", binary], capture_output=True).stdout.decode("utf-8", "replace")
    except OSError:
        return None
    versions = {tuple(int(part) for part in found.split(".")) for found in re.findall(r"GLIBC_(\d+(?:\.\d+)+)", listed)}
    return ".".join(str(part) for part in max(versions)) if versions else None


# ---------------------------------------------------------------------------
# The licences of the libraries built into the program
# ---------------------------------------------------------------------------

AT_THE_TOP = re.compile(r"^(licen[sc]e|copying|notice|unlicense|copyright|patents)", re.I)
DEEPER = re.compile(r"(licen[sc]e|^OFL|^UFL|^copying)[^/\\]*$", re.I)
MIT = """MIT License

Copyright (c) the authors of the library named above

Permission is hereby granted, free of charge, to any person obtaining a copy
of this software and associated documentation files (the "Software"), to deal
in the Software without restriction, including without limitation the rights
to use, copy, modify, merge, publish, distribute, sublicense, and/or sell
copies of the Software, and to permit persons to whom the Software is
furnished to do so, subject to the following conditions:

The above copyright notice and this permission notice shall be included in all
copies or substantial portions of the Software.

THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND, EXPRESS OR
IMPLIED, INCLUDING BUT NOT LIMITED TO THE WARRANTIES OF MERCHANTABILITY,
FITNESS FOR A PARTICULAR PURPOSE AND NONINFRINGEMENT. IN NO EVENT SHALL THE
AUTHORS OR COPYRIGHT HOLDERS BE LIABLE FOR ANY CLAIM, DAMAGES OR OTHER
LIABILITY, WHETHER IN AN ACTION OF CONTRACT, TORT OR OTHERWISE, ARISING FROM,
OUT OF OR IN CONNECTION WITH THE SOFTWARE OR THE USE OR OTHER DEALINGS IN THE
SOFTWARE.
"""


def read_licence(path):
    raw = open(path, "rb").read()
    try:
        decoded = raw.decode("utf-8")
    except UnicodeDecodeError:
        decoded = raw.decode("latin-1")
    return decoded.replace("\r\n", "\n").strip("\n") + "\n"


def third_party(meta):
    """The notices file, and a line about it for the person running this."""
    by_id = {package["id"]: package for package in meta["packages"]}
    nodes = {node["id"]: node for node in meta["resolve"]["nodes"]}
    root = meta["resolve"]["root"]

    # What ends up in the program: the ordinary dependencies, all the way
    # down. Build tools, and what only the tests use, are left out.
    built_in, todo = set(), [root]
    while todo:
        at = todo.pop()
        if at in built_in:
            continue
        built_in.add(at)
        for dep in nodes[at]["deps"]:
            if any(kind.get("kind") is None for kind in dep["dep_kinds"]):
                todo.append(dep["pkg"])
    built_in.discard(root)

    texts, order = {}, []  # fingerprint -> (number, text); each text is printed once

    def number_of(licence_text):
        key = hashlib.sha256(re.sub(r"\s+", " ", licence_text).encode()).hexdigest()
        if key not in texts:
            texts[key] = (len(texts) + 1, licence_text)
            order.append(key)
        return texts[key][0]

    entries, without = [], []
    for package in sorted((by_id[i] for i in built_in), key=lambda p: (p["name"].lower(), p["version"])):
        folder = os.path.dirname(package["manifest_path"])
        found = [(name, os.path.join(folder, name)) for name in sorted(os.listdir(folder))
                 if AT_THE_TOP.match(name) and os.path.isfile(os.path.join(folder, name)) and os.path.getsize(os.path.join(folder, name)) < 400_000]
        if not found:
            # Some keep them a level or two down, fonts beside the fonts for example.
            for sub, dirs, names in os.walk(folder):
                if sub[len(folder):].count(os.sep) >= 2:
                    dirs[:] = []
                for name in sorted(names):
                    stem, kind = os.path.splitext(name)
                    if kind.lower() in ("", ".txt", ".md") and DEEPER.search(stem):
                        found.append((os.path.relpath(os.path.join(sub, name), folder).replace(os.sep, "/"), os.path.join(sub, name)))
        refs = [f"{name} [text {number_of(read_licence(full))}]" for name, full in found]
        entry = [f"{package['name']} {package['version']}", f"    Licence: {package.get('license') or 'see its licence file'}"]
        if package.get("repository"):
            entry.append(f"    Source:  {package['repository']}")
        if package.get("authors"):
            people = ", ".join(re.sub(r"\s*<[^>]*>", "", author) for author in package["authors"][:6])
            entry.append(f"    Authors: {people}{' and others' if len(package['authors']) > 6 else ''}")
        entries.append((entry, refs, package))
        if not refs:
            without.append(package["name"])

    def collected(starts):
        """The number of a collected text that is this standard licence."""
        for key in order:
            number, licence_text = texts[key]
            if re.sub(r"\s+", " ", licence_text).strip().lower().startswith(starts):
                return number
        return None

    apache = collected("apache license version 2.0, january 2004")
    boost = collected("boost software license - version 1.0")
    cc0 = collected("creative commons legal code cc0 1.0 universal")
    lines, unnamed = [], []
    for entry, refs, package in entries:
        licence = package.get("license") or ""
        if refs:
            said = ", ".join(refs)
        elif "Apache-2.0" in licence and apache:
            said = f"none shipped with it; taken under Apache-2.0, the standard text [text {apache}]"
        elif "MIT" in licence:
            said = f"none shipped with it; the standard text of the MIT licence [text {number_of(MIT)}]"
        elif "BSL-1.0" in licence and boost:
            said = f"none shipped with it; the standard text of the Boost licence [text {boost}]"
        elif "CC0-1.0" in licence and cc0:
            said = f"none shipped with it; CC0 1.0 [text {cc0}]"
        elif "CC0-1.0" in licence:
            said = "none shipped with it; given to the public domain (CC0 1.0), https://creativecommons.org/publicdomain/zero/1.0/legalcode"
        else:
            said = "none shipped with it; the licence named above applies"
            unnamed.append(f"{package['name']} ({licence or 'no licence named'})")
        lines += entry + [f"    Texts:   {said}", ""]

    title = f"Blitz for {SYSTEM}: third-party software"
    out = io.StringIO()
    out.write(f"""{title}
{'=' * len(title)}

Blitz itself is released under the MIT License (see LICENSE.txt).

The program file also contains the work of other people: the {len(built_in)} Rust
libraries listed below, each under its own licence. Where a library is offered
under a choice of licences, any of them may be taken. The first part names
every library; the second part holds the licence texts they came with, each
text once, numbered as the first part refers to them.


Part 1: the libraries
---------------------

""")
    out.write("\n".join(lines))
    out.write("\n\nPart 2: the licence texts\n-------------------------\n")
    for key in order:
        number, licence_text = texts[key]
        out.write(f"\n\n{'-' * 30} text {number} {'-' * 30}\n\n{licence_text}")
    report = f"{len(built_in)} libraries, {len(texts)} licence texts, {len(without)} libraries given the standard text of their licence"
    if unnamed:
        report += "\n  LOOK AT THESE, no text could be given: " + ", ".join(unnamed)
    return out.getvalue(), report


# ---------------------------------------------------------------------------
# The package
# ---------------------------------------------------------------------------

def main():
    parser = argparse.ArgumentParser(description="Puts together the download of Blitz for this system.")
    parser.add_argument("--binary", help="the built program (default: the release build of this repository)")
    parser.add_argument("--out", default=os.path.join(REPO, "target", "packages"), help="where the package goes (default: target/packages)")
    args = parser.parse_args()

    meta = metadata()
    version = next(package["version"] for package in meta["packages"] if package["id"] == meta["resolve"]["root"])
    binary = find_binary(args.binary)
    notices, report = third_party(meta)
    name = f"blitz-{version}-{'windows' if WINDOWS else 'linux'}-x64"
    packaging = os.path.dirname(HERE)

    # (name in the package, content, whether it can be started)
    if WINDOWS:
        ends = lambda content: content.replace("\n", "\r\n").encode("utf-8")
        files = [
            ("blitz.exe", open(binary, "rb").read(), True),
            ("install.cmd", ends(text(os.path.join(packaging, "portable", "install.cmd"))), False),
            ("install.ps1", ends(text(os.path.join(packaging, "windows", "install.ps1"))), False),
            ("uninstall.ps1", ends(text(os.path.join(packaging, "windows", "uninstall.ps1"))), False),
            ("README.txt", ends(text(os.path.join(HERE, "README-windows.txt"), version=version)), False),
            ("LICENSE.txt", ends(text(os.path.join(REPO, "LICENSE"))), False),
            ("THIRD-PARTY-LICENSES.txt", ends(notices), False),
        ]
    else:
        glibc = needs_glibc(binary)
        needs = f"glibc {glibc} or newer" if glibc else "the C library (glibc) of the system it was built on, or a newer one"
        plain = lambda content: content.encode("utf-8")
        files = [
            ("blitz", open(binary, "rb").read(), True),
            ("install.sh", plain(text(os.path.join(packaging, "linux", "install.sh"))), True),
            ("uninstall.sh", plain(text(os.path.join(packaging, "linux", "uninstall.sh"))), True),
            ("blitz.desktop", plain(text(os.path.join(packaging, "linux", "blitz.desktop"))), False),
            ("blitz.svg", plain(text(os.path.join(packaging, "blitz.svg"))), False),
            ("README.txt", plain(text(os.path.join(HERE, "README-linux.txt"), version=version, glibc=needs)), False),
            ("LICENSE.txt", plain(text(os.path.join(REPO, "LICENSE"))), False),
            ("THIRD-PARTY-LICENSES.txt", plain(notices), False),
        ]

    os.makedirs(args.out, exist_ok=True)
    built = int(os.path.getmtime(binary))
    if WINDOWS:
        package = os.path.join(args.out, name + ".zip")
        with zipfile.ZipFile(package, "w", zipfile.ZIP_DEFLATED, compresslevel=9) as archive:
            for inner, content, _ in files:
                info = zipfile.ZipInfo(f"{name}/{inner}", date_time=time.localtime(built)[:6])
                info.compress_type = zipfile.ZIP_DEFLATED
                info.external_attr = 0o644 << 16
                archive.writestr(info, content)
    else:
        package = os.path.join(args.out, name + ".tar.gz")
        # Packed without the time of packing, so the same build gives the same file.
        with open(package, "wb") as raw, \
                gzip.GzipFile(filename="", fileobj=raw, mode="wb", compresslevel=9, mtime=0) as packed, \
                tarfile.open(fileobj=packed, mode="w") as archive:
            folder = tarfile.TarInfo(name)
            folder.type, folder.mode, folder.mtime = tarfile.DIRTYPE, 0o755, built
            archive.addfile(folder)
            for inner, content, runs in sorted(files):
                info = tarfile.TarInfo(f"{name}/{inner}")
                info.size, info.mode, info.mtime = len(content), 0o755 if runs else 0o644, built
                archive.addfile(info, io.BytesIO(content))

    # The checksums of every package of this version that lies there.
    sums = []
    for other in sorted(os.listdir(args.out), reverse=True):
        if other.startswith(f"blitz-{version}-") and other.endswith((".zip", ".tar.gz")):
            digest = hashlib.sha256(open(os.path.join(args.out, other), "rb").read()).hexdigest()
            sums.append(f"{digest}  {other}\n")
    with open(os.path.join(args.out, "SHA256SUMS.txt"), "w", encoding="ascii", newline="\n") as listing:
        listing.writelines(sums)

    print(f"Blitz {version} for {SYSTEM}")
    print(f"  program:   {binary} ({os.path.getsize(binary):,} bytes)")
    print(f"  licences:  {report}")
    print(f"  package:   {package} ({os.path.getsize(package):,} bytes)")
    print(f"  checksums: {os.path.join(args.out, 'SHA256SUMS.txt')} ({len(sums)} package{'s' if len(sums) != 1 else ''})")


if __name__ == "__main__":
    main()
