#Requires -Version 5.1
<#
.SYNOPSIS
    Installs Blitz for the current user. No administrator rights are needed.

.DESCRIPTION
    Copies blitz.exe to a per-user folder, adds a Start Menu shortcut, adds
    "Open in Blitz" to the right-click menu of folders, and registers an entry
    under "Installed apps" so Blitz can be removed again. Everything is written
    to the current user's profile and the current user's part of the registry.

    Run uninstall.ps1 (a copy is placed next to the installed blitz.exe) to
    undo all of it.

.PARAMETER Source
    The blitz.exe to install. Default: ..\..\target\release\blitz.exe relative
    to this script (where "cargo build --release" puts it), or a blitz.exe that
    lies next to this script.

.PARAMETER InstallDir
    Where to install. Default: %LOCALAPPDATA%\Programs\Blitz

.PARAMETER NoStartMenu
    Do not create the Start Menu shortcut.

.PARAMETER DesktopShortcut
    Also create a shortcut on the desktop.

.PARAMETER NoContextMenu
    Do not add "Open in Blitz" to the right-click menu of folders.

.PARAMETER DefaultFolderHandler
    Make Blitz the program that opens when a folder is double-clicked.
    The previous setting is saved and uninstall.ps1 puts it back.

.PARAMETER WhatIf
    Print every action instead of doing it. Nothing is changed.

.PARAMETER RegistryRoot
    Registry key that stands in for HKCU:\Software. Only useful for testing
    against a throwaway key. Must start with HKCU:\ or HKLM:\.

.EXAMPLE
    .\install.ps1

.EXAMPLE
    .\install.ps1 -DesktopShortcut -WhatIf
