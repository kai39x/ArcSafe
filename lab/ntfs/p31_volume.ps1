#requires -Version 5.1
#requires -RunAsAdministrator
#requires -Modules Hyper-V
# Create only a new disposable disk. The non-admin caller runs the CLI separately.
param([Parameter(Mandatory)][ValidatePattern('^[a-f0-9]{32}$')][string]$RunId)
$ErrorActionPreference = 'Stop'
$root = (Resolve-Path -LiteralPath "$PSScriptRoot\..\..\target\p31").Path
$run = (New-Item -ItemType Directory -Path "$root\$RunId").FullName
$image = Join-Path $run 'p31.vhdx'
$label = 'ArcSafe31-' + $RunId.Substring(0,12)
$mounted = $false
try {
    $disk = New-VHD -Path $image -Dynamic -SizeBytes 512MB
    if ($disk.Path -ine $image -or $disk.Attached -or $disk.Size -ne 512MB) {
        throw 'Unexpected VHDX'
    }
    $attached = Mount-VHD -Path $image -NoDriveLetter -PassThru
    $mounted = $true
    $devices = @($attached | Get-Disk)
    if ($devices.Count -ne 1 -or $devices[0].PartitionStyle -ne 'RAW') {
        throw 'Expected a single new RAW disk'
    }
    $number = $devices[0].Number
    function Assert-P31Disk {
        $vhd = Get-VHD -Path $image
        $current = Get-Disk -Number $number
        if (-not $vhd.Attached -or $vhd.Path -ine $image -or $vhd.DiskNumber -ne $number -or
            $vhd.DiskIdentifier -ne $disk.DiskIdentifier -or $current.Size -ne 512MB -or
            $current.IsBoot -or $current.IsSystem -or $current.UniqueId -ne $devices[0].UniqueId) {
            throw 'Refusing to operate on a different disk'
        }
    }
    Assert-P31Disk
    Initialize-Disk -InputObject $devices[0] -PartitionStyle GPT
    Assert-P31Disk
    $part = New-Partition -DiskNumber $number -UseMaximumSize -AssignDriveLetter
    Assert-P31Disk
    if ($part.DiskNumber -ne $number -or -not $part.DriveLetter) { throw 'Unexpected partition' }
    Format-Volume -Partition $part -FileSystem NTFS -AllocationUnitSize 4096 -NewFileSystemLabel $label -Confirm:$false | Out-Null
    Assert-P31Disk
    $vol = Get-Volume -DriveLetter $part.DriveLetter
    if ($vol.FileSystem -ne 'NTFS' -or $vol.FileSystemLabel -cne $label -or
        (Get-Partition -DriveLetter $vol.DriveLetter).DiskNumber -ne $number) {
        throw 'Unexpected volume'
    }
    $letter = [string]$vol.DriveLetter
    Set-Content -LiteralPath "$run\ready.txt" -Encoding Ascii -Value $letter
    $deadline = [DateTime]::UtcNow.AddMinutes(45)
    while (-not (Test-Path -LiteralPath "$run\finish.txt") -and [DateTime]::UtcNow -lt $deadline) {
        Start-Sleep -Seconds 2
    }
} catch {
    Set-Content -LiteralPath "$run\error.txt" -Value $_.Exception.Message
    throw
} finally {
    if ($mounted) {
        Dismount-VHD -Path $image
        if ((Get-VHD -Path $image).Attached) { throw 'VHDX still attached' }
        Set-Content -LiteralPath "$run\detached.txt" -Encoding Ascii -Value 'Detached'
    }
}
