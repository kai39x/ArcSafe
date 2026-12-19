#requires -Version 5.1
#requires -RunAsAdministrator
#requires -Modules Hyper-V
param([Parameter(Mandatory)][ValidatePattern('^[a-f0-9]{32}$')][string]$RunId)
$ErrorActionPreference = 'Stop'
$repo = (Resolve-Path "$PSScriptRoot\..\..").Path
$root = Join-Path $repo "target\verification-privileged-$RunId"
$evidence = Join-Path $repo "lab\ntfs\results\stage28-powerloss-$RunId"
New-Item -ItemType Directory -Path $root,$evidence -Force | Out-Null
$cli = Join-Path $repo 'target\stage28-delivery\ArcSafe-Windows-x64\arcsafe.exe'
$expected = (Get-Content -LiteralPath "$repo\target\stage28-delivery\SHA256SUMS.txt" |
    Where-Object { $_ -match '  ArcSafe-Windows-x64/arcsafe\.exe$' }).Split(' ')[0]
if ((Get-FileHash -LiteralPath $cli).Hash -ine $expected) { throw 'Stage 28 portable CLI checksum differs' }
Start-Transcript -LiteralPath "$evidence\host-transcript.log" | Out-Null
try {
    'vm-running' | Set-Content -LiteralPath "$root\state.txt"
    & "$PSScriptRoot\verification-vm-matrix.ps1" -CliPath $cli -RunRoot $root -Evidence $evidence -Stage28
    'all-passed' | Set-Content -LiteralPath "$root\state.txt"
} catch {
    $_ | Out-String | Set-Content -LiteralPath "$root\error.txt"
    'failed' | Set-Content -LiteralPath "$root\state.txt"
    throw
} finally { Stop-Transcript | Out-Null }
