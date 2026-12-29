# Offline tests. All package operations and registry mutations are test doubles.
[CmdletBinding()]
param()
$ErrorActionPreference = 'Stop'
. (Join-Path $PSScriptRoot '..\installer\explorer\deploy.ps1')
function Get-CopiaGoExplorerIdentity { $script:target }
function Get-CopiaGoExplorerRegistration { $script:active }
function Move-CopiaGoExplorerVerb {
    param($OldDirectory, $Directory)
    if ($OldDirectory -ne $script:active.Directory -or $Directory -ne $script:target.Directory) {
        throw 'Unexpected menu move.'
    }
    $script:events += 'move'
}
function Add-AppxPackage {
    [CmdletBinding()]
    param($Path, $ExternalLocation)
    if ($Path -ne $script:target.Path -or $ExternalLocation -ne $script:target.Directory) {
        throw 'Unexpected add target.'
    }
    $script:events += 'add'
    if (!$script:ignoreAdd) { $script:active = $script:target }
}
function Remove-AppxPackage {
    [CmdletBinding()]
    param($Package)
    if ($Package -ne 'owned-package') { throw 'Unexpected removal.' }
    $script:events += 'remove'
    $script:active = $null
}
foreach ($operation in 'Add-AppxPackage','Remove-AppxPackage') {
    if ((Get-Command $operation).CommandType -ne 'Function') { throw 'Test isolation failed.' }
}

function Test-Deployment {
    param([string]$Case, [string]$Expected, [string]$Mode = 'Install',
          [string]$OldPath = 'C:\New', [version]$OldVersion = '1.5.0.0',
          [string]$Publisher = 'CN=Example', [switch]$NoRegistration,
          [switch]$Reject, [switch]$IgnoreRegistration)
    $script:target = [pscustomobject]@{
        Path = 'C:\New\CopiaGo.Explorer.msix'
        Directory = 'C:\New'
        Publisher = 'CN=Example'
        Architecture = 'x64'
        Version = [version]'1.5.0.0'
    }
    $script:active = if (!$NoRegistration) {
        [pscustomobject]@{
            Directory = $OldPath
            Publisher = $Publisher
            Architecture = 'x64'
            Version = $OldVersion
            FullName = 'owned-package'
        }
    }
    $script:events = @()
    $script:ignoreAdd = $IgnoreRegistration
    $failure = $null
    try { Sync-CopiaGoExplorerPackage $Mode } catch { $failure = $_ }
    if (($script:events -join ',') -ne $Expected -or [bool]$failure -ne [bool]$Reject) {
        throw "$Case failed. Operations $($script:events), error $failure"
    }
}

Test-Deployment 'First registration' 'add' -NoRegistration
Test-Deployment 'Reinstall in place' ''
Test-Deployment 'Same-version move' 'move,remove,add' -OldPath 'D:\Old copy'
Test-Deployment 'Upgrade while moving' 'move,remove,add' -OldPath 'D:\Old copy' -OldVersion '1.4.0.0'
Test-Deployment 'Upgrade in place' 'add' -OldVersion '1.4.0.0'
Test-Deployment 'Do not downgrade' '' -OldVersion '1.6.0.0' -Reject
Test-Deployment 'Do not take over another publisher' '' -Publisher 'CN=Other' -Reject
Test-Deployment 'Registration silently failed' 'add' -NoRegistration -IgnoreRegistration -Reject
Test-Deployment 'Stale installer' '' -Mode Remove -OldPath 'D:\Other copy'
Test-Deployment 'Newer installed build' '' -Mode Remove -OldVersion '1.6.0.0'
Test-Deployment 'Uninstall other publisher' '' -Mode Remove -Publisher 'CN=Other' -Reject
Test-Deployment 'Remove old registration after failed upgrade' 'remove' -Mode Remove -OldVersion '1.4.0.0'
Test-Deployment 'Relocated old registration remains intact' '' -Mode Remove -OldVersion '1.4.0.0' -OldPath 'D:\Other'
Test-Deployment 'Uninstall current package' 'remove' -Mode Remove
Test-Deployment 'Uninstall twice' '' -Mode Remove -NoRegistration
Write-Output 'Explorer deployment tests passed.'
