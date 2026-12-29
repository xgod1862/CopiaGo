# Exercise the optional signed installer path in the disposable Windows runner.
# No trust changes, install, registration or upload of the test package.
[CmdletBinding()]
param([Parameter(Mandatory)][string]$IsccPath)
$ErrorActionPreference = 'Stop'
$root = (Get-Item -LiteralPath (Join-Path $PSScriptRoot '..')).FullName
$stage = Join-Path $env:TEMP ('CopiaGo-explorer-' + [guid]::NewGuid().ToString('N'))
$payload = Join-Path $stage 'payload'
$extension = Join-Path $stage 'extension'
$exe = Join-Path $payload 'copiago.exe'
$cert = $null
try {
    [void][IO.Directory]::CreateDirectory((Join-Path $payload 'licenses'))
    Copy-Item -LiteralPath (Join-Path $root 'target\x86_64-pc-windows-msvc\release\copiago.exe') -Destination $exe
    Copy-Item -LiteralPath (Join-Path $root 'LICENSE') -Destination $payload
    Copy-Item -LiteralPath (Join-Path $root 'installer\licenses\heifer.txt') -Destination (Join-Path $payload 'licenses')
    $cert = New-SelfSignedCertificate -Type CodeSigningCert -Subject 'CN=CopiaGo CI Test' -KeyExportPolicy NonExportable -CertStoreLocation Cert:\CurrentUser\My -NotAfter (Get-Date).AddDays(1)
    & (Join-Path $root 'installer\explorer\package.ps1') -StagedExe $exe -Directory $extension -Publisher $cert.Subject -Architecture x64
    # Explorer loads the factory by name. A successful link alone is insufficient.
    $exports = & dumpbin.exe /nologo /exports (Join-Path $extension 'CopiaGoExplorer.dll')
    if ($LASTEXITCODE -ne 0 -or !($exports -cmatch '\sDllGetClassObject(\s|$)') -or
        !($exports -cmatch '\sDllCanUnloadNow(\s|$)')) {
        throw 'Missing Explorer COM entry points.'
    }
    & (Join-Path $root 'installer\explorer\embed.ps1') -Directory $stage
    $signer = 'signtool.exe sign /fd SHA256 /sha1 ' + $cert.Thumbprint + ' $f'
    & $IsccPath "/DPayloadDir=$payload" "/DExplorerDir=$extension" "/DDeploymentDir=$stage" "/O$stage" /DSignRelease "/SCopiaGoRelease=$signer" (Join-Path $root 'installer\setup.iss')
    if ($LASTEXITCODE -ne 0) { throw 'Signed Explorer installer compilation failed.' }
    $installer = Get-ChildItem -LiteralPath $stage -File -Filter 'CopiaGo-Setup-*.exe'
    if (!$installer -or $installer.Length -gt 6000000) { throw 'Missing or oversized Explorer installer.' }
    foreach ($path in $exe, $installer.FullName, (Join-Path $extension 'CopiaGoExplorer.dll'), (Join-Path $extension 'CopiaGo.Explorer.msix')) {
        # An untrusted test certificate checks signer identity, not trust.
        $signature = Get-AuthenticodeSignature -LiteralPath $path
        if ($signature.SignerCertificate.Thumbprint -ne $cert.Thumbprint -or $signature.Status -eq 'HashMismatch') {
            throw "Unexpected signature on $path."
        }
    }
    & mt.exe -nologo "-inputresource:$exe;#1" "-out:$stage\verified.manifest"
    if ($LASTEXITCODE -ne 0) { throw 'Failed to read application identity.' }
    [xml]$app = Get-Content -LiteralPath (Join-Path $stage 'verified.manifest') -Raw
    $identity = $app.GetElementsByTagName('msix', 'urn:schemas-microsoft-com:msix.v1')
    if ($identity.Count -ne 1 -or $identity[0].publisher -ne $cert.Subject -or
        $identity[0].packageName -ne 'Xgod.CopiaGo.Explorer' -or $identity[0].applicationId -ne 'CopiaGo') {
        throw 'Executable identity mismatch.'
    }
    Write-Host 'Explorer DLL, MSIX, application and installer test signatures checked.'
} finally {
    if ($cert) { Remove-Item -LiteralPath $cert.PSPath -DeleteKey -ErrorAction Stop }
    if (Test-Path -LiteralPath $stage) { Remove-Item -LiteralPath $stage -Recurse -Force }
}
