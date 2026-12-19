#requires -Version 5.1
#requires -RunAsAdministrator
#requires -Modules Hyper-V
param([Parameter(Mandatory)][string]$RunId)
$ErrorActionPreference = 'Stop'
if ($RunId -notmatch '^[a-f0-9]{32}$') { throw 'Invalid run ID' }
$repo = (Resolve-Path "$PSScriptRoot\..\..").Path
$root = Join-Path $repo "target\verification-privileged-$RunId"
$evidence = Join-Path $repo "lab\ntfs\results\verification-physical-$RunId"
New-Item -ItemType Directory -Path $root,$evidence -Force | Out-Null
$cli = Join-Path $repo 'target\x86_64-pc-windows-msvc\release\arcsafe.exe'
Start-Transcript -LiteralPath "$evidence\host-transcript.log" | Out-Null
try {
    'elevated' | Set-Content -LiteralPath "$root\state.txt"
    $attempt = 0
    $full = $false
    do {
        $attempt++
        "disk-full-running-$attempt" | Set-Content -LiteralPath "$root\state.txt"
        try {
            & "$PSScriptRoot\verification-full-volume.ps1" -CliPath $cli -ReportPath "$evidence\disk-full-$attempt.json"
            $full = $true
            "disk-full-passed" | Set-Content -LiteralPath "$root\state.txt"
        } catch {
            Write-Host "Disk-full attempt failed: $($_.Exception.Message)"
            "disk-full-failed-$attempt" | Set-Content -LiteralPath "$root\state.txt"
            $deadline = (Get-Date).AddMinutes(20)
            while (!(Test-Path -LiteralPath "$root\retry-full-$attempt") -and !(Test-Path -LiteralPath "$root\stop") -and (Get-Date) -lt $deadline) {
                Start-Sleep -Seconds 2
            }
            if (!(Test-Path -LiteralPath "$root\retry-full-$attempt")) { return }
        }
    } until ($full)
    $deadline = (Get-Date).AddMinutes(20)
    while (!(Test-Path -LiteralPath "$root\run-vm") -and !(Test-Path -LiteralPath "$root\stop") -and (Get-Date) -lt $deadline) {
        Start-Sleep -Seconds 2
    }
    if (!(Test-Path -LiteralPath "$root\run-vm")) { return }
    'vm-running' | Set-Content -LiteralPath "$root\state.txt"
    & "$PSScriptRoot\verification-vm-matrix.ps1" -CliPath $cli -RunRoot $root -Evidence $evidence
    'all-passed' | Set-Content -LiteralPath "$root\state.txt"
} catch {
    Write-Host "Verification stopped: $($_.Exception.Message)"
    $_ | Out-String | Set-Content -LiteralPath "$root\error.txt"
    'failed' | Set-Content -LiteralPath "$root\state.txt"
    throw
} finally {
    Stop-Transcript | Out-Null
}
