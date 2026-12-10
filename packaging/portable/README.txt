Blitz - a very fast file explorer
=================================

This folder is all of Blitz. Nothing has to be installed, and Blitz writes
nothing outside this folder: copy the folder to another disk, a USB stick or
another computer and your settings travel with it.


Start it
--------

  Windows   double-click blitz.exe
  Linux     run linux/blitz
            (the first time, in a terminal:  chmod +x linux/blitz)
  macOS     not available. Blitz has not been made for macOS.


What is in this folder
----------------------

  blitz.exe             Blitz for Windows (64-bit)
  settings.conf         your settings on Windows
  data\                 what Blitz remembers on Windows: window position,
                        undo history, files held back after a permanent
                        delete so that it can still be undone

  linux/blitz           Blitz for Linux (64-bit Intel / AMD)
  linux/settings.conf   your settings on Linux
  linux/data/           what Blitz remembers on Linux (appears after the
                        first start there)

  install.cmd           optional installer for Windows (see below), with
  install.ps1           the two scripts it uses
  uninstall.ps1
  linux/install.sh      optional installer for Linux (see below)
  linux/uninstall.sh
  linux/blitz.desktop   the menu entry the Linux installer adds
  blitz.svg             the icon the Linux installer adds

  README.txt            this file

Windows and Linux keep separate settings because folders are named
differently on the two systems (C:\Users\me and /home/me), so pinned and
recent folders cannot be shared.

Leave each settings.conf where it is, even when it is empty. That file lying
next to the program is what tells Blitz to keep everything in this folder.
Without it Blitz uses the usual places of the system instead
(%APPDATA%\blitz on Windows, ~/.config/blitz on Linux).

settings.conf is plain text and safe to edit by hand; the settings screen
(Ctrl+comma) edits the same file.

Short-lived temporary files, such as a file opened from inside an archive,
still go to the temporary folder of the system.


Installing (optional)
---------------------

You do not need this to use Blitz. Install it only if you want Blitz in the
Start menu or application menu of a computer, and "Open in Blitz" when you
right-click a folder. An installed copy is a second, separate copy: it keeps
its settings in the usual places of the system, not in this folder.

  Windows   Double-click install.cmd. It works for the current user and
            needs no administrator rights. It copies blitz.exe to
            %LOCALAPPDATA%\Programs\Blitz, adds a Start Menu shortcut and
            the "Open in Blitz" entry for folders.
            To remove it: Settings > Apps > Installed apps > Blitz >
            Uninstall.

  Linux     In a terminal, from this folder:
                sh linux/install.sh
            It copies the program to ~/.local/bin/blitz and adds the menu
            entry and the icon. Add --help to see the options.
            To remove it:
                sh linux/uninstall.sh


What it needs
-------------

  Windows   64-bit Windows. Made and tested on Windows 11.

  Linux     64-bit Intel / AMD, a desktop (X11 or Wayland) with OpenGL, and
            glibc 2.39 or newer: Ubuntu 24.04, Fedora 40, Debian 13, or
            later versions. On an older system the program does not start;
            build it from the source code there instead.


The keys worth knowing
----------------------

  Ctrl+comma       settings
  Ctrl+L           type a path
  Ctrl+F           search this folder (Enter also searches the subfolders)
  Ctrl+Shift+F     search the whole computer
  Ctrl+T, Ctrl+W   new tab, close tab
  F8               two panes side by side
  Space            preview pane
  Ctrl+Shift+T     terminal in the current folder
  Ctrl+Z           undo the last file operation
  Right-click      everything else: on a file, a folder, the empty space,
                   and on the entries and titles of the sidebar
