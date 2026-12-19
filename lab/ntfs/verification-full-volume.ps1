#requires -Version 5.1
#requires -RunAsAdministrator
#requires -Modules Hyper-V
param(
    [Parameter(Mandatory)][string]$CliPath,
    [Parameter(Mandatory)][string]$ReportPath
)
$ErrorActionPreference = 'Stop'
$cli = (Resolve-Path -LiteralPath $CliPath).Path
$repo = (Resolve-Path "$PSScriptRoot\..\..").Path
$folder = New-Item -ItemType Directory -Path "$repo\target\ArcSafeFullLab-$([guid]::NewGuid())"
$vhdPath = Join-Path $folder.FullName 'disposable.vhdx'
$vhd = New-VHD -Path $vhdPath -Dynamic -SizeBytes 1536MB
if ($vhd.Attached -or $vhd.Path -cne $vhdPath) { throw 'Unexpected generated VHD' }
try {
    $attached = Mount-VHD -Path $vhdPath -PassThru
    $disk = @($attached | Get-Disk)
    $identity = Get-VHD -Path $vhdPath
    if ($disk.Count -ne 1 -or $identity.DiskNumber -ne $disk[0].Number -or
        $disk[0].IsBoot -or $disk[0].IsSystem -or $disk[0].PartitionStyle -ne 'RAW' -or
        $disk[0].Size -ne 1536MB) {
        throw 'Refusing to format anything other than the newly attached disposable VHD'
    }
    $number = $disk[0].Number
    Initialize-Disk -Number $number -PartitionStyle GPT
    if ((Get-VHD -Path $vhdPath).DiskNumber -ne $number) { throw 'Generated disk identity changed' }
    $partition = New-Partition -DiskNumber $number -UseMaximumSize -AssignDriveLetter
    if ($partition.DiskNumber -ne $number -or -not $partition.DriveLetter) { throw 'Unexpected disposable partition' }
    Format-Volume -Partition $partition -FileSystem NTFS -NewFileSystemLabel ArcSafeFullLab -Confirm:$false | Out-Null
    $volume = Get-Volume -DriveLetter $partition.DriveLetter
    if ($volume.FileSystem -ne 'NTFS' -or $volume.FileSystemLabel -cne 'ArcSafeFullLab' -or
        (Get-Partition -DriveLetter $volume.DriveLetter).DiskNumber -ne $number) {
        throw 'Disposable NTFS volume identity changed'
    }
    python "$PSScriptRoot\disk_full.py" $cli --volume "$($volume.DriveLetter):\" --report $ReportPath
    if ($LASTEXITCODE -ne 0) { throw 'Physical disk-full verification failed' }
} finally {
    if ((Get-VHD -Path $vhdPath).Attached) { Dismount-VHD -Path $vhdPath }
    Write-Host "Detached generated test disk retained at $vhdPath"
}
