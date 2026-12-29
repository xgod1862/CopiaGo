# Embedded in the signed setup and uninstaller. No command text comes from
# installation paths, registry data or the publisher. Keep literals single-quoted.
function Get-CopiaGoExplorerIdentity([string]$Directory, [string]$Mode) {
    $package = Join-Path $Directory 'CopiaGo.Explorer.msix'
    $signature = Get-AuthenticodeSignature -LiteralPath $package
    $extension = Get-AuthenticodeSignature -LiteralPath (Join-Path $Directory 'CopiaGoExplorer.dll')
    if ($signature.Status -ne 'Valid' -or $extension.Status -ne 'Valid' -or
        !$signature.SignerCertificate.Subject -or
        $signature.SignerCertificate.Subject -ne $extension.SignerCertificate.Subject) {
        throw 'Cannot verify Explorer publisher.'
    }
    # After a switch to a classic-only build the main executable may be
    # unsigned. Removal still requires both signed extension files and a
    # matching live registration at this exact external path.
    if ($Mode -eq 'Install') {
        $executable = Get-AuthenticodeSignature -LiteralPath (Join-Path $Directory 'copiago.exe')
        if ($executable.Status -ne 'Valid' -or
            $signature.SignerCertificate.Subject -ne $executable.SignerCertificate.Subject) {
            throw 'Cannot verify application publisher.'
        }
    }
    Add-Type -AssemblyName System.IO.Compression.FileSystem
    $archive = [IO.Compression.ZipFile]::OpenRead($package)
    try {
        $reader = [IO.StreamReader]::new($archive.GetEntry('AppxManifest.xml').Open())
        try { [xml]$manifest = $reader.ReadToEnd() } finally { $reader.Dispose() }
    } finally { $archive.Dispose() }
    $identity = $manifest.Package.Identity
    if ($identity.GetAttribute('Name') -ne 'Xgod.CopiaGo.Explorer' -or
        $identity.Publisher -ne $signature.SignerCertificate.Subject) {
        throw 'Unexpected Explorer identity.'
    }
    [pscustomobject]@{
        Publisher = $identity.Publisher
        Version = [version]$identity.Version
        Architecture = $identity.ProcessorArchitecture
        Directory = $Directory
        Path = $package
    }
}

function Get-CopiaGoExplorerRegistration([string]$Publisher, [string]$Name = 'Xgod.CopiaGo.Explorer') {
    $packages = @(Get-AppxPackage -Name $Name -ErrorAction Stop |
        Where-Object { $_.Name -eq $Name -and $_.Publisher -eq $Publisher })
    if (!$packages.Count) { return }
    if ($packages.Count -ne 1) { throw 'Ambiguous Explorer registration.' }
    $package = $packages[0]
    $manager = [Windows.Management.Deployment.PackageManager, Windows.Management.Deployment, ContentType=WindowsRuntime]::new()
    $sid = [Security.Principal.WindowsIdentity]::GetCurrent().User.Value
    $current = $manager.FindPackageForUser($sid, $package.PackageFullName)
    # InstallLocation points to the MSIX metadata, not to the external application.
    if (!$current.UserExternalPath -or $current.Id.Publisher -ne $Publisher -or
        $current.Id.FullName -ne $package.PackageFullName) {
        throw 'Unknown Explorer owner.'
    }
    [pscustomobject]@{
        FullName = $package.PackageFullName
        Development = $package.IsDevelopmentMode
        Publisher = $package.Publisher
        Version = [version]$package.Version
        Architecture = $package.Architecture.ToString()
        Directory = $current.UserExternalPath.TrimEnd('\')
    }
}

function Move-CopiaGoExplorerVerb([string]$OldDirectory, [string]$Directory) {
    # Preserve an existing opt-in only if the previous installed copy owns it.
    $root = [Microsoft.Win32.Registry]::CurrentUser
    $class = '{5966BB35-9E5D-44EC-85DD-72B821319DCC}'
    $server = $root.OpenSubKey(('Software\Classes\CLSID\' + $class + '\LocalServer32'), $true)
    if (!$server) { return }
    try {
        $quote = [char]34
        $old = [string]$quote + (Join-Path $OldDirectory 'copiago.exe') + $quote + ' --explorer-server'
        if ($server.GetValue('') -ne $old) { return }
        $verb = $root.OpenSubKey('Software\Classes\*\shell\CopiaGo.Send', $true)
        if (!$verb) { return }
        try {
            $command = $verb.OpenSubKey('command')
            if (!$command) { return }
            try {
                if ($command.GetValue('DelegateExecute') -ne $class -or
                    $verb.GetValue('MultiSelectModel') -ne 'Player') { return }
            } finally { $command.Dispose() }
            $path = [string]$quote + (Join-Path $Directory 'copiago.exe') + $quote
            $server.SetValue('', $path + ' --explorer-server')
            $verb.SetValue('Icon', $path + ',0')
        } finally { $verb.Dispose() }
    } finally { $server.Dispose() }
}

function Sync-CopiaGoExplorerPackage([ValidateSet('Install','Remove')][string]$Mode) {
    $ErrorActionPreference = 'Stop'
    $target = Get-CopiaGoExplorerIdentity (Get-Location).Path $Mode
    $old = Get-CopiaGoExplorerRegistration $target.Publisher
    if ($old -and $old.Publisher -ne $target.Publisher) { throw 'Explorer publisher mismatch.' }
    $sameDirectory = $old -and $old.Directory -eq $target.Directory
    $sameBuild = $old -and $old.Version -eq $target.Version -and $old.Architecture -eq $target.Architecture
    if ($Mode -eq 'Remove') {
        # An old uninstaller must not detach a relocated or upgraded registration.
        # A failed in-place update may leave an older registration behind.
        if ($sameDirectory -and $old.Version -le $target.Version) {
            Remove-AppxPackage -Package $old.FullName -ErrorAction Stop
            if (Get-CopiaGoExplorerRegistration $target.Publisher) { throw 'Explorer removal failed.' }
        }
        return
    }
    if ($sameDirectory -and $sameBuild) { return }
    if ($old -and $old.Version -gt $target.Version) { throw 'A newer Explorer command is installed.' }
    if ($old -and !$sameDirectory) {
        Move-CopiaGoExplorerVerb $old.Directory $target.Directory
    }
    # Windows may ignore an unchanged package version even if ExternalLocation moved.
    if ($old -and (!$sameDirectory -or $old.Version -eq $target.Version)) {
        Remove-AppxPackage -Package $old.FullName -ErrorAction Stop
    }
    Add-AppxPackage -Path $target.Path -ExternalLocation $target.Directory -ErrorAction Stop
    $registered = Get-CopiaGoExplorerRegistration $target.Publisher
    if (!$registered -or $registered.Directory -ne $target.Directory -or
        $registered.Publisher -ne $target.Publisher -or $registered.Version -ne $target.Version -or
        $registered.Architecture -ne $target.Architecture) {
        throw 'Explorer registration did not match the installed copy.'
    }
}
