<#
.SYNOPSIS
    Excludes the Rust build directory from Microsoft Defender's real-time scan.

.DESCRIPTION
    Linking this project produces a 70 GB+ `target` tree of memory-mapped object
    files. A real-time scanner walking that tree while `link.exe` is faulting
    pages out of it makes the read fail, and the link dies with
    STATUS_IN_PAGE_ERROR (0xc0000006) or a bare exit code. It is intermittent,
    it succeeds on retry with a byte-identical tree, and it wasted enough of
    this project's build time to be worth a script.

    Idempotent: running it twice is a no-op. Requires elevation, and will ask
    for it once rather than on every build.

.EXAMPLE
    npm run setup:build-env
#>

[CmdletBinding()]
param(
    # Remove the exclusion instead of adding it.
    [switch]$Remove
)

$ErrorActionPreference = 'Stop'

$target = Join-Path (Split-Path $PSScriptRoot -Parent) 'src-tauri\target'

function Test-Elevated {
    $identity = [Security.Principal.WindowsIdentity]::GetCurrent()
    (New-Object Security.Principal.WindowsPrincipal $identity).IsInRole(
        [Security.Principal.WindowsBuiltInRole]::Administrator
    )
}

if (-not (Test-Elevated)) {
    Write-Host "Defender exclusions need administrator rights; re-launching elevated." -ForegroundColor Yellow
    $arguments = @(
        '-NoProfile'
        '-ExecutionPolicy', 'Bypass'
        '-File', "`"$PSCommandPath`""
    )
    if ($Remove) { $arguments += '-Remove' }

    $process = Start-Process -FilePath 'powershell.exe' -ArgumentList $arguments -Verb RunAs -Wait -PassThru
    exit $process.ExitCode
}

try {
    $existing = (Get-MpPreference).ExclusionPath
} catch {
    Write-Host "Microsoft Defender is not available on this machine." -ForegroundColor Yellow
    Write-Host "If you use another scanner, exclude this path by hand:" -ForegroundColor Yellow
    Write-Host "  $target"
    exit 0
}

$present = $existing -and ($existing -contains $target)

if ($Remove) {
    if (-not $present) {
        Write-Host "Not excluded; nothing to remove." -ForegroundColor Green
        exit 0
    }
    Remove-MpPreference -ExclusionPath $target
    Write-Host "Removed the exclusion for:" -ForegroundColor Green
    Write-Host "  $target"
    exit 0
}

if ($present) {
    Write-Host "Already excluded:" -ForegroundColor Green
    Write-Host "  $target"
    exit 0
}

# The directory need not exist yet — a first clone has no target tree, and the
# exclusion should be in place before the first link rather than after it.
if (-not (Test-Path $target)) {
    New-Item -ItemType Directory -Path $target -Force | Out-Null
}

Add-MpPreference -ExclusionPath $target
Write-Host "Excluded from real-time scanning:" -ForegroundColor Green
Write-Host "  $target"
Write-Host ""
Write-Host "Only build output is excluded. Source, dependencies, and everything" -ForegroundColor DarkGray
Write-Host "outside src-tauri\target are still scanned normally." -ForegroundColor DarkGray
