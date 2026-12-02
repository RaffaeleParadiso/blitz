#Requires -Version 5.1
<#
.SYNOPSIS
    Removes what install.ps1 set up for the current user.

.DESCRIPTION
    Removes the shortcuts, the "Open in Blitz" right-click entries, the
    "Installed apps" entry, blitz.exe and the install folder. If install.ps1
    made Blitz the default action for folders, the previous setting is put
    back (only if the setting still says Blitz).

    Your settings are kept unless -RemoveSettings is given.

.PARAMETER InstallDir
    The folder Blitz was installed to. Default: the folder recorded at install
    time (InstallLocation in the Installed apps entry), else
    %LOCALAPPDATA%\Programs\Blitz

.PARAMETER RegistryRoot
    Registry key that stands in for HKCU:\Software. Use the same value that
    was given to install.ps1 (only useful for testing).

.PARAMETER RemoveSettings
    Also delete %APPDATA%\blitz (settings, window state, undo history) and
    %LOCALAPPDATA%\blitz (temporary state).

.PARAMETER WhatIf
    Print every action instead of doing it. Nothing is changed.

.PARAMETER Pause
    Wait for Enter before the window closes. Used when started from
    "Installed apps", where the window would otherwise vanish at once.

.EXAMPLE
    .\uninstall.ps1

.EXAMPLE
    .\uninstall.ps1 -RemoveSettings -WhatIf
