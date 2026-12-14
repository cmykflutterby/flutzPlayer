<#
.SYNOPSIS
    Builds the patched NSFPlay nsf2wav reference tool used by the nsf_system comparison probes.

.DESCRIPTION
    Copies the vendored, unmodified NSFPlay subset (upstream/) to
    _local/tools/nsfplay/<commit>/src, applies nsfplay-cli.patch to the copy, and builds a
    statically linked nsf2wav.exe with the MSYS2 MinGW-w64 toolchain. The result runs without
    MSYS2 on PATH. The vendored tree itself is never modified.

    Output: _local/tools/nsfplay/<commit>/nsf2wav.exe
#>
[CmdletBinding()]
param(
    [string]$MsysRoot = 'C:\msys64',
    [switch]$Force
)

$ErrorActionPreference = 'Stop'
Set-StrictMode -Version Latest

$Commit = '6af5406e3325b5507bea1ae1a57c77d5efe5c7f3'
$ScriptDir = $PSScriptRoot
$RepoRoot = (Resolve-Path (Join-Path $ScriptDir '..\..\..\..')).Path
$Upstream = Join-Path $ScriptDir 'upstream'
$Patch = Join-Path $ScriptDir 'nsfplay-cli.patch'
$ToolDir = Join-Path $RepoRoot "_local\tools\nsfplay\$Commit"
$SrcDir = Join-Path $ToolDir 'src'
$Exe = Join-Path $ToolDir 'nsf2wav.exe'
$Stamp = Join-Path $ToolDir 'inputs.sha256'

function Get-InputsHash {
    $sha = [Security.Cryptography.SHA256]::Create()
    $files = @(Get-ChildItem -LiteralPath $Upstream -Recurse -File | Sort-Object FullName) + @(Get-Item -LiteralPath $Patch)
    $builder = [Text.StringBuilder]::new()
    foreach ($f in $files) {
        $rel = $f.FullName.Substring($ScriptDir.Length).Replace('\', '/')
        $hash = (Get-FileHash -LiteralPath $f.FullName -Algorithm SHA256).Hash
        [void]$builder.Append("$rel $hash`n")
    }
    $bytes = [Text.Encoding]::UTF8.GetBytes($builder.ToString())
    return ([BitConverter]::ToString($sha.ComputeHash($bytes))).Replace('-', '')
}

$inputsHash = Get-InputsHash
if (-not $Force -and (Test-Path -LiteralPath $Exe) -and (Test-Path -LiteralPath $Stamp) -and
    ((Get-Content -LiteralPath $Stamp -Raw).Trim() -eq $inputsHash)) {
    Write-Host "nsf2wav is up to date: $Exe"
    return
}

$make = Join-Path $MsysRoot 'usr\bin\make.exe'
$gxx = Join-Path $MsysRoot 'mingw64\bin\g++.exe'
foreach ($tool in $make, $gxx) {
    if (-not (Test-Path -LiteralPath $tool)) {
        throw "Missing build tool: $tool. Install MSYS2 with the mingw-w64-x86_64-toolchain and make packages."
    }
}

if (Test-Path -LiteralPath $ToolDir) { Remove-Item -LiteralPath $ToolDir -Recurse -Force }
New-Item -ItemType Directory -Force -Path $SrcDir | Out-Null
Copy-Item -Path (Join-Path $Upstream '*') -Destination $SrcDir -Recurse

# git apply resolves paths from the enclosing repository root, so point --directory at the copy.
$relSrc = $SrcDir.Substring($RepoRoot.Length + 1).Replace('\', '/')
& git -C $RepoRoot apply --recount --whitespace=nowarn "--directory=$relSrc" $Patch
if ($LASTEXITCODE -ne 0) { throw "Applying nsfplay-cli.patch failed (exit $LASTEXITCODE)." }

$savedPath = $env:PATH
try {
    $env:PATH = "$(Join-Path $MsysRoot 'mingw64\bin');$(Join-Path $MsysRoot 'usr\bin');$env:SystemRoot\System32"
    $contrib = Join-Path $SrcDir 'contrib'
    $makeArgs = @(
        '-C', $contrib,
        "-j$([Environment]::ProcessorCount)",
        'CC=gcc', 'CXX=g++', 'AR=ar',
        'CFLAGS=-g0 -O2 -Wall -Wno-deprecated-declarations -DNDEBUG',
        'CXXFLAGS=-g0 -O2 -Wall -Wno-deprecated-declarations -std=c++17 -DNDEBUG',
        'LDFLAGS_EXTRA=-static -liconv',
        'EXE_EXT=.exe',
        'nsf2wav.exe'
    )
    & $make @makeArgs
    if ($LASTEXITCODE -ne 0) { throw "make nsf2wav.exe failed (exit $LASTEXITCODE)." }
} finally {
    $env:PATH = $savedPath
}

Copy-Item -LiteralPath (Join-Path $SrcDir 'contrib\nsf2wav.exe') -Destination $Exe -Force

# The tool must run without MSYS2 on PATH.
$savedPath = $env:PATH
try {
    $env:PATH = "$env:SystemRoot\System32;$env:SystemRoot"
    $help = & $Exe --help 2>&1 | Out-String
    if ($LASTEXITCODE -ne 0 -or $help -notmatch '--config=KEY=VALUE') {
        throw "Built nsf2wav.exe did not run cleanly without MSYS2 on PATH (exit $LASTEXITCODE)."
    }
} finally {
    $env:PATH = $savedPath
}

Set-Content -LiteralPath $Stamp -Value $inputsHash -Encoding ascii
Write-Host "Built $Exe"
