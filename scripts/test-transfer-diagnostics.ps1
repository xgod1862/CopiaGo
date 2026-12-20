# Windows only. In-memory paired tunnels, no phone or real clipboard.
[CmdletBinding()]
param()
$ErrorActionPreference = 'Stop'
$previousPath = $env:ICB_DIAGNOSTIC_FILE
$previousVerbose = $env:ICB_DIAGNOSTIC_VERBOSE
Push-Location -LiteralPath (Join-Path $PSScriptRoot '..')
try {
    $dir = Join-Path (Get-Location).Path ('target\diagnostic-tests\' + [guid]::NewGuid().ToString('N'))
    [void][IO.Directory]::CreateDirectory($dir)
    foreach ($mode in 'default', 'verbose', 'faults') {
        $env:ICB_DIAGNOSTIC_VERBOSE = if ($mode -eq 'verbose') { '1' } else { '0' }
        $env:ICB_DIAGNOSTIC_FILE = Join-Path $dir "$mode.log"
        $filter = if ($mode -eq 'faults') { 'batch::tests::' } else {
            'batch::tests::one_manifest_then_in_order_downloads_and_receipts_for_1_2_20_128'
        }
        & cargo test --locked -p copiago-device --lib $filter -- --test-threads=1
        if ($LASTEXITCODE) { throw "Transfer tests failed in $mode mode." }
        $lines = @(Get-Content -LiteralPath $env:ICB_DIAGNOSTIC_FILE -Encoding UTF8)
        if ($lines -match '://|[\\/]|\.bin|fd11:|[0-9a-f]{32,}') {
            throw "Unexpected sample name, address or token in $mode diagnostics."
        }
        if ($mode -eq 'faults') {
            foreach ($pattern in @(
                'stage=manifest step=request result=ShortcutVersion',
                'stage=receipt .*reason=Timeout invalid=1',
                'stage=receipt .*reason=Disconnected',
                'stage=receipt .*reason=Cancelled',
                'stage=end step=await_receipt transport_result=ok .*save=failed',
                'stage=end step=await_receipt transport_result=ok .*save=unconfirmed',
                'stage=end .*transport_result=session_ended .*save=unconfirmed'
            )) {
                if (!($lines -match $pattern)) { throw "Missing diagnostic category $pattern" }
            }
            continue
        }
        $start = @($lines | Select-String 'stage=manifest count=128 ')
        if ($start.Count -ne 1) { throw 'Expected one 128-item manifest.' }
        $batch = @($lines | Select-Object -Skip ($start[0].LineNumber - 1))
        $saved = @($batch -match 'stage=end .*transport_result=ok .*save=saved')
        if ($saved.Count -ne 128) { throw 'Missing or duplicate save result.' }
        for ($i = 1; $i -le 128; $i++) {
            if ($saved[$i - 1] -notmatch " item=$i ") { throw 'Unexpected original item number.' }
        }
        $bytes = [Text.Encoding]::UTF8.GetByteCount(($batch -join [char]10)) + 1
        if ($mode -eq 'default' -and ($batch.Count -gt 130 -or $bytes -gt 48KB)) {
            throw 'Normal batch diagnostics exceed the local log budget for 128 items.'
        }
        if (@($batch -match 'receipts=1 .*response=confirmed').Count -ne 128) {
            throw 'Missing verified receipt details.'
        }
        if ($mode -eq 'verbose' -and @($batch -match 'stage=receipt ').Count -ne 128) {
            throw 'Verbose diagnostics dropped receipt events.'
        }
        "Mode=$mode Lines=$($batch.Count) Bytes=$bytes Saved=$($saved.Count)"
    }
} finally {
    [Environment]::SetEnvironmentVariable('ICB_DIAGNOSTIC_FILE', $previousPath, 'Process')
    [Environment]::SetEnvironmentVariable('ICB_DIAGNOSTIC_VERBOSE', $previousVerbose, 'Process')
    Pop-Location
}
