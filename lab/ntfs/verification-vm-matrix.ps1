#requires -Version 5.1
#requires -RunAsAdministrator
#requires -Modules Hyper-V
param(
    [Parameter(Mandatory)][string]$CliPath,
    [Parameter(Mandatory)][string]$RunRoot,
    [Parameter(Mandatory)][string]$Evidence,
    [switch]$Stage27,
    [switch]$Stage28,
    [switch]$Stage29,
    [switch]$Stage30,
    [switch]$Stage31,
    [ValidateSet('NTFS','exFAT','FAT32','ReFS')][string]$Filesystem = 'NTFS',
    [switch]$Stage32,
    [switch]$Stage32Diagnostic
)
$ErrorActionPreference = 'Stop'
$repo = (Resolve-Path "$PSScriptRoot\..\..").Path
$root = (Resolve-Path -LiteralPath $RunRoot).Path
if ((Split-Path -Parent $root) -ne "$repo\target" -or (Split-Path -Leaf $root) -notmatch '^verification-privileged-[a-f0-9]{32}$') {
    throw 'Expected the generated verification run directory'
}
$media = Join-Path $repo 'target\ntfs-media'
$base = Join-Path $media 'Windows-Server-2025-Datacenter-Evaluation-en-US.vhdx'
$metadata = Get-Content -LiteralPath "$media\download.json" -Raw | ConvertFrom-Json
if ((Get-Item -LiteralPath $base).Length -ne $metadata.bytes -or (Get-FileHash -LiteralPath $base).Hash -ne $metadata.sha256) {
    throw 'Official Windows source image differs from verified download'
}
$name = 'ArcSafe-Verification-' + [guid]::NewGuid().ToString('N')
$secret = 'Aa1!' + [guid]::NewGuid().ToString('N') + [guid]::NewGuid().ToString('N')
$credential = [pscredential]::new('Administrator',(ConvertTo-SecureString $secret -AsPlainText -Force))
$workerPassword = ConvertTo-SecureString ('As1!' + [guid]::NewGuid().ToString('N')) -AsPlainText -Force
$osDisk = (New-VHD -Differencing -Path "$root\guest-baseline.vhdx" -ParentPath $base).Path
$mounted = Mount-VHD -Path $osDisk -NoDriveLetter -PassThru
try {
    $disk = $mounted | Get-Disk
    if ($disk.IsBoot -or $disk.IsSystem -or (Get-VHD -Path $osDisk).DiskNumber -ne $disk.Number) {
        throw 'Unexpected mounted OS child'
    }
    if ($disk.IsOffline) { Set-Disk -Number $disk.Number -IsOffline $false }
    $generation = switch ($disk.PartitionStyle) { 'GPT' {2} 'MBR' {1} default {throw 'Missing partition table'} }
    $os = @(Get-Partition -DiskNumber $disk.Number | Where-Object {
        $_.Size -gt 5GB -and ($_ | Get-Volume -ErrorAction SilentlyContinue).FileSystem -eq 'NTFS'
    })
    if ($os.Count -ne 1) { throw 'Cannot identify Windows partition' }
    $mountDir = (New-Item -ItemType Directory -Path "$root\mount").FullName
    Add-PartitionAccessPath -DiskNumber $disk.Number -PartitionNumber $os[0].PartitionNumber -AccessPath $mountDir
    try {
        if (-not (Test-Path -LiteralPath "$mountDir\Windows\System32\config\SYSTEM")) { throw 'No offline Windows installation' }
        $panther = [IO.Directory]::CreateDirectory("$mountDir\Windows\Panther").FullName
        $answer = Join-Path $panther 'unattend.xml'
        $ns = 'urn:schemas-microsoft-com:unattend'
        $xml = [xml]"<unattend xmlns='$ns'/>"
        if (Test-Path -LiteralPath $answer) { $xml.Load($answer) }
        $names = [Xml.XmlNamespaceManager]::new($xml.NameTable)
        $names.AddNamespace('u',$ns)
        $settings = $xml.SelectSingleNode("/u:unattend/u:settings[@pass='oobeSystem']", $names)
        if (-not $settings) {
            $settings = $xml.DocumentElement.AppendChild($xml.CreateElement('settings',$ns))
            $settings.SetAttribute('pass','oobeSystem')
        }
        $component = $settings.SelectSingleNode("u:component[@name='Microsoft-Windows-Shell-Setup' and @processorArchitecture='amd64']", $names)
        if (-not $component) {
            $component = $settings.AppendChild($xml.CreateElement('component',$ns))
            foreach ($pair in @{name='Microsoft-Windows-Shell-Setup';processorArchitecture='amd64';publicKeyToken='31bf3856ad364e35';language='neutral';versionScope='nonSxS'}.GetEnumerator()) {
                $component.SetAttribute($pair.Key,$pair.Value)
            }
        }
        function Answer-Element($Parent,$Name) {
            $element = $Parent.SelectSingleNode("u:$Name",$names)
            if ($null -eq $element) { $element = $Parent.AppendChild($xml.CreateElement($Name,$ns)) }
            return ,$element
        }
        $account = Answer-Element (Answer-Element $component 'UserAccounts') 'AdministratorPassword'
        (Answer-Element $account 'Value').InnerText = $secret
        (Answer-Element $account 'PlainText').InnerText = 'true'
        (Answer-Element (Answer-Element $component 'OOBE') 'HideLocalAccountScreen').InnerText = 'true'
        $xml.Save($answer)
    } finally {
        Remove-PartitionAccessPath -DiskNumber $disk.Number -PartitionNumber $os[0].PartitionNumber -AccessPath $mountDir
    }
} finally { Dismount-VHD -Path $osDisk }

