# Stage bundled media tools for packaging (docs/06 §2).
# Run BEFORE `cargo tauri build --bundles …` on Windows.
# Produces app/src-tauri\resources\media-tools\{manifest.json, …} which
# tauri.conf.json ships as package resources; the app seeds them into
# the managed components registry on first run.
#
# Integrity (audit 2026-12-24 #25): every archive must match the SHA-256
# pin in scripts\media-tools-pins.env BEFORE extraction/execution.
# Empty/mismatched pin = fail closed. Dev-only override:
# $env:GETRIX_ALLOW_UNPINNED_MEDIA_TOOLS = "1" (manifest pinned=false;
# never set it for a release build).
$ErrorActionPreference = "Stop"

$Root = Split-Path -Parent $PSScriptRoot
$Out = Join-Path $Root "app\src-tauri\resources\media-tools"
New-Item -ItemType Directory -Force -Path $Out | Out-Null

# Parse pins (KEY=VALUE lines; same file the .sh script sources).
$Pins = @{}
foreach ($line in Get-Content (Join-Path $PSScriptRoot "media-tools-pins.env")) {
    if ($line -match '^\s*([A-Z0-9_]+)=(.*)$') { $Pins[$Matches[1]] = $Matches[2].Trim() }
}
$script:Pinned = $true

function Get-Sha256([string]$Path) {
    (Get-FileHash -Algorithm SHA256 $Path).Hash.ToLower()
}
function Verify-Pin([string]$Label, [string]$Path, [string]$Expected) {
    $actual = Get-Sha256 $Path
    if (-not $Expected) {
        if ($env:GETRIX_ALLOW_UNPINNED_MEDIA_TOOLS -eq "1") {
            Write-Warning "$Label has no pin in scripts\media-tools-pins.env (sha256=$actual) - dev override, NOT for release"
            $script:Pinned = $false
            return
        }
        Remove-Item -Force $Path
        throw "fetch-media-tools: $Label pin is empty in scripts\media-tools-pins.env. Downloaded sha256=$actual - verify via an independent channel, then record the pin. Refusing to stage unpinned binaries."
    }
    if ($Expected.ToLower() -ne $actual) {
        Remove-Item -Force $Path
        throw "fetch-media-tools: $Label checksum mismatch (pinned $Expected, got $actual). Vendor archive changed or was tampered with; re-verify and update the pin deliberately."
    }
    Write-Host "  $Label sha256 pin OK"
}
function Fetch([string]$Uri, [string]$Path) {
    Invoke-WebRequest -UseBasicParsing -Uri $Uri -OutFile $Path
}

$YtDlpVersion = $Pins["YT_DLP_VERSION"]
if (-not $YtDlpVersion) { throw "fetch-media-tools: YT_DLP_VERSION empty in pins file" }
Write-Host "== yt-dlp $YtDlpVersion"
$yt = Join-Path $Out "yt-dlp.exe"
Fetch "https://github.com/yt-dlp/yt-dlp/releases/download/$YtDlpVersion/yt-dlp.exe" $yt
Verify-Pin "yt-dlp" $yt $Pins["YT_DLP_SHA256_WINDOWS_EXE"]

$DenoVersion = $Pins["DENO_VERSION"]
if (-not $DenoVersion) { throw "fetch-media-tools: DENO_VERSION empty in pins file (floating 'latest' is not allowed)" }
Write-Host "== deno $DenoVersion"
$denoZip = Join-Path $Out "deno.zip"
Fetch "https://dl.deno.land/release/$DenoVersion/deno-x86_64-pc-windows-msvc.zip" $denoZip
Verify-Pin "deno" $denoZip $Pins["DENO_SHA256_X86_64_PC_WINDOWS_MSVC"]

Write-Host "== ffmpeg (gyan.dev essentials)"
$ffmpegZip = Join-Path $Out "ffmpeg.zip"
$ffmpegUrl = "https://www.gyan.dev/ffmpeg/builds/ffmpeg-release-essentials.zip"
Fetch $ffmpegUrl $ffmpegZip
Verify-Pin "ffmpeg" $ffmpegZip $Pins["FFMPEG_SHA256_WINDOWS_ESSENTIALS_ZIP"]

# Only now - after pin verification - extract and run the binary for its version.
$tmp = Join-Path $env:TEMP ("getrix-ff-" + $PID)
Expand-Archive -Path $ffmpegZip -DestinationPath $tmp -Force
$ffBin = Get-ChildItem -Path $tmp -Recurse -Filter ffmpeg.exe | Select-Object -First 1
if (-not $ffBin) { throw "ffmpeg.exe not found in archive" }
$ffmpegVersion = (($ffBin.FullName | ForEach-Object { & $_ -version } | Select-Object -First 1) -replace ".*version (\S+).*", '$1')
Remove-Item -Recurse -Force $tmp

$manifest = @{
    os     = "windows"
    arch   = "x86_64"
    pinned = $script:Pinned
    tools  = @(
        @{ name = "yt-dlp"; version = $YtDlpVersion; file = "yt-dlp.exe"; kind = "raw"; sha256 = (Get-Sha256 $yt)
           source = "https://github.com/yt-dlp/yt-dlp/releases/download/$YtDlpVersion/yt-dlp.exe" }
        @{ name = "deno";   version = $DenoVersion;  file = "deno.zip";   kind = "zip"; sha256 = (Get-Sha256 $denoZip)
           source = "https://dl.deno.land/release/$DenoVersion/" }
        @{ name = "ffmpeg"; version = $ffmpegVersion; file = "ffmpeg.zip"; kind = "zip"; sha256 = (Get-Sha256 $ffmpegZip)
           source = $ffmpegUrl; archiveSha256 = $Pins["FFMPEG_SHA256_WINDOWS_ESSENTIALS_ZIP"] }
    )
}
$manifest | ConvertTo-Json -Depth 4 | Set-Content -Encoding UTF8 (Join-Path $Out "manifest.json")
Write-Host "fetch-media-tools: staged into $Out (pinned=$($script:Pinned))"
