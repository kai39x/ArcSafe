#requires -Version 5.1
#requires -RunAsAdministrator
#requires -Modules Hyper-V
param([Parameter(Mandatory)][string]$RunId,[Parameter(Mandatory)][string]$CaseId)
$ErrorActionPreference = 'Stop'
if ($RunId -notmatch '^[a-f0-9]{32}$' -or $CaseId -notmatch '^[a-f0-9]{32}$') { throw 'Invalid generated IDs' }
$repo = (Resolve-Path "$PSScriptRoot\..\..").Path
$root = Join-Path $repo "target\verification-privileged-$RunId"
$evidence = Join-Path $repo "lab\ntfs\results\verification-physical-$RunId"
$vmName = (Get-Content -LiteralPath "$root\vm-name.txt").Trim()
$vm = Get-VM -Name $vmName
$source = Join-Path $root 'data.vhdx'
if ($vm.Name -notmatch '^ArcSafe-Verification-[a-f0-9]{32}$' -or $vm.State -ne 'Off' -or
    @(Get-VMHardDiskDrive -VM $vm | Where-Object Path -eq $source).Count -ne 1) {
    throw 'Expected stopped dedicated guest and exact data disk'
}
$copy = Join-Path $root "diagnostic-$CaseId.vhdx"
Start-Transcript -LiteralPath "$evidence\diagnostic-$CaseId.log" | Out-Null
try {
    if (Test-Path -LiteralPath $copy) { throw 'Diagnostic destination exists' }
    Copy-Item -LiteralPath $source -Destination $copy
    if ((Get-FileHash -LiteralPath $copy).Hash -ne (Get-FileHash -LiteralPath $source).Hash) {
        throw 'Diagnostic copy differs'
    }
    $attached = Mount-VHD -Path $copy -ReadOnly -NoDriveLetter -PassThru
    try {
        $disk = $attached | Get-Disk
        if ($disk.IsBoot -or $disk.IsSystem -or -not $disk.IsReadOnly -or
            (Get-VHD -Path $copy).DiskNumber -ne $disk.Number) { throw 'Unexpected diagnostic disk' }
        if ($disk.IsOffline) { Set-Disk -Number $disk.Number -IsOffline $false }
        $partition = @(Get-Partition -DiskNumber $disk.Number | Where-Object {
            ($_ | Get-Volume -ErrorAction SilentlyContinue).FileSystemLabel -eq 'ArcSafeLab'
        })
        if ($partition.Count -ne 1) { throw 'Lab data partition missing' }
        $guest = Get-Content -LiteralPath "$evidence\guest-environment.json" -Raw | ConvertFrom-Json
        if ([string]$partition[0].Guid -ne $guest.partition) { throw 'Unexpected guest partition identity' }
        if (Get-Volume -DriveLetter R -ErrorAction SilentlyContinue) { throw 'Host R: is occupied' }
        Add-PartitionAccessPath -DiskNumber $disk.Number -PartitionNumber $partition[0].PartitionNumber -AccessPath 'R:\'
        try {
            $case = "R:\ArcSafeCases\Verification-$CaseId"
            $data = @{}
            Get-ChildItem -LiteralPath $case -Recurse -Force -File | ForEach-Object {
                $relative = $_.FullName.Substring($case.Length+1)
                $data[$relative] = @{length=$_.Length; sha256=(Get-FileHash -LiteralPath $_.FullName).Hash.ToLowerInvariant()}
            }
            Copy-Item -LiteralPath "$case\manifest.json" -Destination "$evidence\diagnostic-manifest-$CaseId.json"
            $manifestError = $null
            try { $manifest = Get-Content -LiteralPath "$case\manifest.json" -Raw | ConvertFrom-Json }
            catch { $manifestError = $_.Exception.Message }
            $cli = Join-Path $repo 'target\x86_64-pc-windows-msvc\release\arcsafe.exe'
            $info = New-Object System.Diagnostics.ProcessStartInfo
            $info.FileName = $cli
            $info.Arguments = 'status "{0}" --verify-json' -f "$case\journal"
            $info.UseShellExecute = $false
            $info.RedirectStandardOutput = $true
            $info.RedirectStandardError = $true
            $info.CreateNoWindow = $true
            $proc = [Diagnostics.Process]::Start($info)
            $stderr = $proc.StandardError.ReadToEndAsync()
            $stdout = $proc.StandardOutput.ReadToEnd()
            $proc.WaitForExit()
            @{files=$data; manifestError=$manifestError; statusStdout=$stdout;
              statusStderr=$stderr.Result; statusExit=$proc.ExitCode} |
                ConvertTo-Json -Depth 8 | Set-Content -LiteralPath "$evidence\diagnostic-$CaseId.json" -Encoding UTF8
        } finally {
            Remove-PartitionAccessPath -DiskNumber $disk.Number -PartitionNumber $partition[0].PartitionNumber -AccessPath 'R:\'
        }
    } finally { Dismount-VHD -Path $copy }
    'done' | Set-Content -LiteralPath "$root\diagnostic-state.txt"
} catch {
    $_ | Out-String | Set-Content -LiteralPath "$root\diagnostic-error.txt"
    'failed' | Set-Content -LiteralPath "$root\diagnostic-state.txt"
    throw
} finally { Stop-Transcript | Out-Null }
