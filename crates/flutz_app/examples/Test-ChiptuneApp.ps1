<#
.SYNOPSIS
    CLI tests for chiptune settings in the release flutzPlayer build (phase 12).

.DESCRIPTION
    Starts the release exe the way a user would, with --data-dir pointing at a scratch folder
    under _local\runtime-tests\chiptune-app, waits for it to write preferences.ini, closes it,
    and checks the file.

    ini-defaults     No preferences.ini: one is written with every [chiptune] and [playlist] key
                     once, each with a comment above it. A second start leaves it unchanged.
    ini-loop-styles  An ini whose loop_style is "infinite", "none" or an unknown word and that
                     lacks loop_iterations: the value is kept as written and only the missing
                     keys are added.

.PARAMETER Case
    ini-defaults, ini-loop-styles or all.

.PARAMETER Exe
    Player to test. Defaults to _local\target\release\flutzplayer.exe.
#>
[CmdletBinding()]
param(
    [ValidateSet('ini-defaults', 'ini-loop-styles', 'all')]
    [string]$Case = 'all',
    [string]$Exe
)

$ErrorActionPreference = 'Stop'
$repoRoot = Resolve-Path (Join-Path $PSScriptRoot '..\..\..')
if (-not $Exe) {
    $Exe = Join-Path $repoRoot '_local\target\release\flutzplayer.exe'
}
if (-not (Test-Path $Exe)) {
    throw "Release build not found at $Exe. Build it with: cargo build --release -p flutzplayer"
}
$outRoot = Join-Path $repoRoot '_local\runtime-tests\chiptune-app'

$chiptuneKeys = @(
    'render_mode', 'filter_profile', 'native_region', 'region', 'default_track_length_ms',
    'loop_style', 'loop_iterations', 'silence_timeout_ms'
)
$masterKeys = @(
    'volume_db', 'pan', 'reverb', 'chorus', 'eq_low_db', 'eq_mid_db', 'eq_high_db',
    'limiter_enabled', 'limiter_amount'
)
$expectedKeys = [ordered]@{
    'playlist'                  = @('repeat_mode')
    'chiptune'                  = $chiptuneKeys
    'chiptune.enhanced_master'  = $masterKeys
    'chiptune.authentic_master' = $masterKeys
}

$script:failures = 0

function Write-Result([string]$Name, [bool]$Passed, [string]$Detail = '') {
    $status = if ($Passed) { 'ok' } else { 'FAIL' }
    if (-not $Passed) { $script:failures++ }
    Write-Host "$Name status=$status $Detail"
}

function New-CaseDir([string]$Name) {
    $dir = Join-Path $outRoot $Name
    if (Test-Path $dir) { Remove-Item -Recurse -Force $dir }
    New-Item -ItemType Directory -Path $dir | Out-Null
    $dir
}

