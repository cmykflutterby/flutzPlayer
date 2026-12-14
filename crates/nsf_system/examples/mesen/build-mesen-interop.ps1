<#
.SYNOPSIS
    Builds the patched Mesen 2 native core used by the nsf_system state-comparison probes.

.DESCRIPTION
    Applies mesen-interop.patch to the pinned Mesen 2 source in _local/tools/mesen2/source and
    builds the InteropDLL project (with the projects it links: Core, Utilities, Windows, Lua
    and SevenZip) for Release|x64 with VS 2022 Build Tools MSBuild. The UI project is never
    built. The GPL source and binaries stay under _local/; only the patch and this script are
    tracked.

    Output: _local/tools/mesen2/2.1.1-interop/MesenCore.dll and build-info.json. The probes
    load the DLL only when build-info.json matches both the DLL and the tracked patch.
#>
[CmdletBinding()]
param(
    [switch]$Force
)

$ErrorActionPreference = 'Stop'
Set-StrictMode -Version Latest

$Commit = '137ae7ce3bf3f539d007e2c4ef3cb3b6c97672a1'
$ScriptDir = $PSScriptRoot
$RepoRoot = (Resolve-Path (Join-Path $ScriptDir '..\..\..\..')).Path
$Patch = Join-Path $ScriptDir 'mesen-interop.patch'
$Source = Join-Path $RepoRoot '_local\tools\mesen2\source'
$OutDir = Join-Path $RepoRoot '_local\tools\mesen2\2.1.1-interop'
$Dll = Join-Path $OutDir 'MesenCore.dll'
$Info = Join-Path $OutDir 'build-info.json'

function Get-Sha256([string]$Path) {
    return (Get-FileHash -LiteralPath $Path -Algorithm SHA256).Hash.ToLowerInvariant()
}

function Invoke-SourceGit {
    # git reports progress on stderr; do not let that stop the script.
    $ErrorActionPreference = 'Continue'
    $output = & git -C $Source @args 2>&1 | ForEach-Object { "$_" }
    if ($LASTEXITCODE -ne 0) { throw "git $($args -join ' ') failed (exit $LASTEXITCODE): $output" }
    return $output
}

if (-not (Test-Path -LiteralPath (Join-Path $Source 'Mesen.sln'))) {
    throw "Missing Mesen 2 source: $Source. Clone https://github.com/SourMesen/Mesen2 there at commit $Commit."
}
$head = (Invoke-SourceGit rev-parse HEAD | Out-String).Trim()
if ($head -ne $Commit) { throw "Mesen 2 source is at $head, expected the pinned commit $Commit." }

$patchHash = Get-Sha256 $Patch
if (-not $Force -and (Test-Path -LiteralPath $Dll) -and (Test-Path -LiteralPath $Info)) {
    $previous = Get-Content -LiteralPath $Info -Raw | ConvertFrom-Json
    if ($previous.patch_sha256 -eq $patchHash -and $previous.dll_sha256 -eq (Get-Sha256 $Dll)) {
        Write-Host "MesenCore.dll is up to date: $Dll"
        Write-Host "SHA-256: $($previous.dll_sha256)"
        return
    }
}

# This clone is a disposable copy of the pinned commit, so any tracked change is an earlier
# patch application: restore the pinned files. Build intermediates are untracked and stay.
if (Invoke-SourceGit status --porcelain --untracked-files=no) {
    Invoke-SourceGit checkout -- . | Out-Null
    if (Invoke-SourceGit status --porcelain --untracked-files=no) {
        throw "Mesen 2 source has tracked changes that could not be reverted: $Source"
    }
    Write-Host 'Reverted a previous patch application.'
}
# Files the patch creates are untracked after an earlier application; remove them first.
foreach ($line in Invoke-SourceGit apply --summary $Patch) {
    if ("$line" -match '^\s*create mode \d+ (.+)$') {
        $created = Join-Path $Source $Matches[1]
        if (Test-Path -LiteralPath $created) { Remove-Item -LiteralPath $created -Force }
    }
}
Invoke-SourceGit apply --whitespace=nowarn $Patch | Out-Null

$vswhere = Join-Path ${env:ProgramFiles(x86)} 'Microsoft Visual Studio\Installer\vswhere.exe'
if (-not (Test-Path -LiteralPath $vswhere)) {
    throw 'vswhere.exe not found. Install VS 2022 Build Tools with the "Desktop development with C++" workload.'
}
$msbuild = & $vswhere -latest -products * -requires Microsoft.VisualStudio.Component.VC.Tools.x86.x64 `
    -find 'MSBuild\**\Bin\MSBuild.exe' | Select-Object -First 1
if (-not $msbuild) {
    throw 'MSBuild with the C++ x64 tools was not found. Install VS 2022 Build Tools with the "Desktop development with C++" workload.'
}
$vsVersion = (& $vswhere -latest -products * -requires Microsoft.VisualStudio.Component.VC.Tools.x86.x64 `
        -property catalog_productDisplayVersion | Select-Object -First 1)

& $msbuild (Join-Path $Source 'Mesen.sln') '-t:InteropDLL' '-p:Configuration=Release' '-p:Platform=x64' `
    '-m' '-nologo' '-v:minimal' '-restore:false'
if ($LASTEXITCODE -ne 0) { throw "MSBuild InteropDLL failed (exit $LASTEXITCODE)." }

$built = Join-Path $Source 'bin\win-x64\Release\MesenCore.dll'
if (-not (Test-Path -LiteralPath $built)) { throw "MSBuild did not produce $built" }
New-Item -ItemType Directory -Force -Path $OutDir | Out-Null
Copy-Item -LiteralPath $built -Destination $Dll -Force
$dllHash = Get-Sha256 $Dll
[ordered]@{
    mesen_commit = $Commit
    patch_sha256 = $patchHash
    dll_sha256   = $dllHash
    toolchain    = "VS Build Tools $vsVersion"
} | ConvertTo-Json | Set-Content -LiteralPath $Info -Encoding ascii

Write-Host "Built $Dll"
Write-Host "SHA-256: $dllHash"
