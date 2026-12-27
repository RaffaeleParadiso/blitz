Blitz {version} for Windows (64-bit)
=================================

A fast file explorer. This folder is all of it: one program file, an
optional installer and the licences.


Start it
--------

Double-click blitz.exe. Nothing has to be installed.

The program is not signed, so the first start may show "Windows protected
your PC". Choose "More info", then "Run anyway".

Windows 10 or 11 is needed. No graphics card is needed.


Install it (optional)
---------------------

Double-click install.cmd. It works for the current user and needs no
administrator rights. It copies blitz.exe to %LOCALAPPDATA%\Programs\Blitz,
adds a Start Menu shortcut and "Open in Blitz" when you right-click a folder.

To remove it: Settings > Apps > Installed apps > Blitz > Uninstall.

To update later, download the newer version and run its install.cmd.
Blitz does not update itself.


Carry it around (optional)
--------------------------

Create an empty file named settings.conf next to blitz.exe. From then on
Blitz keeps its settings and everything it remembers in this folder, and
the folder can be moved to another disk or a USB stick as a whole. Without
that file, settings are kept in %APPDATA%\blitz.


What is in this folder
----------------------

  blitz.exe                   Blitz
  install.cmd                 the optional installer, with the two scripts
  install.ps1                 it uses
  uninstall.ps1
  README.txt                  this file
  LICENSE.txt                 the licence of Blitz (MIT)
  THIRD-PARTY-LICENSES.txt    the licences of the libraries built into it


More
----

The manual, the source and newer versions:
https://github.com/RaffaeleParadiso/blitz