$dataSize = if ($Filesystem -eq 'ReFS') {64GB} else {8GB}
$data = New-VHD -Dynamic -SizeBytes $dataSize -Path "$root\data.vhdx"
$vm = New-VM -Name $name -Generation $generation -Path $root -MemoryStartupBytes 3GB -VHDPath $osDisk
Set-VMProcessor -VM $vm -Count 2
Set-VM -VM $vm -AutomaticCheckpointsEnabled $false -CheckpointType Disabled -AutomaticStartAction Nothing
Get-VMNetworkAdapter -VM $vm | Remove-VMNetworkAdapter
if (-not (Get-VMScsiController -VM $vm)) { Add-VMScsiController -VM $vm }
Grant-VMConnectAccess -VMName $name -UserName ([Security.Principal.WindowsIdentity]::GetCurrent().Name)
$name | Set-Content -LiteralPath "$root\vm-name.txt"
Start-VM -VM $vm | Out-Null

function Connect-Guest([switch]$FirstBoot) {
    $deadline = (Get-Date).AddMinutes(5)
    if ($FirstBoot) { $deadline = (Get-Date).AddMinutes(30) }
    $showConsole = (Get-Date).AddSeconds(90)
    $opened = $false
    do {
        try { return New-PSSession -VMId $vm.Id -Credential $credential -ErrorAction Stop }
        catch { Start-Sleep -Seconds 3 }
        if ($FirstBoot -and -not $opened -and (Get-Date) -gt $showConsole) {
            'guest-firstboot-console' | Set-Content -LiteralPath "$root\vm-state.txt"
            Start-Process "$env:SystemRoot\System32\vmconnect.exe" -ArgumentList 'localhost',$name
            $opened = $true
        }
    } until ((Get-Date) -gt $deadline)
    throw 'PowerShell Direct could not connect to the new guest'
}

