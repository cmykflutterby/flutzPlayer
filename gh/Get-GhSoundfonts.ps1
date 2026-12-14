param(
    [Parameter(Mandatory = $true)]
    [string]$DestinationDirectory
)

Set-StrictMode -Version Latest
$ErrorActionPreference = "Stop"
$ProgressPreference = "SilentlyContinue"

$DefaultSoundfontUrl = 'https://www.dropbox.com/scl/fo/836g10pf6esxjlmc0c8ds/AIdCVveJE03AMpr47auM4fI?rlkey=8bz19qtfijxh2z0bjsj9tswur&st=bno1017i&dl=1'

$RequiredFonts = @(
    '8bitsf.SF2',
    'Arachno_SoundFont_Version_1.0.sf2',
    'FluidR3_GM2-2.SF2',
    'Four_Peters_Soundfont.sf2',
    'OPL-3 FM 128M.sf2',
    'Roland_SC-55_v2.2_by_Patch93_and_xan1242.sf2',
    'SONiVOX_GS250.sf2',
    'Sound.Blaster.Restoration.Project.sf2',
    'Super_Nintendo_Unofficial_update.sf2',
    'The_Ultimate Megadrive_Soundfont[v1.5].sf2',
    'The_Ultimate_Wii_Soundfont_V1-1.sf2',
    'Timbres Of Heaven GM_GS_XG_SFX V 3.4 Final.sf2',
    'TimGM6mb.sf2',
    'Yamaha_XG_Sound_Set.sf2'
)

$SoundfontUrl = if ([string]::IsNullOrWhiteSpace($env:FLUTZ_SOUNDFONT_URL)) { $DefaultSoundfontUrl } else { $env:FLUTZ_SOUNDFONT_URL }

New-Item -ItemType Directory -Force -Path $DestinationDirectory | Out-Null

$missingFonts = @($RequiredFonts | Where-Object { -not (Test-Path -LiteralPath (Join-Path $DestinationDirectory $_)) })
if ($missingFonts.Count -eq 0) {
    Write-Host "All required soundfonts already present in $DestinationDirectory."
    exit 0
}

Write-Host "Downloading soundfont archive from configured URL ($($missingFonts.Count) font(s) missing)"

$downloadRoot = Join-Path ([System.IO.Path]::GetTempPath()) "flutz-gh-soundfonts-$([guid]::NewGuid().ToString('N'))"
New-Item -ItemType Directory -Path $downloadRoot | Out-Null
try {
    $archivePath = Join-Path $downloadRoot 'soundfonts.zip'
    Invoke-WebRequest `
        -Uri $SoundfontUrl `
        -OutFile $archivePath `
        -Headers @{ 'User-Agent' = 'Mozilla/5.0' } `
        -MaximumRedirection 10

    $stream = [System.IO.File]::OpenRead($archivePath)
    try {
        $header = New-Object byte[] 4
        $read = $stream.Read($header, 0, $header.Length)
    }
    finally {
        $stream.Dispose()
    }

    if ($read -lt 4 -or $header[0] -ne 0x50 -or $header[1] -ne 0x4B) {
        throw "Downloaded file is not a valid ZIP archive (bad magic bytes). The URL may require authentication or returned an error page."
    }

    $archive = [System.IO.Compression.ZipFile]::OpenRead($archivePath)
    try {
        $entries = @{}
        foreach ($entry in $archive.Entries) {
            # Use ZIP paths only for lookup, never as extraction paths.
            $name = ($entry.FullName -split '[/\\]')[-1]
            if ($name -notin $missingFonts) {
                continue
            }
            if ($entries.ContainsKey($name)) {
                throw "Duplicate soundfont in downloaded archive: $name"
            }
            if ($entry.Length -eq 0) {
                throw "Empty soundfont in downloaded archive: $name"
            }
            $entries[$name] = $entry
        }

        $stillMissing = @($missingFonts | Where-Object { -not $entries.ContainsKey($_) })
        if ($stillMissing.Count -gt 0) {
            $formatted = ($stillMissing | Sort-Object) -join [System.Environment]::NewLine
            throw "Soundfont acquisition incomplete after download. Still missing:`n$formatted"
        }

        foreach ($fontName in $missingFonts) {
            [System.IO.Compression.ZipFileExtensions]::ExtractToFile(
                $entries[$fontName], (Join-Path $downloadRoot $fontName))
        }
    }
    finally {
        $archive.Dispose()
    }

    foreach ($fontName in $missingFonts) {
        Copy-Item -LiteralPath (Join-Path $downloadRoot $fontName) -Destination (Join-Path $DestinationDirectory $fontName) -Force
    }

    Write-Host "Acquired $($missingFonts.Count) soundfont(s)."
}
finally {
    Remove-Item -LiteralPath $downloadRoot -Recurse -Force
}
