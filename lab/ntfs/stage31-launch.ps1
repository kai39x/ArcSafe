param([Parameter(Mandatory)][ValidatePattern('^[a-f0-9]{32}$')][string]$RunId)
$ErrorActionPreference = 'Stop'
$repo = (Resolve-Path "$PSScriptRoot\..\..").Path
$log = Join-Path $repo "target\stage31-launch-$RunId.log"
try {
    "Launcher started $(Get-Date -Format o)" | Set-Content -LiteralPath $log -Encoding Unicode
    & "$PSScriptRoot\stage31-privileged.ps1" -RunId $RunId *>> $log
} catch {
    $_ | Out-String | Add-Content -LiteralPath $log
    exit 1
}
