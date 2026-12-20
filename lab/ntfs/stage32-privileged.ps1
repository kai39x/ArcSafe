#requires -Version 5.1
#requires -RunAsAdministrator
#requires -Modules Hyper-V
param([Parameter(Mandatory)][ValidatePattern('^[a-f0-9]{32}$')][string]$RunId, [ValidateSet('ReFS','exFAT','FAT32')][string[]]$Filesystems = @('ReFS','exFAT','FAT32'), [switch]$Recovery, [switch]$Diagnostic)
$ErrorActionPreference = 'Stop'
$repo = (Resolve-Path "$PSScriptRoot\..\..").Path
$evidence = Join-Path $repo "lab\ntfs\results\stage32-powerloss-$RunId"
New-Item -ItemType Directory -Path $evidence | Out-Null
$results = @()
Start-Transcript -LiteralPath "$evidence\host-transcript.log" | Out-Null
try {
    foreach ($filesystem in $Filesystems) {
        $caseId = [guid]::NewGuid().ToString('N')
        $root = Join-Path $repo "target\verification-privileged-$caseId"
        $out = Join-Path $evidence $filesystem
        New-Item -ItemType Directory -Path $root,$out | Out-Null
        $cli = if ($filesystem -eq 'ReFS') { "$repo\target\stage32-refs-candidate\arcsafe.exe" } else { "$repo\target\stage32-fat-candidate\arcsafe.exe" }
        if ($Recovery -and $filesystem -eq 'ReFS') { $cli = "$repo\target\stage32-refs-recovery\arcsafe.exe" }
        if ($Recovery -and $filesystem -ne 'ReFS') { $cli = "$repo\target\stage32-fat-recovery\arcsafe.exe" }
        $record = [ordered]@{filesystem=$filesystem; root=$root; cliSha256=(Get-FileHash -LiteralPath $cli).Hash; status='RUNNING'; error=$null}
        $results += $record
        ConvertTo-Json -InputObject @($results) -Depth 5 | Set-Content -LiteralPath "$evidence\progress.json" -Encoding UTF8
        try {
            & "$PSScriptRoot\verification-vm-matrix.ps1" -CliPath $cli -RunRoot $root -Evidence $out -Stage32 -Filesystem $filesystem -Stage32Diagnostic:$Diagnostic
            $record.status = 'PASS'
        } catch {
            $record.status = 'FAIL'
            $record.error = $_.Exception.Message
            $_ | Out-String | Set-Content -LiteralPath "$out\error.txt"
        }
        ConvertTo-Json -InputObject @($results) -Depth 5 | Set-Content -LiteralPath "$evidence\progress.json" -Encoding UTF8
    }
    'complete' | Set-Content -LiteralPath "$evidence\state.txt"
} finally { Stop-Transcript | Out-Null }
