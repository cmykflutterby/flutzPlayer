<#
.SYNOPSIS
    Checks the NES/NSF crate dependency direction.

.DESCRIPTION
    Two rules (dependency direction):
      1. Each nes_*/nsf_*/chiptune crate's direct workspace dependencies must be on its allowlist.
      2. No nes_*/nsf_* crate may reach, with all features enabled, a flutz_* crate or a
         platform, audio-output, UI or MIDI crate.
    Exits 1 with a list of violations, 0 when clean.

.EXAMPLE
    .\build\Check-NesDependencies.ps1
#>
[CmdletBinding()]
param()

$ErrorActionPreference = 'Stop'
Set-StrictMode -Version Latest
$root = Split-Path -Parent $PSScriptRoot

$chips = 'nes_expansion_vrc6', 'nes_expansion_vrc7', 'nes_expansion_fds',
    'nes_expansion_mmc5', 'nes_expansion_n163', 'nes_expansion_s5b'

# Allowed direct workspace dependencies. External crates are policed by $forbidden only.
$allowed = [ordered]@{
    nes_hardware         = @()
    nes_cpu              = @('nes_hardware')
    nes_io               = @('nes_hardware')
    nes_apu              = @('nes_hardware')
    nes_mappers          = @('nes_hardware', 'nes_io') + $chips
    nsf_format           = @()
    nsf_system           = @('nsf_format', 'nes_hardware', 'nes_cpu', 'nes_io', 'nes_apu', 'nes_mappers') + $chips
    nes_render_common    = @()
    nes_render_authentic = @('nes_hardware', 'nes_render_common')
    nes_render_enhanced  = @('nes_hardware', 'nes_render_common')
    flutz_format_nsf     = @('nsf_format', 'flutz_formats', 'flutz_core')
    flutz_chiptune       = @('nsf_system', 'nes_hardware', 'nes_render_authentic', 'nes_render_enhanced',
                             'flutz_format_nsf', 'flutz_mixer', 'flutz_core')
}
foreach ($chip in $chips) { $allowed[$chip] = @('nes_hardware') }

# Crate-name patterns no nes_*/nsf_* crate may reach.
$forbidden = '^flutz_', '^sdl3', '^wasapi', '^windows(-sys)?$', '^cpal', '^egui', '^eframe',
    '^winit', '^wgpu', '^glow', '^midir', '^rustysynth'

Push-Location $root
try {
    $metadata = cargo metadata --format-version 1 --no-deps --offline | ConvertFrom-Json
    if ($LASTEXITCODE -ne 0) { throw 'cargo metadata failed' }
    $workspace = @{}
    foreach ($package in $metadata.packages) { $workspace[$package.name] = $package }

    $violations = [System.Collections.Generic.List[string]]::new()
    $checked = 0

    foreach ($name in $allowed.Keys) {
        if (-not $workspace.ContainsKey($name)) {
            $violations.Add("${name}: crate missing from the workspace")
            continue
        }
        $checked++
        $direct = $workspace[$name].dependencies |
            Where-Object { $null -eq $_.kind -and $workspace.ContainsKey($_.name) } |
            ForEach-Object name | Sort-Object -Unique
        foreach ($dependency in $direct) {
            if ($allowed[$name] -notcontains $dependency) {
                $violations.Add("${name}: direct dependency $dependency is not allowed")
            }
        }

        if ($name -notmatch '^(nes|nsf)_') { continue }
        $tree = cargo tree -p $name -e normal --all-features --prefix none --format '{p}' --offline 2>&1
        if ($LASTEXITCODE -ne 0) { throw "cargo tree -p $name failed: $tree" }
        $reached = $tree | ForEach-Object { ($_ -split ' ')[0] } | Where-Object { $_ } | Sort-Object -Unique
        foreach ($crate in $reached) {
            foreach ($pattern in $forbidden) {
                if ($crate -match $pattern) {
                    $violations.Add("${name}: reaches forbidden crate $crate")
                }
            }
        }
    }

    if ($violations.Count -gt 0) {
        $violations | ForEach-Object { Write-Host "FAIL $_" }
        Write-Host "Check-NesDependencies: $($violations.Count) violation(s) in $checked crates"
        exit 1
    }
    Write-Host "Check-NesDependencies: $checked crates clean"
    exit 0
}
finally {
    Pop-Location
}
