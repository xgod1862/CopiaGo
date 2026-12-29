# Opt-in Windows 11 test of the real Explorer DLL without a production signing
# certificate. Requires Developer Mode. Never enable it or change trust here.
[CmdletBinding()]
param([Parameter(Mandatory)][ValidateSet('Register','Remove')][string]$Mode)

$ErrorActionPreference = 'Stop'
$root = (Get-Item -LiteralPath (Join-Path $PSScriptRoot '..')).FullName
$directory = Join-Path $root 'target\explorer-development'
$name = 'Xgod.CopiaGo.Explorer.Dev'
$publisher = 'CN=CopiaGo Local Development'
$exe = Join-Path $directory 'copiago.exe'
. (Join-Path $root 'installer\explorer\deploy.ps1')

function Get-DevelopmentRegistration {
    $found = Get-CopiaGoExplorerRegistration $publisher $name
    if ($found -and (!$found.Development -or $found.Directory -ne $directory)) {
        throw 'Another checkout owns the development identity. Remove it from that checkout first.'
    }
    $found
}
$current = Get-DevelopmentRegistration
if ($Mode -eq 'Remove') {
    if ($current) {
        Remove-AppxPackage -Package $current.FullName -ErrorAction Stop
        if (Get-DevelopmentRegistration) { throw 'The development identity is still registered.' }
    }
    return
}
if ($current) { throw 'Already registered. Close the test copy and run -Mode Remove before rebuilding.' }
if (Get-AppxPackage -Name 'Xgod.CopiaGo.Explorer' -ErrorAction Stop) {
    throw 'Use a test account without the production Explorer extension.'
}
if ($env:VSCMD_ARG_TGT_ARCH -notin 'x64','arm64') { throw 'Use a native x64 or arm64 Visual Studio developer PowerShell.' }
$arch = $env:VSCMD_ARG_TGT_ARCH
$target = if ($arch -eq 'arm64') { 'aarch64-pc-windows-msvc' } else { 'x86_64-pc-windows-msvc' }
& cargo build --locked --release --manifest-path (Join-Path $root 'Cargo.toml') --target $target --target-dir (Join-Path $root 'target') -p copiago-app --bin copiago
if ($LASTEXITCODE -ne 0) { throw 'Application build failed.' }
[void][IO.Directory]::CreateDirectory($directory)
Copy-Item -LiteralPath (Join-Path $root "target\$target\release\copiago.exe") -Destination $exe -Force
& (Join-Path $root 'installer\explorer\package.ps1') -StagedExe $exe -Directory $directory -Publisher $publisher -Architecture $arch -Development
# Use a loose manifest under a separate identity. Only the current user is affected.
Add-AppxPackage -Path (Join-Path $directory 'identity\AppxManifest.xml') -Register -ExternalLocation $directory -ErrorAction Stop
if (!(Get-DevelopmentRegistration)) { throw 'Development registration not found.' }
Write-Output "Start $exe and enable Send to phone in Settings. Disable it and exit before -Mode Remove."
