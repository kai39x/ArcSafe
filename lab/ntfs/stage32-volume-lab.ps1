#requires -RunAsAdministrator
#requires -Modules Hyper-V
param([Parameter(Mandatory)][ValidatePattern('^[a-f0-9]{32}$')][string]$RunId,[switch]$OnlyReFS,[switch]$QualifiedReFS,[string]$CliPath)
$ErrorActionPreference = 'Stop'
$repo = (Resolve-Path "$PSScriptRoot\..\..").Path
$root = Join-Path $repo "target\stage32-vhd-$RunId"
$evidence = Join-Path $repo "lab\ntfs\results\stage32-filesystems-$RunId"
New-Item -ItemType Directory -Path $root,$evidence | Out-Null
$cli = if ($CliPath) { (Resolve-Path -LiteralPath $CliPath).Path } else { Join-Path $repo 'target\stage32-delivery\ArcSafe-Windows-x64\arcsafe.exe' }
$results = @()
Start-Transcript -Path "$evidence\host-transcript.log" | Out-Null
try {
    $filesystems = if ($OnlyReFS) {@('ReFS')} else {@('exFAT','FAT32','ReFS')}
    foreach ($filesystem in $filesystems) {
        $vhdPath = Join-Path $root "$filesystem.vhdx"
        $record = [ordered]@{filesystem=$filesystem;status='NOT RUN';reason=$null}
        try {
            $capacity = if ($filesystem -eq 'ReFS') {64GB} else {2GB}
            $vhd = New-VHD -Dynamic -Path $vhdPath -SizeBytes $capacity
            $disk = Mount-VHD -Path $vhd.Path -NoDriveLetter -PassThru | Get-Disk
            if ($disk.IsBoot -or $disk.IsSystem -or $disk.PartitionStyle -ne 'RAW' -or $disk.Size -ne $capacity -or (Get-VHD -Path $vhdPath).DiskNumber -ne $disk.Number) {throw 'Unexpected test disk identity'}
            if ($disk.IsOffline) { Set-Disk -Number $disk.Number -IsOffline $false }
            if ($disk.IsReadOnly) { Set-Disk -Number $disk.Number -IsReadOnly $false }
            Initialize-Disk -Number $disk.Number -PartitionStyle GPT
            $partition = New-Partition -DiskNumber $disk.Number -UseMaximumSize -AssignDriveLetter
            # Format only the partition just created inside the verified disposable VHD.
            try {
                $volume = Format-Volume -Partition $partition -FileSystem $filesystem -NewFileSystemLabel 'ArcSafe32' -Confirm:$false
                $record.format = 'standard'
            } catch {
                if ($filesystem -ne 'ReFS' -or !(Get-Command Format-Volume).Parameters.ContainsKey('DevDrive')) {throw}
                # Windows client editions can allow ReFS only as a Dev Drive.
                # This is still the newly created partition on our own VHD.
                $volume = Format-Volume -Partition $partition -FileSystem ReFS -DevDrive -NewFileSystemLabel 'ArcSafe32' -Confirm:$false -Force
                $record.format = 'DevDrive'
            }
            if ($volume.FileSystem -ine $filesystem -or !$volume.DriveLetter) {throw 'Unexpected test volume'}
            $record.volume = [string]$volume.DriveLetter
            $record.status = 'FAIL'
            $env:PYTHONUTF8 = '1'
            $flags = @()
            if ($QualifiedReFS) { $flags += '--qualified-refs' }
            python "$PSScriptRoot\stage32_filesystems.py" $cli "$($volume.DriveLetter):\" $filesystem "$evidence\$filesystem.json" @flags
            if ($LASTEXITCODE -ne 0) {throw 'CLI filesystem lab failed'}
            $record.status = 'PASS'
        } catch {
            $record.reason = $_.Exception.Message
            Write-Host "$filesystem $($record.status): $($record.reason)"
        } finally {
            if (Test-Path -LiteralPath $vhdPath) {
                $resolved = (Resolve-Path -LiteralPath $vhdPath).Path
                if ((Split-Path -Parent $resolved) -ine $root -or (Split-Path -Leaf $resolved) -ine "$filesystem.vhdx") {throw 'Unexpected cleanup path'}
                if ((Get-VHD -Path $resolved).Attached) { Dismount-VHD -Path $resolved }
                Remove-Item -LiteralPath $resolved -Force
            }
        }
        $results += $record
        $results | ConvertTo-Json -Depth 5 | Set-Content -LiteralPath "$evidence\progress.json" -Encoding UTF8
    }
    'complete' | Set-Content -LiteralPath "$root\state.txt"
} finally { Stop-Transcript | Out-Null }
