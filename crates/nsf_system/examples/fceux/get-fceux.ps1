<#
.SYNOPSIS
    Downloads the pinned FCEUX Windows release used by saw_song_reference_probe.

.DESCRIPTION
    Fetches fceux-2.8.0-win64.zip from the TASEmulators/fceux GitHub release, checks its SHA-256
    against the release digest, and extracts it to _local/tools/fceux/2.8.0/app. The GPL binaries
    stay under _local/; only this script is tracked. FCEUX is a listening reference only; no
    probe compares against it automatically.
#>
[CmdletBinding()]
param(
    [switch]$Force
)

$ErrorActionPreference = 'Stop'
Set-StrictMode -Version Latest

$Version = '2.8.0'
$Url = "https://github.com/TASEmulators/fceux/releases/download/v$Version/fceux-$Version-win64.zip"
$Sha256 = 'aca37e68216ea99a0e7e27090c907557b5196cea485d807f4834bbc88f9f8ff6'
$RepoRoot = (Resolve-Path (Join-Path $PSScriptRoot '..\..\..\..')).Path
$OutDir = Join-Path $RepoRoot "_local\tools\fceux\$Version"
$Zip = Join-Path $OutDir "fceux-$Version-win64.zip"
$App = Join-Path $OutDir 'app'
$Exe = Join-Path $App 'fceux64.exe'

if (-not $Force -and (Test-Path -LiteralPath $Exe)) {
    Write-Host "FCEUX $Version is present: $Exe"
    return
}

New-Item -ItemType Directory -Force -Path $OutDir | Out-Null
if ($Force -or -not (Test-Path -LiteralPath $Zip) -or
    (Get-FileHash -LiteralPath $Zip -Algorithm SHA256).Hash.ToLowerInvariant() -ne $Sha256) {
    Invoke-WebRequest -UseBasicParsing -Uri $Url -OutFile $Zip
}
$actual = (Get-FileHash -LiteralPath $Zip -Algorithm SHA256).Hash.ToLowerInvariant()
if ($actual -ne $Sha256) {
    Remove-Item -LiteralPath $Zip -Force
    throw "FCEUX download SHA-256 $actual does not match the pinned $Sha256."
}
if (Test-Path -LiteralPath $App) { Remove-Item -LiteralPath $App -Recurse -Force }
Expand-Archive -LiteralPath $Zip -DestinationPath $App
if (-not (Test-Path -LiteralPath $Exe)) { throw "The FCEUX archive did not contain fceux64.exe." }

Write-Host "Installed FCEUX $Version`: $Exe"
