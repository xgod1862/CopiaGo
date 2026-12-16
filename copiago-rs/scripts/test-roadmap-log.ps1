# Run after exercising the tray. Never echo event contents, paths or task IDs.
[CmdletBinding()]
param(
    [ValidatePattern('^[a-zA-Z0-9_-]{1,32}$')]
    [string]$RunId = 'first',
    [ValidateSet('Inline', 'Upload')]
    [string[]]$Expected = @('Inline', 'Upload')
)
$ErrorActionPreference = 'Stop'
$path = Join-Path $env:LOCALAPPDATA "CopiaGo-Roadmap-QA\$RunId\data\diagnostic.log"
$counts = @{ Inline = 0; Upload = 0 }
$missing = 0
$sensitive = 0
$prepared = @{}
foreach ($line in Get-Content -LiteralPath $path -Encoding UTF8) {
    if ($line -match ' event=log_opened ') {
        $counts.Inline = $counts.Upload = $missing = $sensitive = 0
        $prepared.Clear()
    }
    if ($line -notmatch ' event=(file_(picker|push|upload|batch|hint|shortcut_set)|wifi_(connect|endpoint_failed|tunnel_opened)|push_queued id=\d+ kind=file|shortcut_requested) ') {
        continue
    }
    # Ignore the UTC timestamp and fixed RSD length counters, never a peer address.
    $safe = ($line -replace '^\d{4}-\d\d-\d\dT\d\d:\d\d:\d\dZ ', '') -replace ' (saved|reported)=len\d+/dash\d+(?= |$)', ''
    if ($safe -match '://|[\\/]|\b(url|path|filename|token|password|udid)=|\b(?:\d{1,3}\.){3}\d{1,3}\b|\b[0-9a-f]{32,}\b|::|(?:[0-9a-f]{1,4}:){3}') {
        $sensitive++
    }
    if ($line -match ' event=push_queued id=(\d+) kind=file ') {
        $id = $Matches[1]
        $counts.Inline++
        if (!$prepared[$id]) { $missing++ }
        $prepared.Remove($id)
        continue
    }
    if ($line -match ' event=file_push id=(\d+) stage=prepared ') {
        $id = $Matches[1]
        $prepared[$id] = $line -match ' transport=(usb|wifi)( |$)'
    } elseif ($line -match ' event=file_upload id=\d+ stage=queued ') {
        $counts.Upload++
        if ($line -notmatch ' transport=(usb|wifi)( |$)') { $missing++ }
    }
}
"Inline=$($counts.Inline) Upload=$($counts.Upload) MissingTransport=$missing PossibleSensitive=$sensitive"
if ($missing -or $sensitive) { throw 'Check transport metadata and possible sensitive fields locally.' }
foreach ($kind in $Expected) {
    if (!$counts[$kind]) { throw 'Expected transfer path was not exercised in the current log session.' }
}
