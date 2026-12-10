<#
.SYNOPSIS
    Puts together, or updates, a Blitz folder that can be carried around:
    the programs for Windows and Linux, the installers and a README.

.DESCRIPTION
    Everything is copied from this repository. Settings and remembered data
    already in the folder (settings.conf, data, linux\settings.conf,
    linux\data) are never touched; an empty settings.conf is created where
    there is none, because that file is what makes Blitz keep everything in
    the folder.

    Close Blitz first if it is running from the folder.

.PARAMETER Folder
    The folder to fill. Default: Blitz on the desktop.

.PARAMETER Exe
    The Windows program. Default: target\release\blitz.exe of this repository.

.PARAMETER LinuxBinary
    The Linux program, for example the build made inside WSL:
    \\wsl.localhost\Ubuntu\home\me\.cache\blitz-target\release\blitz
    Without it, the Linux program already in the folder is left as it is.

.EXAMPLE
    powershell -ExecutionPolicy Bypass -File packaging\portable\assemble.ps1 -LinuxBinary \\wsl.localhost\Ubuntu\home\me\.cache\blitz-target\release\blitz
#>
param(
    [string]$Folder = '',
    [string]$Exe = '',
    [string]$LinuxBinary = ''
)

$ErrorActionPreference = 'Stop'
$packaging = Split-Path -Parent $PSScriptRoot
$repository = Split-Path -Parent $packaging
if (-not $Folder) { $Folder = Join-Path ([Environment]::GetFolderPath('Desktop')) 'Blitz' }
if (-not $Exe) { $Exe = Join-Path $repository 'target\release\blitz.exe' }

if (-not (Test-Path -LiteralPath $Exe -PathType Leaf)) {
    throw "Cannot find $Exe. Build Blitz first with 'cargo build --release', or pass -Exe."
}
if ($LinuxBinary -and -not (Test-Path -LiteralPath $LinuxBinary -PathType Leaf)) {
    throw "Cannot find the Linux program $LinuxBinary."
}

$linux = Join-Path $Folder 'linux'
New-Item -ItemType Directory -Force -Path $Folder, $linux | Out-Null

# A running blitz.exe cannot be replaced: find out before changing anything.
$target = Join-Path $Folder 'blitz.exe'
if (Test-Path -LiteralPath $target) {
    try {
        $stream = [System.IO.File]::Open($target, 'Open', 'ReadWrite', 'None')
        $stream.Close()
    } catch {
        throw "Blitz is running from $Folder. Close it and run this script again."
    }
}

function Copy-File([string]$From, [string]$To) {
    Copy-Item -LiteralPath $From -Destination $To -Force
    Write-Host "  $To"
}

# Text files for Linux must have Linux line ends, whatever the checkout has.
function Copy-LinuxText([string]$From, [string]$To) {
    $text = [System.IO.File]::ReadAllText($From) -replace "`r`n", "`n"
    [System.IO.File]::WriteAllText($To, $text)
    Write-Host "  $To"
}

Write-Host "Blitz folder: $Folder"
Copy-File $Exe $target
Copy-File (Join-Path $PSScriptRoot 'README.txt') (Join-Path $Folder 'README.txt')
Copy-File (Join-Path $PSScriptRoot 'install.cmd') (Join-Path $Folder 'install.cmd')
Copy-File (Join-Path $packaging 'windows\install.ps1') (Join-Path $Folder 'install.ps1')
Copy-File (Join-Path $packaging 'windows\uninstall.ps1') (Join-Path $Folder 'uninstall.ps1')
Copy-File (Join-Path $packaging 'blitz.svg') (Join-Path $Folder 'blitz.svg')
foreach ($name in 'install.sh', 'uninstall.sh', 'blitz.desktop') {
    Copy-LinuxText (Join-Path $packaging "linux\$name") (Join-Path $linux $name)
}
if ($LinuxBinary) {
    Copy-File $LinuxBinary (Join-Path $linux 'blitz')
} elseif (Test-Path -LiteralPath (Join-Path $linux 'blitz')) {
    Write-Host "  (the Linux program in the folder was left as it is: no -LinuxBinary given)"
} else {
    Write-Host "  (no Linux program: pass -LinuxBinary to add it)"
}

# The file that makes each program keep its settings beside itself.
foreach ($settings in (Join-Path $Folder 'settings.conf'), (Join-Path $linux 'settings.conf')) {
    if (-not (Test-Path -LiteralPath $settings)) {
        New-Item -ItemType File -Path $settings | Out-Null
        Write-Host "  $settings (new, empty)"
    }
}
Write-Host "Done."
