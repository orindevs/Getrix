# Stage bundled media tools for packaging (docs/06 §2).
# Run BEFORE `cargo tauri build --bundles …` on Windows.
# Produces app/src-tauri\resources\media-tools\{manifest.json, …} which
# tauri.conf.json ships as package resources; the app seeds them into
# the managed components registry on first run.
$ErrorActionPreference = "Stop"

$Root = Split-Path -Parent $PSScriptRoot
$Out = Join-Path $Root "app\src-tauri\resources\media-tools"
New-Item -ItemType Directory -Force -Path $Out | Out-Null

# Pinned to the extractor-list pin used by scripts/check-allowlist.
$YtDlpVersion = "2026.12.06"

function Get-Sha256([string]$Path) {
    (Get-FileHash -Algorithm SHA256 $Path).Hash.ToLower()
}

Write-Host "== yt-dlp $YtDlpVersion"
$yt = Join-Path $Out "yt-dlp.exe"
Invoke-WebRequest -UseBasicParsing -Uri "https://github.com/yt-dlp/yt-dlp/releases/download/$YtDlpVersion/yt-dlp.exe" -OutFile $yt
$sums = (Invoke-WebRequest -UseBasicParsing -Uri "https://github.com/yt-dlp/yt-dlp/releases/download/$YtDlpVersion/SHA2-256SUMS").Content
$expected = (($sums -split "`n" | Where-Object { $_ -match "yt-dlp\.exe$" } | Select-Object -First 1) -split "\s+")[0].ToLower()
$actual = Get-Sha256 $yt
if ($expected -ne $actual) { throw "yt-dlp checksum mismatch (expected $expected, got $actual)" }

Write-Host "== deno"
# dl.deno.land moved latest.txt → release-latest.txt (old path 404s).
$denoVersion = (Invoke-WebRequest -UseBasicParsing -Uri "https://dl.deno.land/release-latest.txt").Content.Trim()
$denoZip = Join-Path $Out "deno.zip"
Invoke-WebRequest -UseBasicParsing -Uri "https://dl.deno.land/release/$denoVersion/deno-x86_64-pc-windows-msvc.zip" -OutFile $denoZip
$denoSum = (Invoke-WebRequest -UseBasicParsing -Uri "https://dl.deno.land/release/$denoVersion/deno-x86_64-pc-windows-msvc.zip.sha256sum").Content.Trim().Split(" ")[0].ToLower()
$denoActual = Get-Sha256 $denoZip
if ($denoSum -ne $denoActual) { throw "deno checksum mismatch (expected $denoSum, got $denoActual)" }

Write-Host "== ffmpeg (gyan.dev essentials)"
$ffmpegZip = Join-Path $Out "ffmpeg.zip"
Invoke-WebRequest -UseBasicParsing -Uri "https://www.gyan.dev/ffmpeg/builds/ffmpeg-release-essentials.zip" -OutFile $ffmpegZip
$ffSum = (Invoke-WebRequest -UseBasicParsing -Uri "https://www.gyan.dev/ffmpeg/builds/ffmpeg-release-essentials.zip.sha256").Content.Trim().Split(" ")[0].ToLower()
$ffActual = Get-Sha256 $ffmpegZip
if ($ffSum -ne $ffActual) { throw "ffmpeg checksum mismatch (expected $ffSum, got $ffActual)" }

# ffmpeg version comes from the shipped binary (run it on this host).
$tmp = Join-Path $env:TEMP ("getrix-ff-" + $PID)
Expand-Archive -Path $ffmpegZip -DestinationPath $tmp -Force
$ffBin = Get-ChildItem -Path $tmp -Recurse -Filter ffmpeg.exe | Select-Object -First 1
if (-not $ffBin) { throw "ffmpeg.exe not found in archive" }
$ffmpegVersion = (($ffBin.FullName | ForEach-Object { & $_ -version } | Select-Object -First 1) -replace ".*version (\S+).*", '$1')
Remove-Item -Recurse -Force $tmp

$manifest = @{
    os   = "windows"
    arch = "x86_64"
    tools = @(
        @{ name = "yt-dlp"; version = $YtDlpVersion; file = "yt-dlp.exe"; kind = "raw"; sha256 = (Get-Sha256 $yt) }
        @{ name = "deno";   version = $denoVersion;  file = "deno.zip";   kind = "zip"; sha256 = (Get-Sha256 $denoZip) }
        @{ name = "ffmpeg"; version = $ffmpegVersion; file = "ffmpeg.zip"; kind = "zip"; sha256 = (Get-Sha256 $ffmpegZip) }
    )
}
$manifest | ConvertTo-Json -Depth 4 | Set-Content -Encoding UTF8 (Join-Path $Out "manifest.json")
Write-Host "fetch-media-tools: staged into $Out"