$session = $null
try {
    'guest-firstboot' | Set-Content -LiteralPath "$root\vm-state.txt"
    $session = Connect-Guest -FirstBoot
    $old = @(Invoke-Command -Session $session {
        $file = "$env:windir\Panther\unattend.xml"
        if (Test-Path -LiteralPath $file) {
            $doc = [xml]::new()
            $doc.Load($file)
            foreach ($node in @($doc.SelectNodes("//*[local-name()='AdministratorPassword']"))) {
                [void]$node.ParentNode.RemoveChild($node)
            }
            $doc.Save($file)
        }
        if (Get-Volume -DriveLetter R -ErrorAction SilentlyContinue) { throw 'R: is already occupied' }
        if (Test-Path C:\ArcSafeLab) { throw 'Expected a clean guest' }
        Set-StorageSetting -NewDiskPolicy OnlineAll
        & "$env:SystemRoot\System32\bcdedit.exe" /set '{current}' bootstatuspolicy IgnoreAllFailures | Out-Null
        if ($LASTEXITCODE -ne 0) { throw 'Could not configure disposable boot entry' }
        (Get-Disk).Number
    })
    if ($old.Count -ne 1) { throw 'Guest has unexpected extra disks' }
    Add-VMHardDiskDrive -VM $vm -ControllerType SCSI -Path $data.Path
    $guest = Invoke-Command -Session $session -ArgumentList $old[0],$workerPassword,$Filesystem,$dataSize -ScriptBlock {
        param($old,$password,$filesystem,$dataSize)
        $deadline = (Get-Date).AddSeconds(45)
        do {
            Update-HostStorageCache
            $new = @(Get-Disk | Where-Object Number -ne $old)
            if ($new.Count) { break }
            Start-Sleep -Milliseconds 300
        } until ((Get-Date) -gt $deadline)
        if ($new.Count -ne 1 -or $new[0].PartitionStyle -ne 'RAW' -or $new[0].Size -ne $dataSize -or
            $new[0].IsBoot -or $new[0].IsSystem) { throw 'Unexpected disposable guest data disk' }
        $number = $new[0].Number
        if ($new[0].IsOffline) { Set-Disk -Number $number -IsOffline $false }
        if ((Get-Disk -Number $number).IsReadOnly) { Set-Disk -Number $number -IsReadOnly $false }
        Initialize-Disk -Number $number -PartitionStyle GPT
        New-Partition -DiskNumber $number -UseMaximumSize -DriveLetter R |
            Format-Volume -FileSystem $filesystem -AllocationUnitSize 4096 -NewFileSystemLabel ArcSafeLab -Confirm:$false | Out-Null
        New-Item -ItemType Directory C:\ArcSafeLab | Out-Null
        $user = New-LocalUser -Name ArcSafeWorker -Password $password -PasswordNeverExpires
        $users = Get-LocalGroup -SID 'S-1-5-32-545'
        if ($user.SID.Value -notin @(Get-LocalGroupMember -Group $users | ForEach-Object {$_.SID.Value})) {
            Add-LocalGroupMember -Group $users -Member $user
        }
        $sid = $user.SID.Value
        Start-Service WinRM
        if (-not (Get-ChildItem WSMan:\localhost\Listener | Where-Object {$_.Keys -contains 'Transport=HTTP'})) {
            New-Item WSMan:\localhost\Listener -Address 'IP:127.0.0.1' -Transport HTTP -Force | Out-Null
        }
        Set-Item WSMan:\localhost\Client\TrustedHosts -Value 'localhost' -Force
        Register-PSSessionConfiguration -Name ArcSafeWorker -SecurityDescriptorSddl "O:NSG:BAD:P(A;;GA;;;SY)(A;;GA;;;BA)(A;;GX;;;$sid)" -NoServiceRestart -Force | Out-Null
        New-Item -ItemType Directory R:\ArcSafeCases | Out-Null
        if ($filesystem -in 'NTFS','ReFS') {
            & icacls.exe R:\ArcSafeCases /grant ("*" + $sid + ":(OI)(CI)M") | Out-Null
            if ($LASTEXITCODE -ne 0) { throw 'Worker permissions could not be set' }
        }
        if ((Get-Volume -DriveLetter R).FileSystem -ine $filesystem) { throw 'Unexpected formatted filesystem' }
        @{os=(Get-CimInstance Win32_OperatingSystem).Version; workerSid=$sid;
          disk=(Get-Disk -Number $number).UniqueId; partition=[string](Get-Partition -DriveLetter R).Guid;
          serial=(Get-CimInstance Win32_LogicalDisk -Filter "DeviceID='R:'").VolumeSerialNumber}
    }
    $guest | ConvertTo-Json -Depth 5 | Set-Content -LiteralPath "$Evidence\guest-environment.json" -Encoding UTF8
    Remove-PSSession $session
    $session = $null
    Stop-VM -VM $vm
    $boot = New-VHD -Differencing -Path "$root\boot-initial.vhdx" -ParentPath $osDisk
    $bootDevice = @(Get-VMHardDiskDrive -VM $vm | Where-Object Path -eq $osDisk)
    if ($bootDevice.Count -ne 1) { throw 'Unexpected guest OS attachment' }
    Set-VMHardDiskDrive -VMHardDiskDrive $bootDevice[0] -Path $boot.Path
    Start-VM -VM $vm | Out-Null
    $session = Connect-Guest
    Remove-PSSession $session
    $session = $null

    # Journal authorization and completion, mid-output and physical release.
    $matrix = @(
        @(23,'JournalMidWrite',2), @(23,'JournalAfterSync',2), @(23,'BeforeHole',1),
        @(23,'HoleZeroed',1), @(23,'JournalMidWrite',3), @(23,'StageWriting',2), @(23,'HoleRecorded',2),
        @(24,'JournalMidWrite',1), @(24,'JournalAfterSync',1), @(24,'StreamSparseMarked',1),
        @(24,'StreamHoleZeroed',1), @(24,'JournalMidWrite',2), @(24,'StreamBatchWriting',2), @(24,'StreamChunkRecorded',1),
        @(25,'JournalMidWrite',3), @(25,'JournalAfterSync',3), @(25,'SolidSparseMarked',1),
        @(25,'SolidPartZeroed',1), @(25,'JournalMidWrite',4), @(25,'StageWriting',2), @(25,'SolidRecorded',2),
        @(26,'JournalMidWrite',1), @(26,'JournalAfterSync',1), @(26,'StreamSparseMarked',1),
        @(26,'StreamHoleZeroed',3), @(26,'JournalMidWrite',2), @(26,'StreamBatchWriting',2), @(26,'StreamChunkRecorded',1)
    )
    if ($Stage27) {
        $matrix = @()
        foreach ($profile in @('split-stored','split-compressed')) {
            foreach ($point in @('StageWriting','JournalMidWrite','Published','BeforeTruncate','PartTruncated','PartSynced','CutSynced','CutRecorded','PartDeleted')) {
                $matrix += ,@(27,$point,1,$profile)
            }
            $matrix += ,@(27,'CutRecorded',2,$profile)
        }
        foreach ($point in @('Published','BeforeHole','HoleZeroed','HoleSynced','HoleRecorded')) {
            $matrix += ,@(27,$point,1,'stored-hole')
        }
        foreach ($point in @('StreamChunkReady','StreamHoleZeroed','StreamChunkRecorded')) {
            $matrix += ,@(27,$point,1,'stored-stream')
        }
        $matrix += ,@(27,'StreamChunkRecorded',1,'stored-adaptive')
    }
    if ($Stage28) {
        $matrix = @()
        foreach ($profile in @('aes-zip','aes-zip64','aes-zip-split','aes-zip64-split')) {
            foreach ($point in @('StageWriting','JournalMidWrite','Published','BeforeTruncate','CutSynced','CutRecorded')) {
                $matrix += ,@(28,$point,1,$profile)
            }
            if ($profile.EndsWith('-split')) {
                foreach ($point in @('PartTruncated','PartSynced','PartDeleted')) { $matrix += ,@(28,$point,1,$profile) }
            } else { $matrix += ,@(28,'Truncated',1,$profile) }
            $matrix += ,@(28,'CutRecorded',2,$profile)
            $matrix += ,@(28,'CutRecorded',3,$profile)
        }
    }
    if ($Stage29) {
        $matrix = @()
        foreach ($codec in @('gz','bz2','xz','zst')) {
            $profile = "tar-$codec-multi"
            foreach ($point in @('StageWriting','JournalMidWrite','Published','SolidReady','SolidSparseMarked','SolidPartZeroed','SolidSynced','SolidRecorded')) {
                $matrix += ,@(29,$point,1,$profile)
            }
            $matrix += ,@(29,'SolidRecorded',2,$profile)
            $matrix += ,@(29,'SolidRecorded',3,$profile)
            $matrix += ,@(29,'SolidRecorded',1,"tar-$codec-single")
        }
    }
    if ($Stage30) {
        $matrix = @()
        foreach ($codec in @('gz','bz2','xz','zst')) {
            $profile = "file-$codec-multi"
            foreach ($point in @('StreamBatchWriting','JournalBeforeWrite','JournalMidWrite','JournalAfterSync',
                'StreamChunkReady','StreamSparseMarked','StreamHoleZeroed','StreamHoleSynced',
                'StreamChunkRecorded','Published','HoleZeroed','HoleRecorded')) {
                $matrix += ,@(30,$point,1,$profile)
            }
            $matrix += ,@(30,'StreamBatchWriting',2,$profile)
            $matrix += ,@(30,'StreamChunkRecorded',2,$profile)
            $matrix += ,@(30,'Published',1,"file-$codec-single")
            $matrix += ,@(30,'HoleZeroed',1,"file-$codec-single")
        }
    }
    if ($Stage31) {
        $matrix = @()
        foreach ($profile in @('ar','xz.zip','xz.zip64')) {
            foreach ($occurrence in 1,2) {
                foreach ($point in @('StageWriting','Renamed','Published','BeforeTruncate','Truncated','BeforeAllocation','CutSynced','CutRecorded')) {
                    $matrix += ,@(31,$point,$occurrence,$profile)
                }
            }
            foreach ($frame in 2,3,5,6) { $matrix += ,@(31,'JournalMidWrite',$frame,$profile) }
        }
    }
    if ($Stage32) {
        $matrix = @()
        foreach ($profile in @('filesystem-zip','filesystem-zip64')) {
            foreach ($occurrence in 1,2) {
                foreach ($point in @('Truncated','CutSynced','CutRecorded','BeforeAllocation','Published','BeforeTruncate','Renamed','StageWriting')) {
                    $matrix += ,@(32,$point,$occurrence,$profile)
                }
            }
            foreach ($frame in 2,3,5,6) { $matrix += ,@(32,'JournalMidWrite',$frame,$profile) }
        }
    }
    if ($Stage32Diagnostic) {
        $matrix = @()
        foreach ($profile in @('filesystem-zip','filesystem-zip64')) {
            foreach ($point in @('CutSynced','CutRecorded')) {
                $matrix += ,@(32,$point,1,$profile)
            }
        }
    }
    $cases = @()
    $failedCases = @()
    @{vm=$name; id=[string]$vm.Id; passed=$cases; failed=$failedCases; total=$matrix.Count; filesystem=$Filesystem} |
        ConvertTo-Json -Depth 5 | Set-Content -LiteralPath "$Evidence\vm-progress.json" -Encoding UTF8
    foreach ($case in $matrix) {
        $phase,$boundary,$occurrence,$profile = $case
        $label = if ($profile) { "$profile-$boundary-$occurrence" } else { "phase$phase-$boundary-$occurrence" }
        $attempt = 0
        $passed = $false
        do {
            $attempt++
            $attemptLabel = if ($attempt -eq 1) { $label } else { "$label-retry$attempt" }
            "case $attemptLabel $($cases.Count+1)/$($matrix.Count)" | Set-Content -LiteralPath "$root\vm-state.txt"
            $report = Join-Path $Evidence "$attemptLabel.json"
            $arguments = @{VMName=$name; GuestCredential=$credential; Phase=$phase; Boundary=$boundary; Occurrence=$occurrence;
                CliPath=$CliPath; ReportPath=$report; ConfirmLabPowerOff=$true; WorkerPassword=$workerPassword;
                BootBaseline=$osDisk; DataDiskPath=$data.Path; Filesystem=$Filesystem}
            if ($profile) { $arguments.Profile = $profile }
            try {
                & "$PSScriptRoot\verification-powerloss.ps1" @arguments
                $result = Get-Content -LiteralPath $report -Raw | ConvertFrom-Json
                if (-not $result.final.checkpoint.done) { throw "Incomplete power-cut case $label" }
                $passed = $true
            } catch {
                Write-Host "Case failed $attemptLabel : $($_.Exception.Message)"
                $_ | Out-String | Set-Content -LiteralPath "$report.error.txt"
                "case-failed $attemptLabel" | Set-Content -LiteralPath "$root\vm-state.txt"
                if ($Stage32Diagnostic) {
                    $failedCases += $attemptLabel
                    break
                }
                if ($Stage32) { throw }
                $deadline = (Get-Date).AddMinutes(20)
                $retry = "$root\retry-vm-$attemptLabel"
                while (!(Test-Path -LiteralPath $retry) -and !(Test-Path -LiteralPath "$root\stop") -and (Get-Date) -lt $deadline) {
                    Start-Sleep -Seconds 2
                }
                if (!(Test-Path -LiteralPath $retry)) { throw }
                if ((Get-VM -Id $vm.Id).State -eq 'Off') { Start-VM -VM $vm | Out-Null }
                $session = Connect-Guest
                Remove-PSSession $session
                $session = $null
            }
        } until ($passed)
        if ($passed) { $cases += $attemptLabel }
        @{vm=$name; id=[string]$vm.Id; passed=$cases; failed=$failedCases; total=$matrix.Count} |
            ConvertTo-Json -Depth 5 | Set-Content -LiteralPath "$Evidence\vm-progress.json" -Encoding UTF8
        if ($passed) { Write-Host "PASS $label ($($cases.Count)/$($matrix.Count))" }
    }
    if ($failedCases.Count) { throw "$($failedCases.Count) diagnostic cold-boot cases failed" }
    'complete' | Set-Content -LiteralPath "$root\vm-state.txt"
} finally {
    if ($session) { Remove-PSSession $session -ErrorAction SilentlyContinue }
    $current = Get-VM -Id $vm.Id -ErrorAction SilentlyContinue
    if ($current -and $current.State -eq 'Running') { Stop-VM -VM $current }
    Write-Host "Dedicated guest retained for inspection: $name"
}