# Starts the player on $DataDir, waits until preferences.ini is written (or for a quiet period
# when the file is expected to stay unchanged), then closes the player.
function Invoke-PlayerStart([string]$DataDir, [switch]$ExpectUnchanged) {
    $ini = Join-Path $DataDir 'preferences.ini'
    $before = if (Test-Path $ini) { (Get-Item $ini).LastWriteTimeUtc } else { $null }
    $process = Start-Process -FilePath $Exe -ArgumentList @('--data-dir', "`"$DataDir`"") -PassThru
    try {
        $deadline = (Get-Date).AddSeconds(20)
        while ((Get-Date) -lt $deadline) {
            Start-Sleep -Milliseconds 250
            if ($process.HasExited) { break }
            if (-not $ExpectUnchanged -and (Test-Path $ini) -and
                ($null -eq $before -or (Get-Item $ini).LastWriteTimeUtc -ne $before)) {
                Start-Sleep -Milliseconds 500
                break
            }
            if ($ExpectUnchanged -and ((Get-Date) -gt $deadline.AddSeconds(-15))) { break }
        }
    }
    finally {
        if (-not $process.HasExited) { Stop-Process -Id $process.Id }
        $process.WaitForExit(5000) | Out-Null
    }
}

# Returns section -> list of @{ Key; Value; Commented } for every key line.
function Read-IniKeys([string]$Path) {
    $result = @{}
    $section = ''
    $previous = ''
    foreach ($line in Get-Content $Path) {
        $trimmed = $line.Trim()
        if ($trimmed -match '^\[+([^\]]+)\]+$') {
            $section = $Matches[1]
        }
        elseif ($trimmed -match '^([A-Za-z0-9_]+) = (.*)$') {
            if (-not $result.ContainsKey($section)) { $result[$section] = @() }
            $result[$section] += [pscustomobject]@{
                Key       = $Matches[1]
                Value     = $Matches[2]
                Commented = $previous.StartsWith('#')
            }
        }
        $previous = $trimmed
    }
    $result
}

function Test-KeysDocumented([string]$Name, [string]$Path) {
    $keys = Read-IniKeys $Path
    foreach ($section in $expectedKeys.Keys) {
        foreach ($key in $expectedKeys[$section]) {
            $found = @($keys[$section] | Where-Object { $_.Key -eq $key })
            Write-Result "$Name [$section] $key" ($found.Count -eq 1 -and $found[0].Commented) `
                "count=$($found.Count)"
        }
    }
    $keys
}

function Test-IniDefaults {
    $dir = New-CaseDir 'ini-defaults'
    $ini = Join-Path $dir 'preferences.ini'
    Invoke-PlayerStart $dir
    Write-Result 'ini-defaults written' (Test-Path $ini)
    if (-not (Test-Path $ini)) { return }
    $keys = Test-KeysDocumented 'ini-defaults' $ini
    $style = ($keys['chiptune'] | Where-Object Key -eq 'loop_style').Value
    $iterations = ($keys['chiptune'] | Where-Object Key -eq 'loop_iterations').Value
    $repeat = ($keys['playlist'] | Where-Object Key -eq 'repeat_mode').Value
    Write-Result 'ini-defaults values' ($style -eq '"fixed"' -and $iterations -eq '5' -and
        $repeat -eq '"playlist"') "loop_style=$style loop_iterations=$iterations repeat_mode=$repeat"

    $text = Get-Content -Raw $ini
    Invoke-PlayerStart $dir -ExpectUnchanged
    Write-Result 'ini-defaults second start leaves the file alone' ((Get-Content -Raw $ini) -eq $text)
}

function Test-IniLoopStyles {
    foreach ($style in @('infinite', 'none', 'sometimes')) {
        $dir = New-CaseDir "ini-loop-styles-$style"
        $ini = Join-Path $dir 'preferences.ini'
        Set-Content -Path $ini -Encoding utf8NoBOM -Value "[chiptune]`nloop_style = `"$style`"`n"
        Invoke-PlayerStart $dir
        $keys = Test-KeysDocumented "ini-loop-styles $style" $ini
        $written = @($keys['chiptune'] | Where-Object Key -eq 'loop_style')
        $iterations = ($keys['chiptune'] | Where-Object Key -eq 'loop_iterations').Value
        Write-Result "ini-loop-styles $style kept" ($written.Count -eq 1 -and
            $written[0].Value -eq "`"$style`"" -and $iterations -eq '5') `
            "loop_style=$($written[0].Value) loop_iterations=$iterations"
    }
}

New-Item -ItemType Directory -Force -Path $outRoot | Out-Null
if ($Case -in 'ini-defaults', 'all') { Test-IniDefaults }
if ($Case -in 'ini-loop-styles', 'all') { Test-IniLoopStyles }

if ($script:failures -gt 0) {
    Write-Host "Test-ChiptuneApp failures=$($script:failures)"
    exit 1
}
Write-Host 'Test-ChiptuneApp status=ok'
