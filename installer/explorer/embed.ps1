[CmdletBinding()]
param([Parameter(Mandatory)][string]$Directory)
$ErrorActionPreference = 'Stop'

# Compile the deployment commands into Inno's setup/uninstaller. Only the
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
