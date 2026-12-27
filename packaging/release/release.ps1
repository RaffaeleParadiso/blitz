<#
.SYNOPSIS
    Builds, tests and packages Blitz for Windows and Linux, and can publish
    the result as a release on GitHub.

.DESCRIPTION
    Run on Windows, from anywhere:

        powershell -ExecutionPolicy Bypass -File packaging\release\release.ps1

    The Windows program is built here; the Linux program is built inside WSL
    by build-linux.sh. The packages and SHA256SUMS.txt end up in
    target\packages. The version is the one in Cargo.toml: raise it there,
    and commit, before making a release.

    Nothing leaves this computer unless -Publish is given. With it, the script
    first makes sure that everything is committed and pushed and that the
    version has not been released yet, then creates the tag v<version> and the
    release with the GitHub command line program (gh).

    Needs: cargo, python, and for Linux a WSL distribution with cargo and
    python3. Publishing also needs gh, signed in.

.PARAMETER Distro
    The WSL distribution to build the Linux program in. Default: the default
    distribution of WSL.

.PARAMETER SkipLinux
    Make the Windows package only.

.PARAMETER SkipTests
    Do not run the tests before packaging.

.PARAMETER Publish
    Create the tag and the release on GitHub and upload the packages.

.PARAMETER Notes
    A Markdown file with the text of the release. Without it GitHub writes
    the notes from the commits since the last release.

.PARAMETER Draft
    With -Publish: create the release as a draft, to look at it first.

.EXAMPLE
    powershell -ExecutionPolicy Bypass -File packaging\release\release.ps1 -Publish -Notes notes.md
#>
param(
    [string]$Distro = '',
    [switch]$SkipLinux,
    [switch]$SkipTests,
    [switch]$Publish,
    [string]$Notes = '',
    [switch]$Draft
)

$ErrorActionPreference = 'Stop'
$repository = Split-Path -Parent (Split-Path -Parent $PSScriptRoot)
$out = Join-Path $repository 'target\packages'

function Step([string]$text) { Write-Host ''; Write-Host "== $text ==" }

# Runs a program and stops when it fails. Programs write their progress to
# the error stream, which must not count as a failure.
function Run([string]$program, [string[]]$arguments) {
    $before = $ErrorActionPreference
    $ErrorActionPreference = 'Continue'
    try { & $program @arguments } finally { $ErrorActionPreference = $before }
    if ($LASTEXITCODE -ne 0) { throw "$program $($arguments -join ' ') failed (exit code $LASTEXITCODE)." }
}

function Read-Git([string[]]$arguments) {
    $answer = & git -C $repository @arguments
    if ($LASTEXITCODE -ne 0) { throw "git $($arguments -join ' ') failed." }
    return (@($answer) -join "`n").Trim()
}

Push-Location $repository
try {
    $version = ((cargo metadata --format-version 1 --locked --no-deps | ConvertFrom-Json).packages | Where-Object { $_.name -eq 'blitz' }).version
    if (-not $version) { throw 'Could not read the version from Cargo.toml.' }
    $tag = "v$version"
    Write-Host "Blitz $version"

    if ($Notes -and -not (Test-Path -LiteralPath $Notes -PathType Leaf)) { throw "Cannot find the notes file $Notes." }

    if ($Publish) {
        # Found out before the long part, not after it.
        Step 'Checking that this can be published'
        if (-not (Get-Command gh -ErrorAction SilentlyContinue)) { throw 'gh, the GitHub command line program, is not installed.' }
        if (Read-Git @('status', '--porcelain')) { throw 'There are changes that are not committed. Commit them first: a release is made from a commit.' }
        Run 'git' @('-C', $repository, 'fetch', '--quiet', '--tags', 'origin')
        $branch = Read-Git @('rev-parse', '--abbrev-ref', 'HEAD')
        $head = Read-Git @('rev-parse', 'HEAD')
        $pushed = Read-Git @('rev-parse', "origin/$branch")
        if ($head -ne $pushed) { throw "The branch $branch is not the same here and on GitHub. Push it first." }
        if (Read-Git @('tag', '--list', $tag)) { throw "Version $version has been released already (the tag $tag exists). Raise the version in Cargo.toml first." }
        Write-Host "  $branch at $($head.Substring(0, 7)), pushed; $tag is free."
    }

    # Packages of this version from an earlier run must not be mixed in.
    if (Test-Path -LiteralPath $out) {
        Get-ChildItem -LiteralPath $out -File | Where-Object { $_.Name -like "blitz-$version-*" -or $_.Name -eq 'SHA256SUMS.txt' } | Remove-Item -Force
    }

    Step 'Building for Windows'
    Run 'cargo' @('build', '--release', '--locked')
    if (-not $SkipTests) {
        Step 'Testing on Windows'
        Run 'cargo' @('test', '--release', '--locked')
    }
    Step 'Packaging for Windows'
    Run 'python' @('-I', (Join-Path $PSScriptRoot 'package.py'), '--out', $out)

    if (-not $SkipLinux) {
        if (-not (Get-Command wsl -ErrorAction SilentlyContinue)) { throw 'WSL is not installed. Use -SkipLinux, or run build-linux.sh on a Linux computer.' }
        $inside = @()
        if ($Distro) { $inside = @('-d', $Distro) }
        # The same folders, as the Linux side names them.
        $drive = $repository.Substring(0, 1).ToLower()
        $linuxRepository = "/mnt/$drive" + ($repository.Substring(2) -replace '\\', '/')
        $linuxArguments = @('sh', "$linuxRepository/packaging/release/build-linux.sh", '--out', "$linuxRepository/target/packages")
        if ($SkipTests) { $linuxArguments += '--skip-tests' }
        Run 'wsl' ($inside + @('--') + $linuxArguments)
    }

    Step 'Packages'
    $packages = @(Get-ChildItem -LiteralPath $out -File | Where-Object { $_.Name -like "blitz-$version-*" } | Sort-Object Name -Descending)
    $sums = Join-Path $out 'SHA256SUMS.txt'
    foreach ($package in $packages) { Write-Host ('  {0}  ({1:N1} MB)' -f $package.FullName, ($package.Length / 1MB)) }
    Get-Content -LiteralPath $sums | ForEach-Object { Write-Host "  $_" }
    $expected = 1
    if (-not $SkipLinux) { $expected = 2 }
    if ($packages.Count -ne $expected) { throw "Expected $expected package(s) in $out, found $($packages.Count)." }

    if (-not $Publish) {
        Write-Host ''
        Write-Host 'Nothing was published. Run again with -Publish to create the release on GitHub.'
        return
    }

    Step "Publishing $tag"
    $create = @('release', 'create', $tag, '--target', $head, '--title', "Blitz $version")
    if ($Notes) { $create += @('--notes-file', (Resolve-Path -LiteralPath $Notes).Path) } else { $create += '--generate-notes' }
    if ($Draft) { $create += '--draft' }
    $create += @($packages | ForEach-Object { $_.FullName })
    $create += $sums
    Run 'gh' $create
    Run 'git' @('-C', $repository, 'fetch', '--quiet', '--tags', 'origin')
} catch {
    Write-Host ''
    Write-Host "ERROR: $($_.Exception.Message)" -ForegroundColor Red
    exit 1
} finally {
    Pop-Location
}