#>
[CmdletBinding()]
param(
    [string]$InstallDir = '',
    [string]$RegistryRoot = 'HKCU:\Software',
    [switch]$RemoveSettings,
    [switch]$WhatIf,
    [switch]$Pause
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'

# Second line of defence for -WhatIf: should a cmdlet that changes something
# ever be reached by mistake, PowerShell itself turns it into a no-op.
if ($WhatIf) { $WhatIfPreference = $true }

# ---------------------------------------------------------------- helpers ---

function Wait-ForEnter {
    if ($Pause) {
        try { Read-Host 'Press Enter to close' | Out-Null } catch { }
    }
}

function Stop-WithError([string]$Message) {
    Write-Host "ERROR: $Message"
    Wait-ForEnter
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

# True when $Path is $Folder itself or lies somewhere inside it.
function Test-IsInside([string]$Path, [string]$Folder) {
    if ([string]::IsNullOrEmpty($Path)) { return $false }
    $p = $Path.TrimEnd('\')
    $f = $Folder.TrimEnd('\')
    if ($p -ieq $f) { return $true }
    return $p.StartsWith("$f\", [System.StringComparison]::OrdinalIgnoreCase)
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

# Where a shortcut points, or $null if it cannot be read. Reading only.
function Get-ShortcutTarget([string]$LinkPath) {
    try {
        $shell = New-Object -ComObject WScript.Shell
        return [string]$shell.CreateShortcut($LinkPath).TargetPath
    } catch {
        return $null
    }
}

# Registry access goes through the .NET API (see install.ps1).
function Get-RegPath([string]$SubKey) {
    if ($script:RegBase) { return "$($script:RegBase)\$SubKey" }
    return $SubKey
}

function Test-RegKey([string]$SubKey) {
    $key = $script:RegHive.OpenSubKey((Get-RegPath $SubKey))
    if ($null -eq $key) { return $false }
    $key.Close()
    return $true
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

function Remove-RegValue([string]$SubKey, [string]$Name) {
    $key = $script:RegHive.OpenSubKey((Get-RegPath $SubKey), $true)
    if ($null -eq $key) { return }
    try { $key.DeleteValue($Name, $false) } finally { $key.Close() }
}

function Remove-RegKey([string]$SubKey) {
    $script:RegHive.DeleteSubKeyTree((Get-RegPath $SubKey), $false)
}

# Removes a key only if it holds no values and no subkeys.
function Remove-RegKeyIfEmpty([string]$SubKey) {
    $key = $script:RegHive.OpenSubKey((Get-RegPath $SubKey))
    if ($null -eq $key) { return }
    try { $empty = ($key.SubKeyCount -eq 0 -and $key.ValueCount -eq 0) } finally { $key.Close() }
    if ($empty) { $script:RegHive.DeleteSubKey((Get-RegPath $SubKey), $false) }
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

$uninstallKey = 'Microsoft\Windows\CurrentVersion\Uninstall\Blitz'

if ([string]::IsNullOrWhiteSpace($InstallDir)) {
    $recorded = Read-RegValue $uninstallKey 'InstallLocation'
    if (-not [string]::IsNullOrWhiteSpace($recorded)) {
        $InstallDir = [string]$recorded
    } else {
        $InstallDir = Join-Path $env:LOCALAPPDATA 'Programs\Blitz'
    }
}
$InstallDir = Get-FullPath $InstallDir
$exe = Join-Path $InstallDir 'blitz.exe'
$uninstallScript = Join-Path $InstallDir 'uninstall.ps1'

Write-Host "Removing Blitz from $InstallDir"
if ($WhatIf) { Write-Host 'What-if mode: the actions below are only listed, nothing is changed.' }

# Check this before touching anything, so a failed run leaves a working install.
if (Test-FileLocked $exe) {
    Stop-WithError "$exe is in use. Blitz seems to be running: close every Blitz window and run this script again. Nothing was changed."
}

# -------------------------------------------------------------- shortcuts ---

$links = @(
    @{ Name = 'Start Menu shortcut'; Path = (Join-Path $env:APPDATA 'Microsoft\Windows\Start Menu\Programs\Blitz.lnk') },
    @{ Name = 'Desktop shortcut'; Path = (Join-Path ([Environment]::GetFolderPath('DesktopDirectory')) 'Blitz.lnk') }
)
foreach ($link in $links) {
    $linkPath = $link.Path
    if (-not (Test-Path -LiteralPath $linkPath -PathType Leaf)) {
        Write-Host "$($link.Name): none found."
        continue
    }
    # Only remove a shortcut that points at this installation.
    $target = Get-ShortcutTarget $linkPath
    if ($null -ne $target -and $target -ieq $exe) {
        Invoke-Step "Remove $($link.Name.ToLower()) $linkPath" {
            Remove-Item -LiteralPath $linkPath -Force
        }
    } else {
        Write-Host "$($link.Name): $linkPath points somewhere else ($target), left alone."
    }
}

# ------------------------------------------------------ right-click menu ---

$shellKey = 'Classes\Directory\shell'
$backgroundShellKey = 'Classes\Directory\Background\shell'

foreach ($sub in @("$shellKey\Blitz", "$backgroundShellKey\Blitz")) {
    if (Test-RegKey $sub) {
        Invoke-Step "Remove right-click menu entry $regShown\$sub" {
            Remove-RegKey $sub
        }
    } else {
        Write-Host "Right-click menu entry $regShown\$sub`: none found."
    }
}

# ------------------------------------------------ default folder handler ---

$installerKey = 'Blitz\Installer'
$wasSet = Read-RegValue $installerKey 'PreviousFolderVerbWasSet'
$currentVerb = Read-RegValue $shellKey ''

if ($null -ne $wasSet) {
    if ($currentVerb -eq 'Blitz') {
        if ([int]$wasSet -eq 1) {
            $previous = [string](Read-RegValue $installerKey 'PreviousFolderVerb')
            Invoke-Step "Restore the previous default action for folders ('$previous') in $regShown\$shellKey" {
                Write-RegValue $shellKey '' $previous
            }
        } else {
            Invoke-Step "Restore the default action for folders: delete the default value of $regShown\$shellKey (it was not set before)" {
                Remove-RegValue $shellKey ''
            }
        }
    } else {
        Write-Host "Default action for folders: no longer set to Blitz (someone changed it since), left alone."
    }
} elseif ($currentVerb -eq 'Blitz') {
    Write-Host "NOTE: the default action for folders ($regShown\$shellKey) says Blitz, but this installer has no record of setting it, so it was left alone."
    Write-Host '      Delete that default value by hand if double-clicking a folder misbehaves.'
}

if (Test-RegKey $installerKey) {
    Invoke-Step "Remove installer record $regShown\$installerKey" {
        Remove-RegKey $installerKey
    }
}

# --------------------------------------------------- uninstall information ---

if (Test-RegKey $uninstallKey) {
    Invoke-Step "Remove the Installed apps entry $regShown\$uninstallKey" {
        Remove-RegKey $uninstallKey
    }
} else {
    Write-Host "Installed apps entry $regShown\$uninstallKey`: none found."
}

# Tidy up keys that are left completely empty (they have no effect either way).
if (-not $WhatIf) {
    foreach ($sub in @($backgroundShellKey, 'Classes\Directory\Background', $shellKey, 'Classes\Directory', 'Blitz')) {
        Remove-RegKeyIfEmpty $sub
    }
}

# ----------------------------------------------------- files and folder ---

if (-not (Test-Path -LiteralPath $InstallDir -PathType Container)) {
    Write-Host "Install folder $InstallDir`: not found, nothing to remove."
} else {
    if (Test-Path -LiteralPath $exe -PathType Leaf) {
        Invoke-Step "Remove $exe" {
            Remove-Item -LiteralPath $exe -Force
        }
    }

    # A folder cannot be removed while this script runs from it, or while it is
    # the current folder. In that case a hidden helper removes it a few seconds
    # after this script has exited. A path with % or " cannot be handed to
    # cmd.exe safely, so that rare case is tried directly instead.
    $runningInside = (Test-IsInside $PSScriptRoot $InstallDir) -or (Test-IsInside (Get-Location).ProviderPath $InstallDir)
    $canSchedule = ($InstallDir -notmatch '[%"]')

    if ($runningInside -and $canSchedule) {
        Invoke-Step "Schedule removal of $InstallDir for a few seconds after this script exits (it is running from inside that folder; files Blitz did not install are kept)" {
            if (Test-IsInside (Get-Location).ProviderPath $InstallDir) { Set-Location -LiteralPath $env:TEMP }
            # rmdir without /s only removes an empty folder, so files that are
            # not ours are never deleted.
            $commands = 'ping -n 4 127.0.0.1 >nul & del /f /q "{0}" & rmdir "{1}"' -f $uninstallScript, $InstallDir
            Start-Process -FilePath $env:ComSpec -ArgumentList ('/d /s /c "{0}"' -f $commands) -WindowStyle Hidden -WorkingDirectory $env:TEMP
        }
    } else {
        if (Test-Path -LiteralPath $uninstallScript -PathType Leaf) {
            Invoke-Step "Remove $uninstallScript" {
                Remove-Item -LiteralPath $uninstallScript -Force
            }
        }
        $leftovers = @(Get-ChildItem -LiteralPath $InstallDir -Force | Where-Object { $_.Name -ne 'blitz.exe' -and $_.Name -ne 'uninstall.ps1' })
        if ($leftovers.Count -eq 0) {
            Invoke-Step "Remove folder $InstallDir" {
                if (Test-IsInside (Get-Location).ProviderPath $InstallDir) { Set-Location -LiteralPath $env:TEMP }
                Remove-Item -LiteralPath $InstallDir -Force
            }
        } else {
            Write-Host "Folder $InstallDir kept: it still holds $($leftovers.Count) item(s) that Blitz did not install."
        }
    }
}

# --------------------------------------------------------------- settings ---

$settingsDirs = @()
if ($env:APPDATA) { $settingsDirs += (Join-Path $env:APPDATA 'blitz') }
if ($env:LOCALAPPDATA) { $settingsDirs += (Join-Path $env:LOCALAPPDATA 'blitz') }

if ($RemoveSettings) {
    foreach ($dir in $settingsDirs) {
        if (Test-Path -LiteralPath $dir -PathType Container) {
            Invoke-Step "Remove settings folder $dir" {
                Remove-Item -LiteralPath $dir -Recurse -Force
            }
        } else {
            Write-Host "Settings folder $dir`: none found."
        }
    }
} else {
    Write-Host "Your settings were kept: $($settingsDirs -join ' and ')"
    Write-Host 'Run uninstall.ps1 -RemoveSettings to delete them too, or delete those folders by hand.'
}

# ------------------------------------------------------------------- done ---

if ($WhatIf) {
    Write-Host 'What-if mode: nothing was changed.'
} else {
    Write-Host 'Done. Blitz was removed.'
}
Wait-ForEnter
