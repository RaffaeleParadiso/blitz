Blitz {version} for Linux (64-bit Intel / AMD)
===========================================

A fast file explorer. This folder is all of it: one program file, an
optional installer and the licences.


Start it
--------

In a terminal, from this folder:

    ./blitz

It needs:

  - a desktop: X11, or Wayland with XWayland (WSL2 works too)
  - {glibc}

A system older than the one this was built on does not have the second:
build Blitz from the source there instead. No graphics card is needed.

If it says "Permission denied", the file lost its mark on the way:

    chmod +x blitz


Install it (optional)
---------------------

    sh install.sh

It works for the current user and needs no root. It copies the program to
~/.local/bin/blitz and adds the menu entry and the icon. Add --help to see
the options. To remove it:

    sh uninstall.sh

To update later, download the newer version and run its install.sh.
Blitz does not update itself.


Carry it around (optional)
--------------------------

Create an empty file named settings.conf next to the program. From then on
Blitz keeps its settings and everything it remembers in this folder, and
the folder can be moved as a whole. Without that file, settings are kept in
~/.config/blitz.


Programs it uses when they are there
------------------------------------

  pdftoppm (poppler-utils)    PDF thumbnails and previews
  ffmpeg                      video and album-art thumbnails
  unrar or 7z                 reading rar archives
  gio                         mounting smb:// network places
  ssh (openssh-client)        folders on a server (sftp://)
  secret-tool                 keeping a OneDrive sign-in in the keyring


What is in this folder
----------------------

  blitz                       Blitz
  install.sh, uninstall.sh    the optional installer
  blitz.desktop, blitz.svg    the menu entry and the icon it adds
  README.txt                  this file
  LICENSE.txt                 the licence of Blitz (MIT)
  THIRD-PARTY-LICENSES.txt    the licences of the libraries built into it


More
----

The manual, the source and newer versions:
https://github.com/RaffaeleParadiso/blitz
