# Windows x64, PowerShell 5.1+. Check never starts the desktop app.
[CmdletBinding()]
param(
    [ValidateSet('Check', 'Baseline', 'Small', 'Receipt', 'Callback', 'Batch')]
    [string]$Mode = 'Check',
    [ValidatePattern('^[a-zA-Z0-9_-]{1,32}$')]
    [string]$RunId = 'first'
)

$ErrorActionPreference = 'Stop'
if ($env:OS -ne 'Windows_NT') { throw 'Run this script on Windows x64.' }
$target = 'x86_64-pc-windows-msvc'
$workspace = (Get-Item -LiteralPath (Join-Path $PSScriptRoot '..')).FullName
$qaRoot = Join-Path $env:LOCALAPPDATA "CopiaGo-Roadmap-QA\$RunId"
$buildDir = Join-Path $workspace 'target'
$exe = Join-Path $buildDir "$target\release\copiago.exe"

function Invoke-RoadmapCargo([string[]]$CargoArgs) {
    & cargo @CargoArgs
    if ($LASTEXITCODE -ne 0) { throw "cargo $CargoArgs failed ($LASTEXITCODE)" }
}

# Keep the caller's shell and installed copy independent of the experiment.
$variables = @{
    COPIAGO_SMALL_TUNNEL = '0'
    COPIAGO_RECEIPT = '0'
    COPIAGO_X_CALLBACK = '0'
    COPIAGO_BATCH = '0'
    ICB_DATA_DIR = (Join-Path $qaRoot 'data')
    ICB_INSTANCE_NAMESPACE = "CopiaGoRoadmap-$RunId"
    ICB_DIAGNOSTIC_FILE = $null
    ICB_NO_ACTIVATE = $null
}
$previous = @{}
# An empty namespace is invalid to CopiaGo. PowerShell 7.5+ can retain empty
# environment entries, so restore absent variables by removing them explicitly.
function Set-RoadmapEnvironment([string]$Name, $Value) {
    if ($null -eq $Value) {
        Remove-Item -LiteralPath "Env:$Name" -ErrorAction SilentlyContinue
    } else {
        [Environment]::SetEnvironmentVariable($Name, $Value, 'Process')
    }
}

Push-Location -LiteralPath $workspace
try {
    foreach ($name in $variables.Keys) {
        $previous[$name] = [Environment]::GetEnvironmentVariable($name, 'Process')
        Set-RoadmapEnvironment $name $variables[$name]
    }
    $version = & rustc -vV
    if ($LASTEXITCODE -ne 0 -or $version -notcontains "host: $target") {
        throw "Expected $target. Check rustup, the MSVC tools and Windows SDK."
    }
    $version
    if ($Mode -eq 'Check') {
        Invoke-RoadmapCargo @('fmt', '--all', '--', '--check')
        Invoke-RoadmapCargo @('clippy', '--workspace', '--all-targets', '--locked', '--', '-D', 'warnings')
        Invoke-RoadmapCargo @('test', '--workspace', '--locked')
        $env:COPIAGO_SMALL_TUNNEL = '1'
        Invoke-RoadmapCargo @('test', '--locked', '-p', 'copiago-app', '--bin', 'copiago', 'file_send::tests')
        $env:COPIAGO_SMALL_TUNNEL = '0'
        Invoke-RoadmapCargo @('build', '--release', '--locked', '--target', $target, '--target-dir', $buildDir, '--bin', 'copiago')
        if (!(Test-Path -LiteralPath $exe -PathType Leaf)) { throw 'Missing release executable.' }
        $samples = Join-Path $qaRoot ('samples-' + [Guid]::NewGuid().ToString('N'))
        [void][IO.Directory]::CreateDirectory($qaRoot)
        Invoke-RoadmapCargo @('run', '--locked', '-p', 'copiago-app', '--example', 'roadmap_samples', '--', $samples)
        Write-Output "Samples: $samples"
        Write-Output "Executable: $exe"
        return
    }

    if (!(Test-Path -LiteralPath $exe -PathType Leaf)) { throw 'Run Check first.' }
    if (Get-Process -Name copiago -ErrorAction SilentlyContinue) {
        throw 'Exit CopiaGo from the tray before changing modes.'
    }
    if ($Mode -in 'Small', 'Receipt', 'Callback') { $env:COPIAGO_SMALL_TUNNEL = '1' }
    if ($Mode -in 'Receipt', 'Callback') { $env:COPIAGO_RECEIPT = '1' }
    if ($Mode -eq 'Callback') { $env:COPIAGO_X_CALLBACK = '1' }
    if ($Mode -eq 'Batch') { $env:COPIAGO_BATCH = '1' }
    $process = Start-Process -FilePath $exe -WorkingDirectory (Split-Path -Parent $exe) -PassThru
    Write-Output "Mode: $Mode  PID: $($process.Id)"
    Write-Output "Log: $env:ICB_DATA_DIR\diagnostic.log"
} finally {
    foreach ($name in $previous.Keys) {
        Set-RoadmapEnvironment $name $previous[$name]
    }
    Pop-Location
}
