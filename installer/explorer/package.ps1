# Optional signed Windows 11 package. All outputs are confined to the temporary
# packaging directory. ISCC signs the executable, DLL and MSIX after this step.
[CmdletBinding()]
param(
    [Parameter(Mandatory)][string]$StagedExe,
    [Parameter(Mandatory)][string]$Directory,
    [Parameter(Mandatory)][string]$Publisher,
    [Parameter(Mandatory)][ValidateSet('x64', 'arm64')][string]$Architecture
)
$ErrorActionPreference = 'Stop'
if ($env:VSCMD_ARG_TGT_ARCH -ne $Architecture) {
    throw "Run in the Visual Studio developer shell targeting $Architecture."
}
& (Join-Path $PSScriptRoot '..\..\scripts\test-explorer-deploy.ps1')
$identityDir = Join-Path $Directory 'identity'
[void][IO.Directory]::CreateDirectory($identityDir)
$exe = Get-Item -LiteralPath $StagedExe
$v = $exe.VersionInfo
[xml]$package = Get-Content -LiteralPath (Join-Path $PSScriptRoot 'AppxManifest.xml') -Raw
$package.Package.Identity.Publisher = $Publisher
$package.Package.Identity.Version = "$($v.FileMajorPart).$($v.FileMinorPart).$($v.FileBuildPart).$($v.FilePrivatePart)"
$package.Package.Identity.ProcessorArchitecture = $Architecture
$package.Save((Join-Path $identityDir 'AppxManifest.xml'))

# The external content must match the registered MSIX identity exactly.
$manifest = Join-Path $Directory 'copiago.manifest'
& mt.exe -nologo "-inputresource:$StagedExe;#1" "-out:$manifest"
if ($LASTEXITCODE -ne 0) { throw 'Cannot read staged application manifest.' }
[xml]$app = Get-Content -LiteralPath $manifest -Raw
$identity = $app.CreateElement('msix', 'urn:schemas-microsoft-com:msix.v1')
$identity.SetAttribute('publisher', $Publisher)
$identity.SetAttribute('packageName', $package.Package.Identity.GetAttribute('Name'))
$identity.SetAttribute('applicationId', $package.Package.Applications.Application.GetAttribute('Id'))
[void]$app.DocumentElement.AppendChild($identity)
$app.Save($manifest)
& mt.exe -nologo -manifest $manifest "-outputresource:$StagedExe;#1"
if ($LASTEXITCODE -ne 0) { throw 'Cannot embed the Explorer package identity.' }

# The package references the existing PNG frame of the application icon.
$ico = [IO.File]::ReadAllBytes((Join-Path $PSScriptRoot '..\..\assets\copiago.ico'))
$count = [BitConverter]::ToUInt16($ico, 4)
for ($i = 0; $i -lt $count; $i++) {
    $entry = 6 + 16 * $i
    if ($ico[$entry] -ne 0 -or $ico[$entry + 1] -ne 0) { continue }
    $size = [BitConverter]::ToInt32($ico, $entry + 8)
    $start = [BitConverter]::ToInt32($ico, $entry + 12)
    if ([BitConverter]::ToUInt32($ico, $start) -ne 0x474E5089) { continue }
    [IO.File]::WriteAllBytes((Join-Path $Directory 'ExplorerLogo.png'), $ico[$start..($start + $size - 1)])
    break
}
if (!(Test-Path -LiteralPath (Join-Path $Directory 'ExplorerLogo.png'))) {
    throw 'Expected a 256-pixel PNG in copiago.ico.'
}
Push-Location -LiteralPath $Directory
try {
    & cl.exe /nologo /std:c++17 /MT /Os /EHsc /LD (Join-Path $PSScriptRoot 'command.cpp') /Fe:CopiaGoExplorer.dll /link ole32.lib advapi32.lib shlwapi.lib uuid.lib
    if ($LASTEXITCODE -ne 0) { throw 'Explorer command build failed.' }
    & makeappx.exe pack /o /d $identityDir /nv /p CopiaGo.Explorer.msix
    if ($LASTEXITCODE -ne 0) { throw 'Explorer identity package build failed.' }
} finally {
    Pop-Location
}

# Compile the deployment commands into Inno's signed setup/uninstaller. Only the
# static script and one of two fixed verbs become command text. No runtime PS1
# loading, execution policy change, certificate installation or path interpolation.
$deploy = Get-Content -LiteralPath (Join-Path $PSScriptRoot 'deploy.ps1')
$code = foreach ($line in $deploy) {
    if (!$line.Trim() -or $line.TrimStart().StartsWith('#')) { continue }
    if ($line.Contains('"')) { throw 'Unexpected double quote in deploy.ps1.' }
    "    '" + $line.Replace("'", "''") + "' + #13#10 +"
}
$script = @('function ExplorerDeployment: String;', 'begin', '  Result :=') + $code + @("    '';", 'end;')
[IO.File]::WriteAllLines((Join-Path $Directory 'deployment-source.iss'), [string[]]$script)