#>
[CmdletBinding()]
param(
    # Empty means ..\..\target\release\blitz.exe relative to this script. The
    # default is worked out further down because $PSScriptRoot is still empty
    # here when the script is started with "powershell -File".
    [string]$Source = '',
    [string]$InstallDir = (Join-Path $env:LOCALAPPDATA 'Programs\Blitz'),
    [switch]$NoStartMenu,
    [switch]$DesktopShortcut,
    [switch]$NoContextMenu,
    [switch]$DefaultFolderHandler,
    [switch]$WhatIf,
    [string]$RegistryRoot = 'HKCU:\Software'
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'

# Second line of defence for -WhatIf: should a cmdlet that changes something
# ever be reached by mistake, PowerShell itself turns it into a no-op.
if ($WhatIf) { $WhatIfPreference = $true }

# ---------------------------------------------------------------- helpers ---

function Stop-WithError([string]$Message) {
    Write-Host "ERROR: $Message"
    exit 1
}

# Prints the action; runs it unless -WhatIf was given.
function Invoke-Step([string]$Message, [scriptblock]$Action) {
    if ($WhatIf) {
        Write-Host "[what-if] $Message"
        return
    }
    Write-Host $Message
    & $Action | Out-Null
}

function Get-FullPath([string]$Path) {
    $full = $ExecutionContext.SessionState.Path.GetUnresolvedProviderPathFromPSPath($Path)
    $full = [System.IO.Path]::GetFullPath($full)
    if ($full.Length -gt 3) { $full = $full.TrimEnd('\') }
    return $full
}

# True when the file exists and another program holds it open (a running exe).
function Test-FileLocked([string]$Path) {
    if (-not (Test-Path -LiteralPath $Path -PathType Leaf)) { return $false }
    try {
        $stream = [System.IO.File]::Open($Path, [System.IO.FileMode]::Open, [System.IO.FileAccess]::ReadWrite, [System.IO.FileShare]::None)
        $stream.Close()
        return $false
    } catch {
        return ($_.Exception.GetBaseException() -is [System.IO.IOException])
    }
}

function New-Shortcut([string]$LinkPath, [string]$Target, [string]$WorkDir) {
    $shell = New-Object -ComObject WScript.Shell
    $link = $shell.CreateShortcut($LinkPath)
    $link.TargetPath = $Target
    $link.WorkingDirectory = $WorkDir
    $link.IconLocation = "$Target,0"
    $link.Description = 'Blitz file explorer'
    $link.Save()
}

# Registry access goes through the .NET API: CreateSubKey opens a key or
# creates it (with any missing parents) and never disturbs what is there.
function Get-RegPath([string]$SubKey) {
    if ($script:RegBase) { return "$($script:RegBase)\$SubKey" }
    return $SubKey
}

function Read-RegValue([string]$SubKey, [string]$Name) {
    $key = $script:RegHive.OpenSubKey((Get-RegPath $SubKey))
    if ($null -eq $key) { return $null }
    try { return $key.GetValue($Name, $null) } finally { $key.Close() }
}

function Write-RegValue([string]$SubKey, [string]$Name, $Value, [string]$Kind = 'String') {
    $key = $script:RegHive.CreateSubKey((Get-RegPath $SubKey))
    try { $key.SetValue($Name, $Value, [Microsoft.Win32.RegistryValueKind]$Kind) } finally { $key.Close() }
}

# ------------------------------------------------------------- parameters ---

$rootMatch = [regex]::Match($RegistryRoot.Trim(), '^(HKCU|HKEY_CURRENT_USER|HKLM|HKEY_LOCAL_MACHINE):?(?:\\(.*))?$', [System.Text.RegularExpressions.RegexOptions]::IgnoreCase)
if (-not $rootMatch.Success) {
    Stop-WithError "-RegistryRoot must start with HKCU:\ or HKLM:\ (got '$RegistryRoot')."
}
if ($rootMatch.Groups[1].Value -match '^(HKCU|HKEY_CURRENT_USER)$') {
    $script:RegHive = [Microsoft.Win32.Registry]::CurrentUser
    $regShown = 'HKCU:'
} else {
    $script:RegHive = [Microsoft.Win32.Registry]::LocalMachine
    $regShown = 'HKLM:'
}
$script:RegBase = $rootMatch.Groups[2].Value.Trim('\')
if ($script:RegBase) { $regShown = "$regShown\$($script:RegBase)" }
$defaultRegistryRoot = ($regShown -eq 'HKCU:\Software')

if ($DefaultFolderHandler -and $NoContextMenu) {
    Stop-WithError '-DefaultFolderHandler needs the "Open in Blitz" menu entry, so it cannot be combined with -NoContextMenu.'
}

# Without an explicit -Source, also accept a blitz.exe lying next to this script
# (handy when the scripts are shipped in a zip together with the program).
if ([string]::IsNullOrWhiteSpace($Source)) {
    $Source = Join-Path $PSScriptRoot '..\..\target\release\blitz.exe'
    $beside = Join-Path $PSScriptRoot 'blitz.exe'
    if (-not (Test-Path -LiteralPath $Source -PathType Leaf) -and (Test-Path -LiteralPath $beside -PathType Leaf)) {
        $Source = $beside
    }
}

$Source = Get-FullPath $Source
$InstallDir = Get-FullPath $InstallDir
$exe = Join-Path $InstallDir 'blitz.exe'
$uninstallSource = Join-Path $PSScriptRoot 'uninstall.ps1'
$uninstallTarget = Join-Path $InstallDir 'uninstall.ps1'

if (-not (Test-Path -LiteralPath $Source -PathType Leaf)) {
    Stop-WithError "Cannot find $Source. Build Blitz first with 'cargo build --release', or pass -Source <path to blitz.exe>."
}
if (-not (Test-Path -LiteralPath $uninstallSource -PathType Leaf)) {
    Stop-WithError "Cannot find $uninstallSource. It has to lie next to install.ps1."
}

$sourceIsTarget = ($Source -ieq $exe)
if (-not $sourceIsTarget -and (Test-FileLocked $exe)) {
    Stop-WithError "$exe is in use, so it cannot be replaced. Blitz seems to be running: close every Blitz window and run this script again. Nothing was changed."
}

$version = $null
try { $version = (Get-Item -LiteralPath $Source).VersionInfo.FileVersion } catch { $version = $null }
if ([string]::IsNullOrWhiteSpace($version)) { $version = '0.1.0' }
# Some programs append a build label ("1.2.3.4 (label)"); keep the number only.
$version = ($version.Trim() -split '\s+')[0]

$startMenuLink = Join-Path $env:APPDATA 'Microsoft\Windows\Start Menu\Programs\Blitz.lnk'
$desktopLink = Join-Path ([Environment]::GetFolderPath('DesktopDirectory')) 'Blitz.lnk'

Write-Host "Installing Blitz $version for $env:USERNAME"
if ($WhatIf) { Write-Host 'What-if mode: the actions below are only listed, nothing is changed.' }

# ------------------------------------------------------- 1. program file ---

if ($sourceIsTarget) {
    Write-Host "$exe is already in place, not copying."
} else {
    Invoke-Step "Copy $Source to $exe" {
        [System.IO.Directory]::CreateDirectory($InstallDir)
        try {
            [System.IO.File]::Copy($Source, $exe, $true)
        } catch {
            if (Test-FileLocked $exe) {
                Stop-WithError "$exe is in use, so it cannot be replaced. Close every Blitz window and run this script again."
            }
            throw
        }
    }
}

# ----------------------------------------------------------- 2. shortcuts ---

if ($NoStartMenu) {
    Write-Host 'Start Menu shortcut: skipped (-NoStartMenu).'
} else {
    Invoke-Step "Create Start Menu shortcut $startMenuLink" {
        [System.IO.Directory]::CreateDirectory((Split-Path -Parent $startMenuLink))
        New-Shortcut $startMenuLink $exe $InstallDir
    }
}

if ($DesktopShortcut) {
    Invoke-Step "Create desktop shortcut $desktopLink" {
        New-Shortcut $desktopLink $exe $InstallDir
    }
}

# -------------------------------------------------- 3. right-click menu ---

$verbKey = 'Classes\Directory\shell\Blitz'
$backgroundKey = 'Classes\Directory\Background\shell\Blitz'

if ($NoContextMenu) {
    Write-Host 'Right-click menu entries: skipped (-NoContextMenu).'
} else {
    Invoke-Step "Add ""Open in Blitz"" to the right-click menu of folders ($regShown\$verbKey)" {
        Write-RegValue $verbKey '' 'Open in Blitz'
        Write-RegValue $verbKey 'Icon' $exe
        Write-RegValue "$verbKey\command" '' ('"{0}" "%1"' -f $exe)
    }
    Invoke-Step "Add ""Open in Blitz"" to the right-click menu of a folder's background ($regShown\$backgroundKey)" {
        Write-RegValue $backgroundKey '' 'Open in Blitz'
        Write-RegValue $backgroundKey 'Icon' $exe
        Write-RegValue "$backgroundKey\command" '' ('"{0}" "%V"' -f $exe)
    }
}

# ------------------------------------------- 4. default folder handler ---

$shellKey = 'Classes\Directory\shell'
$installerKey = 'Blitz\Installer'

if ($DefaultFolderHandler) {
    $currentVerb = Read-RegValue $shellKey ''
    $alreadySaved = ($null -ne (Read-RegValue $installerKey 'PreviousFolderVerbWasSet'))

    if ($alreadySaved) {
        Write-Host "The previous double-click setting is already saved in $regShown\$installerKey, keeping that record."
    } else {
        # PreviousFolderVerbWasSet = 0 is the marker for "there was no value":
        # uninstall then deletes the value again instead of writing an empty one.
        $wasSet = 1
        $previous = [string]$currentVerb
        if ($null -eq $currentVerb -or $currentVerb -eq 'Blitz') {
            $wasSet = 0
            $previous = ''
        }
        if ($wasSet -eq 1) { $describe = "'$previous'" } else { $describe = 'not set' }
        Invoke-Step "Save the previous double-click setting ($describe) in $regShown\$installerKey" {
            Write-RegValue $installerKey 'PreviousFolderVerb' $previous
            Write-RegValue $installerKey 'PreviousFolderVerbWasSet' $wasSet 'DWord'
        }
    }

    Invoke-Step "Make Blitz the default action for folders (default value of $regShown\$shellKey = Blitz)" {
        Write-RegValue $shellKey '' 'Blitz'
    }
    Write-Host 'NOTE: -DefaultFolderHandler changes what double-clicking a folder does: it opens in Blitz instead of Explorer.'
    Write-Host '      Explorer is still there: right-click a folder and choose Open.'
    Write-Host "      To undo: run uninstall.ps1, or delete the default value of $regShown\$shellKey (or set it back to the saved one)."
}

# ------------------------------------------- 5. uninstall information ---

$uninstallKey = 'Microsoft\Windows\CurrentVersion\Uninstall\Blitz'
$uninstallCommand = 'powershell.exe -NoProfile -ExecutionPolicy Bypass -File "{0}"' -f $uninstallTarget
if (-not $defaultRegistryRoot) {
    $uninstallCommand = '{0} -RegistryRoot "{1}"' -f $uninstallCommand, $regShown
}
$sizeKb = [int][Math]::Ceiling((Get-Item -LiteralPath $Source).Length / 1KB)

if ($uninstallSource -ieq $uninstallTarget) {
    Write-Host "$uninstallTarget is already in place, not copying."
} else {
    Invoke-Step "Copy uninstall.ps1 to $uninstallTarget" {
        [System.IO.Directory]::CreateDirectory($InstallDir)
        [System.IO.File]::Copy($uninstallSource, $uninstallTarget, $true)
    }
}

Invoke-Step "Register Blitz under Installed apps ($regShown\$uninstallKey)" {
    Write-RegValue $uninstallKey 'DisplayName' 'Blitz'
    Write-RegValue $uninstallKey 'DisplayVersion' $version
    Write-RegValue $uninstallKey 'Publisher' 'Blitz'
    Write-RegValue $uninstallKey 'InstallLocation' $InstallDir
    Write-RegValue $uninstallKey 'DisplayIcon' $exe
    Write-RegValue $uninstallKey 'UninstallString' "$uninstallCommand -Pause"
    Write-RegValue $uninstallKey 'QuietUninstallString' $uninstallCommand
    Write-RegValue $uninstallKey 'InstallDate' (Get-Date -Format 'yyyyMMdd')
    Write-RegValue $uninstallKey 'EstimatedSize' $sizeKb 'DWord'
    Write-RegValue $uninstallKey 'NoModify' 1 'DWord'
    Write-RegValue $uninstallKey 'NoRepair' 1 'DWord'
}

# ------------------------------------------------------------------ done ---

if ($WhatIf) {
    Write-Host 'What-if mode: nothing was changed.'
} else {
    Write-Host "Done. Blitz is installed in $InstallDir"
    if (-not $NoStartMenu) { Write-Host 'Start it from the Start Menu, or right-click a folder and choose "Open in Blitz".' }
    Write-Host "To remove it: Settings > Apps > Installed apps > Blitz, or run $uninstallTarget"
}
