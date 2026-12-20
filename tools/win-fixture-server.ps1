# Local range-capable HTTP fixture server for download tests (R08).
# Usage:
#   powershell -File tools\win-fixture-server.ps1 -Port 8765 -Path C:\getrix-fixture\payload.bin
#   add -NoRange to ignore Range headers (forces full-body responses)
param(
    [int]$Port = 8765,
    [Parameter(Mandatory = $true)][string]$Path,
    [switch]$NoRange
)
$ErrorActionPreference = 'Stop'
if (!(Test-Path $Path)) { throw "Fixture file not found: $Path" }

$listener = New-Object System.Net.HttpListener
$listener.Prefixes.Add("http://127.0.0.1:$Port/")
$listener.Start()
Write-Host "Serving $Path on http://127.0.0.1:$Port/ (NoRange=$NoRange). Ctrl+C to stop."

function Send-Body([System.Net.HttpListenerResponse]$res, [System.IO.FileStream]$fs, [long]$start, [long]$length) {
    try {
        $res.ContentLength64 = $length
        $buf = New-Object byte[] 65536
        [long]$remaining = $length
        [void]$fs.Seek($start, 'Begin')
        while ($remaining -gt 0) {
            $n = $fs.Read($buf, 0, [Math]::Min($buf.Length, $remaining))
            if ($n -le 0) { break }
            $res.OutputStream.Write($buf, 0, $n)
            $remaining -= $n
        }
    } finally { $fs.Close() }
}

while ($true) {
    $ctx = $listener.GetContext()
    $req = $ctx.Request
    $res = $ctx.Response
    try {
        $len = (Get-Item $Path).Length
        $range = $req.Headers['Range']
        if (!$NoRange -and $range -and $range -match '^bytes=(\d+)-(\d*)$') {
            $start = [long]$Matches[1]
            $end = if ($Matches[2]) { [long]$Matches[2] } else { $len - 1 }
            if ($start -ge $len -or $end -lt $start) {
                $res.StatusCode = 416
                $res.Headers.Add('Content-Range', "bytes */$len")
                $res.Close(); continue
            }
            if ($end -ge $len) { $end = $len - 1 }
            $partLen = $end - $start + 1
            $res.StatusCode = 206
            $res.Headers.Add('Content-Range', "bytes $start-$end/$len")
            $res.ContentType = 'application/octet-stream'
            $res.Headers.Add('Accept-Ranges', 'bytes')
            if ($req.HttpMethod -eq 'HEAD') { $res.ContentLength64 = $partLen; $res.Close(); continue }
            Send-Body $res ([IO.File]::OpenRead($Path)) $start $partLen
        } else {
            $res.StatusCode = 200
            $res.ContentType = 'application/octet-stream'
            if (!$NoRange) { $res.Headers.Add('Accept-Ranges', 'bytes') }
            if ($req.HttpMethod -eq 'HEAD') { $res.ContentLength64 = $len; $res.Close(); continue }
            if ($NoRange) { $res.Headers.Add('Connection', 'close') }
            Send-Body $res ([IO.File]::OpenRead($Path)) 0 $len
        }
        $res.Close()
    } catch {
        try { $res.StatusCode = 500; $res.Close() } catch {}
    }
}
