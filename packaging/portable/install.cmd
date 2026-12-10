@echo off
rem Installs Blitz on this PC for the current user. No administrator rights
rem are needed. It runs install.ps1, which lies next to this file and takes
rem the blitz.exe next to it. Options given here are passed on, for example:
rem     install.cmd -WhatIf
powershell -NoProfile -ExecutionPolicy Bypass -File "%~dp0install.ps1" %*
echo.
pause
