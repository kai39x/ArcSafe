#requires -Version 5.1
#requires -RunAsAdministrator
#requires -Modules Hyper-V
param(
    [Parameter(Mandatory)][string]$BaseVhdx,
    [Parameter(Mandatory,ParameterSetName='Prepared')][pscredential]$GuestCredential,
    [Parameter(Mandatory,ParameterSetName='Evaluation')][switch]$EvaluationFirstBoot,
    [ValidateRange(1,20)][int]$Repetitions = 1,
    [switch]$SplitZip,
    [switch]$GuiSplit,
    [switch]$ZipDisks,
    [string]$CliPath,
    [string]$SevenZipTool
)
$ErrorActionPreference = 'Stop'
$repo = (Resolve-Path "$PSScriptRoot\..\..").Path
$image = Get-VHD -Path (Resolve-Path -LiteralPath $BaseVhdx).Path
if ($image.Attached -or $image.VhdFormat -ne 'VHDX' -or $image.VhdType -eq 'Differencing') {
    throw 'Supply an offline standalone Gen 2 Windows lab VHDX'
}
$name = 'ArcSafe-' + [guid]::NewGuid()
if ($GuiSplit -and $ZipDisks) { throw 'Choose CLI disk ZIP tests or the numbered ZIP GUI tests' }
if ($GuiSplit -and $CliPath) { throw 'CliPath is only supported for CLI cases' }
if ($SevenZipTool -and ($SplitZip -or $ZipDisks -or $GuiSplit -or -not $CliPath)) {
    throw 'The solid 7z lab requires its own run and a Release CLI path'
}
if ($GuiSplit -or $ZipDisks) { $SplitZip = $true }
$kinds = if ($SevenZipTool) { @('solid-7z') } elseif ($ZipDisks) { @('disk-zip','disk-zip64') } elseif ($SplitZip) { @('split-zip','split-zip64') } else { @('zip','zip64') }
$workerPassword = ConvertTo-SecureString ('As1!' + [guid]::NewGuid().ToString('N')) -AsPlainText -Force
$run = (New-Item -ItemType Directory -Path "$repo\target\$name").FullName
Write-Host "Host evidence and disposable disks: $run"
$pointer = if ($SevenZipTool) { 'ntfs-solid-7z-last-run.txt' } elseif ($ZipDisks) { 'ntfs-zip-disks-last-run.txt' } elseif ($GuiSplit) { 'ntfs-gui-split-last-run.txt' } else { 'ntfs-last-run.txt' }
$run | Set-Content -LiteralPath "$repo\target\$pointer" -Encoding UTF8

function Save-Json($Object, $Path) {
    $Object | ConvertTo-Json -Depth 8 | Set-Content -LiteralPath $Path -Encoding UTF8
}
function Connect-Guest([switch]$FirstBoot) {
    $deadline = (Get-Date).AddMinutes(5)
    $showConsole = (Get-Date).AddSeconds(90)
    if ($FirstBoot) { $deadline = (Get-Date).AddMinutes(30) }
    $opened = $false
    do {
        try {
            $connection = New-PSSession -VMId $vm.Id -Credential $GuestCredential -ErrorAction Stop
            Invoke-Command -Session $connection {
                param($password)
                $global:ArcSafeWorkerPassword = $password
            } -ArgumentList $workerPassword
            return $connection
        }
        catch { Start-Sleep -Seconds 2 }
        if ($FirstBoot -and -not $GuiSplit -and -not $opened -and (Get-Date) -gt $showConsole) {
            Write-Host 'If Windows Setup asks for a locale or evaluation terms, complete that screen in the guest.'
            Start-Process "$env:SystemRoot\System32\vmconnect.exe" -ArgumentList 'localhost',$name
            $opened = $true
        }
    } while ((Get-Date) -lt $deadline)
    throw 'PowerShell Direct could not connect to the new guest'
}
function Get-LabVolume {
    Invoke-Command -Session $session {
        param($id)
        $deadline = (Get-Date).AddMinutes(2)
        do {
            $disk = @(Get-Disk | Where-Object { $_.UniqueId -eq $id.uniqueDisk })
            if ($disk.Count -eq 1) {
                if ($disk[0].IsBoot -or $disk[0].IsSystem) { throw 'Unexpected system disk' }
                if ($disk[0].IsOffline) { Set-Disk -Number $disk[0].Number -IsOffline $false }
                $d = Get-Disk -Number $disk[0].Number
                if ($d.Guid -eq $id.disk -and $d.IsReadOnly) {
                    # Server storage policy can bring this SCSI disk online
                    # read-only. NTFS needs a writable mount for log replay.
                    Set-Disk -Number $d.Number -IsReadOnly $false
                }
                $part = @(Get-Partition -DiskNumber $d.Number | Where-Object { $_.Guid -eq $id.partition })
                if ($d.Guid -eq $id.disk -and $part.Count -eq 1) {
                    $r = Get-Partition -DriveLetter R -ErrorAction SilentlyContinue
                    if ($r -and ($r.DiskNumber -ne $d.Number -or $r.Guid -ne $id.partition)) {
                        throw 'R: belongs to another partition'
                    }
                    if (-not $r -and $part[0].DriveLetter -ne 'R') {
                        # Windows may have automatically assigned another letter.
                        # Replace it only on the verified disposable partition.
                        $part[0] | Set-Partition -NewDriveLetter R
                    }
                    $v = Get-Volume -DriveLetter R -ErrorAction SilentlyContinue
                    $serial = (Get-CimInstance Win32_LogicalDisk -Filter "DeviceID='R:'").VolumeSerialNumber
                    if ($v -and $serial) {
                        if ($v.FileSystem -ne 'NTFS' -or $v.FileSystemLabel -ne 'ArcSafeLab' -or $serial -ne $id.serial) {
                            throw 'Cold-boot NTFS identity mismatch'
                        }
                        return $v.UniqueId
                    }
                }
            }
            Start-Sleep -Seconds 1
        } while ((Get-Date) -lt $deadline)
        throw 'Original disk, partition and NTFS volume did not become available'
    } -ArgumentList $guestInfo
}
function Start-CleanGuestOS {
    if ((Get-VM -Id $vm.Id).State -ne 'Off') { throw 'Expected a powered-off guest' }
    $drives = @(Get-VMHardDiskDrive -VM $vm)
    $os = @($drives | Where-Object { $_.Path -ne $data.Path })
    if ($os.Count -ne 1 -or $drives.Count -ne 2 -or $data.Path -eq $osDisk) {
        throw 'Unexpected OS or test disk attachment'
    }
    $child = New-VHD -Differencing -Path "$run\boot-$([guid]::NewGuid()).vhdx" -ParentPath $osDisk
    Set-VMHardDiskDrive -VMHardDiskDrive $os[0] -Path $child.Path
    Start-VM -VM $vm
}
function Check-Evidence($Folder, $Point, $CutNumber, $File) {
    $bootUtc = Invoke-Command -Session $session {
        (Get-CimInstance Win32_OperatingSystem).LastBootUpTime.ToUniversalTime().ToString('o')
    }
    $raw = Invoke-Command -Session $session -ScriptBlock {
        param($id)
        & C:\ArcSafeLab\standard-task.ps1 $id snapshot
    } -ArgumentList $case
    $raw | Set-Content -LiteralPath $File -Encoding UTF8
    $observed = $raw | ConvertFrom-Json
    if ($observed.token.sid -ne $guestInfo.workerSid) { throw 'Unexpected snapshot account' }
    $observed | Add-Member -NotePropertyName boot -NotePropertyValue ([string]$bootUtc)
    Save-Json $observed $File
    $state = Invoke-Command -Session $session -ScriptBlock {
        param($id)
        & C:\ArcSafeLab\standard-task.ps1 $id inspect
    } -ArgumentList $case
    $observed | Add-Member -NotePropertyName state -NotePropertyValue ($state | ConvertFrom-Json)
    Save-Json $observed $File
    if ($SplitZip -or $SevenZipTool) {
        $savedJournal = "$File.journal"
        Copy-Item -FromSession $session -LiteralPath "$guestDir\journal" -Destination $savedJournal
        if ((Get-FileHash -LiteralPath $savedJournal).Hash -ne $observed.journalSha256) {
            throw 'Copied journal differs from the worker snapshot'
        }
    }
    & python "$PSScriptRoot\oracle.py" verify $Folder --point $Point --cut $CutNumber --evidence $File
    if ($LASTEXITCODE -ne 0) { throw "Post-boot evidence failed: $File" }
    return $observed
}

if ($GuiSplit) {
    $portable = "$repo\target\portable-split-ntfs\ArcSafe-Windows-x64.zip"
    $packageHash = (Get-FileHash -LiteralPath $portable).Hash
    $unpacked = Join-Path $run 'portable'
    Expand-Archive -LiteralPath $portable -DestinationPath $unpacked
    $worker = Join-Path $unpacked 'arcsafe.exe'
    $guiWorker = Join-Path $unpacked 'arcsafe-gui.exe'
    foreach ($line in Get-Content -LiteralPath "$unpacked\SHA256SUMS.txt") {
        $digest,$file = $line -split '  ',2
        if ($file -notin 'arcsafe.exe','arcsafe-gui.exe' -or
            (Get-FileHash -LiteralPath (Join-Path $unpacked $file)).Hash -ne $digest) {
            throw 'Portable executables do not match the included checksums'
        }
    }
    $guiProbe = "$repo\target\gui-split-tools\gui-breakpoint.exe"
    if (-not (Test-Path -LiteralPath $guiProbe -PathType Leaf)) { throw 'Build gui-breakpoint.c first' }
} elseif ($CliPath) {
    $worker = (Resolve-Path -LiteralPath $CliPath).Path
} else {
    $previousFlags = $env:RUSTFLAGS
    Push-Location $repo
    try {
        $env:RUSTFLAGS = '-C target-feature=+crt-static'
        $feature = if ($ZipDisks) { 'arcsafe-core/windows-ntfs-zip-disks' } elseif ($SplitZip) { 'arcsafe-core/windows-ntfs-split-zip' } else { 'arcsafe-core/windows-ntfs' }
        $target = if ($ZipDisks) { 'target/ntfs-zip-disks-candidate' } elseif ($SplitZip) { 'target/ntfs-split-candidate' } else { 'target/ntfs-candidate' }
        & cargo build --locked --release --target x86_64-pc-windows-msvc --target-dir $target --features $feature -p arcsafe-cli
        if ($LASTEXITCODE -ne 0) { throw 'Release build failed' }
        $worker = "$repo/$target/x86_64-pc-windows-msvc/release/arcsafe.exe"
    } finally {
        $env:RUSTFLAGS = $previousFlags
        Pop-Location
    }
}
foreach ($kind in $kinds) {
    $fixtureArgs = if ($SevenZipTool) { @('--seven-tool', $SevenZipTool) } else { @() }
    & python "$PSScriptRoot\oracle.py" prepare "$run\$kind" --kind $kind @fixtureArgs
    if ($LASTEXITCODE -ne 0) { throw 'Fixture generation failed' }
}
$osDisk = (New-VHD -Differencing -Path "$run\guest.vhdx" -ParentPath $image.Path).Path
$generation = 2
if ($EvaluationFirstBoot) {
    # Customize only the newly created child. The Microsoft download is its
    # read-only backing image. Generate a unique credential for this offline VM.
    $secret = 'Aa1!' + [guid]::NewGuid().ToString('N') + [guid]::NewGuid().ToString('N')
    $GuestCredential = [pscredential]::new('Administrator', (ConvertTo-SecureString $secret -AsPlainText -Force))
    $mounted = Mount-VHD -Path $osDisk -NoDriveLetter -PassThru
    try {
        $disk = $mounted | Get-Disk
        if ($disk.IsBoot -or $disk.IsSystem) { throw 'Refusing to customize the host system disk' }
        if ($disk.IsOffline) { Set-Disk -Number $disk.Number -IsOffline $false }
        $generation = switch ($disk.PartitionStyle) { 'GPT' { 2 }; 'MBR' { 1 }; default { throw 'Missing partition table' } }
        $os = @(Get-Partition -DiskNumber $disk.Number | Where-Object {
            $_.Size -gt 5GB -and ($_ | Get-Volume -ErrorAction SilentlyContinue).FileSystem -eq 'NTFS'
        })
        if ($os.Count -ne 1) { throw 'Cannot identify Windows partition in the evaluation disk' }
        $mountDir = (New-Item -ItemType Directory -Path "$run\mount").FullName
        Add-PartitionAccessPath -DiskNumber $disk.Number -PartitionNumber $os[0].PartitionNumber -AccessPath $mountDir
        try {
            if (-not (Test-Path -LiteralPath "$mountDir\Windows\System32\config\SYSTEM")) { throw 'No offline Windows installation' }
            $panther = [IO.Directory]::CreateDirectory("$mountDir\Windows\Panther").FullName
            # Preserve pre-existing setup settings in the vendor image.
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
            function Answer-Element($Parent, $Name) {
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
}
$data = New-VHD -Dynamic -SizeBytes 4GB -Path "$run\data.vhdx"
$vm = New-VM -Name $name -Generation $generation -Path $run -MemoryStartupBytes 3GB -VHDPath $osDisk
Set-VMProcessor -VM $vm -Count 2
Set-VM -VM $vm -AutomaticCheckpointsEnabled $false -CheckpointType Disabled -AutomaticStartAction Nothing
Get-VMNetworkAdapter -VM $vm | Remove-VMNetworkAdapter
if (-not (Get-VMScsiController -VM $vm)) { Add-VMScsiController -VM $vm }
Start-VM -VM $vm
$session = Connect-Guest -FirstBoot:$EvaluationFirstBoot
try {
    if ($EvaluationFirstBoot) {
        Invoke-Command -Session $session {
            $file = "$env:windir\Panther\unattend.xml"
            if (Test-Path -LiteralPath $file) {
                $doc = [xml]::new()
                $doc.Load($file)
                $passwords = $doc.SelectNodes("//*[local-name()='AdministratorPassword']")
                if ($passwords.Count) {
                    foreach ($node in $passwords) { [void]$node.ParentNode.RemoveChild($node) }
                    $doc.Save($file)
                }
            }
        }
    }
    $before = @(Invoke-Command -Session $session {
        if (Get-Volume -DriveLetter R -ErrorAction SilentlyContinue) { throw 'R: is already occupied' }
        if (Test-Path C:\ArcSafeLab) { throw 'Use a clean guest image' }
        (Get-Disk).Number
    })
    if ($before.Count -ne 1) { throw 'Expected only the new guest OS disk' }
    # This freshly cloned guest has no other disks or network adapters. Its
    # only additional disk must mount normally, including NTFS recovery.
    Invoke-Command -Session $session {
        Set-StorageSetting -NewDiskPolicy OnlineAll
        # Repeated intentional hard stops can otherwise send the OS disk into
        # interactive WinRE. The data disk still undergoes normal NTFS recovery.
        & "$env:SystemRoot\System32\bcdedit.exe" /set '{current}' bootstatuspolicy IgnoreAllFailures | Out-Null
        if ($LASTEXITCODE -ne 0) { throw 'Could not configure the disposable guest boot entry' }
    }
    Add-VMHardDiskDrive -VM $vm -ControllerType SCSI -Path $data.Path
    $guestInfo = Invoke-Command -Session $session {
        param($old)
        $deadline = (Get-Date).AddSeconds(30)
        do {
            Update-HostStorageCache
            $new = @(Get-Disk | Where-Object { $_.Number -ne $old })
            if ($new.Count) { break }
            Start-Sleep -Milliseconds 300
        } while ((Get-Date) -lt $deadline)
        if ($new.Count -ne 1 -or $new[0].PartitionStyle -ne 'RAW' -or $new[0].Size -ne 4GB -or
            $new[0].IsBoot -or $new[0].IsSystem) { throw 'Unexpected hot-attached disk' }
        $number = $new[0].Number
        if ($new[0].IsOffline) { Set-Disk -Number $number -IsOffline $false }
        if ((Get-Disk -Number $number).IsReadOnly) { Set-Disk -Number $number -IsReadOnly $false }
        Initialize-Disk -Number $number -PartitionStyle GPT
        New-Partition -DiskNumber $number -UseMaximumSize -DriveLetter R |
            Format-Volume -FileSystem NTFS -AllocationUnitSize 4096 -NewFileSystemLabel ArcSafeLab -Confirm:$false | Out-Null
        New-Item -ItemType Directory C:\ArcSafeLab | Out-Null
        $user = New-LocalUser -Name ArcSafeWorker -Password $global:ArcSafeWorkerPassword -PasswordNeverExpires
        $users = Get-LocalGroup -SID 'S-1-5-32-545'
        if ($user.SID.Value -notin @(Get-LocalGroupMember -Group $users | ForEach-Object { $_.SID.Value })) {
            Add-LocalGroupMember -Group $users -Member $user
        }
        $workerSid = $user.SID.Value
        Start-Service WinRM
        if (-not (Get-ChildItem WSMan:\localhost\Listener | Where-Object { $_.Keys -contains 'Transport=HTTP' })) {
            New-Item WSMan:\localhost\Listener -Address 'IP:127.0.0.1' -Transport HTTP -Force | Out-Null
        }
        Set-Item WSMan:\localhost\Client\TrustedHosts -Value 'localhost' -Force
        # This endpoint executes with the caller's token. The guest has no
        # network adapter. Its ACL admits the one test account explicitly.
        $endpointAcl = "O:NSG:BAD:P(A;;GA;;;SY)(A;;GA;;;BA)(A;;GX;;;$workerSid)"
        Register-PSSessionConfiguration -Name ArcSafeWorker -SecurityDescriptorSddl $endpointAcl -NoServiceRestart -Force | Out-Null
        foreach ($path in 'C:\ArcSafeLab\work','R:\ArcSafeCases') {
            New-Item -ItemType Directory -Path $path | Out-Null
            & icacls.exe $path /grant ("*${workerSid}:(OI)(CI)M") | Out-Null
            if ($LASTEXITCODE -ne 0) { throw "Could not grant the worker Modify on $path" }
        }
        $partition = Get-Partition -DriveLetter R
        $serial = (Get-CimInstance Win32_LogicalDisk -Filter "DeviceID='R:'").VolumeSerialNumber
        if (-not $partition.Guid -or -not $serial) { throw 'Cannot identify the new NTFS partition' }
        [pscustomobject]@{os=(Get-CimInstance Win32_OperatingSystem).Version; workerSid=$workerSid
                          disk=(Get-Disk -Number $number).Guid; volume=(Get-Volume -DriveLetter R).UniqueId
                          uniqueDisk=(Get-Disk -Number $number).UniqueId; partition=$partition.Guid; serial=$serial}
    } -ArgumentList $before[0]
    Copy-Item -ToSession $session -LiteralPath $worker -Destination C:\ArcSafeLab\arcsafe.exe
    Copy-Item -ToSession $session -LiteralPath "$PSScriptRoot\guest.ps1" -Destination C:\ArcSafeLab\guest.ps1
    Copy-Item -ToSession $session -LiteralPath "$PSScriptRoot\standard-task.ps1" -Destination C:\ArcSafeLab\standard-task.ps1
    $guestHash = Invoke-Command -Session $session { (Get-FileHash C:\ArcSafeLab\arcsafe.exe).Hash }
    if ($guestHash -ne (Get-FileHash $worker).Hash) { throw 'Guest Release executable differs' }
    if ($GuiSplit) {
        Copy-Item -ToSession $session -LiteralPath $guiWorker -Destination C:\ArcSafeLab\arcsafe-gui.exe
        Copy-Item -ToSession $session -LiteralPath $guiProbe -Destination C:\ArcSafeLab\gui-breakpoint.exe
        foreach ($dll in 'opengl32.dll','libgallium_wgl.dll') {
            Copy-Item -ToSession $session -LiteralPath "$repo\target\gui-hyperv\mesa\x64\$dll" -Destination "C:\ArcSafeLab\$dll"
        }
        $guiHash = (Get-FileHash -LiteralPath $guiWorker).Hash
        $guestGuiHash = Invoke-Command -Session $session {
            [Environment]::SetEnvironmentVariable('GALLIUM_DRIVER','llvmpipe','Machine')
            [Environment]::SetEnvironmentVariable('LIBGL_ALWAYS_SOFTWARE','true','Machine')
            $key = 'HKLM:\SOFTWARE\Microsoft\Windows NT\CurrentVersion\Winlogon'
            Set-ItemProperty $key DefaultUserName ArcSafeWorker
            Set-ItemProperty $key DefaultDomainName $env:COMPUTERNAME
            $ptr = [Runtime.InteropServices.Marshal]::SecureStringToBSTR($global:ArcSafeWorkerPassword)
            try { Set-ItemProperty $key DefaultPassword ([Runtime.InteropServices.Marshal]::PtrToStringBSTR($ptr)) }
            finally { [Runtime.InteropServices.Marshal]::ZeroFreeBSTR($ptr) }
            Set-ItemProperty $key AutoAdminLogon '1'
            (Get-FileHash -LiteralPath C:\ArcSafeLab\arcsafe-gui.exe).Hash
        }
        if ($guestGuiHash -ne $guiHash) { throw 'Portable GUI transfer mismatch' }
        Grant-VMConnectAccess -VMName $name -UserName ([Security.Principal.WindowsIdentity]::GetCurrent().Name)
    }
    Remove-PSSession $session
    # Freeze the OS baseline before generating any jobs on the data disk.
    # Each hard power cut still hits both disks. Keep the exact data VHDX
    # attached during cold boot; replace only the disposable boot overlay.
    Stop-VM -VM $vm
    Start-CleanGuestOS
    $session = Connect-Guest
    $activeVolume = Get-LabVolume
    Save-Json @{vm="$($vm.Id)"; guestOS=$guestInfo.os; volume=$guestInfo.volume; disk=$guestInfo.disk
                partition=$guestInfo.partition; serial=$guestInfo.serial; uniqueDisk=$guestInfo.uniqueDisk
                hostOS=[Environment]::OSVersion.VersionString; dataVhd=$data.Path; bootBaseline=$osDisk
                workerSHA256=(Get-FileHash $worker).Hash; guestCliSHA256=[string]$guestHash; workerSid=$guestInfo.workerSid
                barrier='writable NTFS directories and journal handle'; repetitions=$Repetitions
                portableZipSHA256=$packageHash; guiSHA256=$guiHash; guestGuiSHA256=$guestGuiHash} "$run\environment.json"
    if ($GuiSplit) {
        . "$PSScriptRoot\gui-split-cases.ps1"
        return
    }
    $passed = 0
    $failures = @()
    $measurementFailed = $false
    $cuts = @(1,2)
    $measureCuts = if ($SplitZip -or $SevenZipTool) { $cuts } else { @(1) }
    $cases = @(foreach ($kind in $kinds) {
        foreach ($cut in $measureCuts) { @{kind=$kind;point='Measure';cut=$cut;repeat=0} }
    })
    $points = if ($SevenZipTool) { @('BlockMemberPublished','Published','BeforeTruncate','Truncated','CutSynced','CutRecorded') }
        elseif ($SplitZip) { @('Published','BeforeTruncate','PartTruncated','PartSynced','CutSynced','CutRecorded') }
        else { @('Published','BeforeTruncate','Truncated','CutSynced','CutRecorded') }
    foreach ($kind in $kinds) {
        foreach ($repeat in 1..$Repetitions) {
            foreach ($cut in $cuts) {
                foreach ($point in $points) {
                    $cases += @{kind=$kind;point=$point;cut=$cut;repeat=$repeat}
                }
            }
        }
    }
    foreach ($item in $cases) {
        $kind = $item.kind
        $folder = "$run\$kind"
        $case = [guid]::NewGuid().ToString()
        $prefix = "$folder\$($item.repeat)-$($item.cut)-$($item.point)"
        $guestDir = "R:\ArcSafeCases\ArcSafe-$case"
        $boot = Invoke-Command -Session $session {
            param($dir,$volume)
            if ((Get-Volume -DriveLetter R).UniqueId -ne $volume) { throw 'Unexpected test volume' }
            New-Item -ItemType Directory -Path $dir | Out-Null
            (Get-CimInstance Win32_OperatingSystem).LastBootUpTime.ToUniversalTime().ToString('o')
        } -ArgumentList $guestDir,$activeVolume
        $namePattern = if ($SevenZipTool) { '^source\.7z$' } elseif ($ZipDisks) { '^source\.(z0[12]|zip)$' } elseif ($SplitZip) { '^source\.zip\.[0-9]{3}$' } else { '^source\.zip$' }
        $fixtures = @(Get-ChildItem -LiteralPath $folder -File | Where-Object Name -Match $namePattern)
        if ($fixtures.Count -ne $(if ($SplitZip) { 3 } else { 1 })) { throw 'Unexpected generated fixture set' }
        foreach ($fixture in $fixtures) {
            $destination = "$guestDir\$($fixture.Name)"
            Copy-Item -ToSession $session -LiteralPath $fixture.FullName -Destination $destination
            $digest = Invoke-Command -Session $session {param($p) (Get-FileHash -LiteralPath $p).Hash} -ArgumentList $destination
            if ($digest -ne (Get-FileHash -LiteralPath $fixture.FullName).Hash) { throw 'Fixture transfer mismatch' }
        }
        if ($item.point -eq 'Measure') {
            $raw = Invoke-Command -Session $session {
                param($id,$cut)
                & C:\ArcSafeLab\standard-task.ps1 -Id $id -Action measure -Cut $cut
            } -ArgumentList $case,$item.cut
            $samplePath = "$prefix-space.json"
            $raw | Set-Content -LiteralPath $samplePath -Encoding UTF8
            $sample = $raw | ConvertFrom-Json
            if ($sample.token.sid -ne $guestInfo.workerSid -or $sample.cut -ne $item.cut) {
                throw 'Unexpected measurement identity or cut number'
            }
            $spaceCsv = if ($SplitZip -or $SevenZipTool) { "$run\cut-space.csv" } else { "$run\first-cut-space.csv" }
            [pscustomobject][ordered]@{
                format=$kind; cut=$item.cut; allocatedBefore=$sample.before.allocated; allocatedAfterEof=$sample.afterEof.allocated
                allocatedAfter=$sample.after.allocated; freeBefore=$sample.before.free; freeAfterEof=$sample.afterEof.free
                freeAfter=$sample.after.free
                allocatedReleased=$sample.allocatedReleased; volumeFreeDelta=$sample.volumeFreeDelta
                logicalReleased=$sample.logicalReleased
            } | Export-Csv -LiteralPath $spaceCsv -NoTypeInformation -Append -Encoding UTF8
            if ($SplitZip -or $SevenZipTool) {
                & python "$PSScriptRoot\oracle.py" verify-space $folder --cut $item.cut --evidence $samplePath
                if ($LASTEXITCODE -ne 0) {
                    $measurementFailed = $true
                    $failures += "Allocation and free-space verification failed for $kind cut $($item.cut)"
                }
            } else {
                $reference = Get-Content "$folder\manifest.json" -Raw | ConvertFrom-Json
                $firstEnd = $reference.prefixes[1].length
                if ($sample.before.length -ne $reference.prefixes[0].length -or
                    $sample.afterEof.length -ne $firstEnd -or $sample.after.length -ne $firstEnd -or
                    $sample.logicalReleased -le 0 -or $sample.allocatedReleased -le 0 -or $sample.volumeFreeDelta -le 0) {
                    $measurementFailed = $true
                    $failures += "First-cut space measurements failed for $kind"
                }
            }
            $null = Check-Evidence $folder Finished 2 "$prefix-final.json"
            continue
        }
        if ($measurementFailed) {
            Save-Json @{failed=$failures} "$run\failures.json"
            Stop-VM -VM $vm
            throw 'Space measurements did not pass'
        }
        $job = Invoke-Command -Session $session -AsJob {
            param($id,$point,$cut)
            & C:\ArcSafeLab\standard-task.ps1 $id crash $point $cut
        } -ArgumentList $case,$item.point,$item.cut
        $armed = $null
        $deadline = (Get-Date).AddMinutes(3)
        do {
            foreach ($line in @(Receive-Job $job)) {
                if ($line -match 'ARCSAFE_LAB (\{.*\})$') { $armed = $Matches[1] | ConvertFrom-Json }
            }
            if ($armed) { break }
            if ($job.State -ne 'Running') { throw "Guest stopped before checkpoint $prefix" }
            Start-Sleep -Milliseconds 40
        } while ((Get-Date) -lt $deadline)
        if ($armed.event -ne 'armed' -or $armed.token.sid -ne $guestInfo.workerSid -or $armed.id -ne $case -or $armed.cut -ne $item.cut -or
            $armed.boundary -ne $item.point) { throw "Checkpoint missing or mismatched: $prefix" }
        Stop-VM -VM $vm -TurnOff -Confirm:$false
        if ((Get-VM -Id $vm.Id).State -ne 'Off') { throw 'VM did not power off' }
        Save-Json @{armed=$armed; previousBoot=[string]$boot; offUtc=[DateTime]::UtcNow.ToString('o')} "$prefix-off.json"
        Remove-PSSession $session -ErrorAction SilentlyContinue
        Remove-Job $job -Force -ErrorAction SilentlyContinue
        Start-CleanGuestOS
        $session = Connect-Guest
        $activeVolume = Get-LabVolume
        $cold = $null
        $failure = $null
        try {
            $cold = Check-Evidence $folder $item.point $item.cut "$prefix-cold.json"
            if ($cold.boot -eq $boot) { throw 'Guest boot time did not change' }
        } catch {
            $failure = $_.Exception.Message
            if (Test-Path -LiteralPath "$prefix-cold.json") {
                $cold = Get-Content -LiteralPath "$prefix-cold.json" -Raw | ConvertFrom-Json
            }
        }
        if ($null -eq $failure) {
            try {
                Invoke-Command -Session $session {param($id) & C:\ArcSafeLab\standard-task.ps1 $id resume} -ArgumentList $case
                $null = Check-Evidence $folder Finished 2 "$prefix-final.json"
                $passed++
            } catch { $failure = $_.Exception.Message }
        }
        [pscustomobject][ordered]@{
            format=$kind; iteration=$item.repeat; cut=$item.cut; boundary=$item.point; workerSid=$armed.token.sid
            bootUtc=$cold.boot; archiveBytes=$cold.archive.length; archiveSHA256=$cold.archive.sha256
            partSHA256=($cold.parts | ConvertTo-Json -Depth 4 -Compress)
            observedAllocation=$cold.storage.allocated; observedFree=$cold.storage.free
            aBinSHA256=$cold.files.'a.bin'; subBBinSHA256=$cold.files.'sub/b.bin'
            publishedSHA256=($cold.files | ConvertTo-Json -Compress)
            journalSHA256=$cold.journalSha256; verified=($null -eq $failure); error=$failure
        } | Export-Csv -LiteralPath "$run\boot-hashes.csv" -NoTypeInformation -Append -Encoding UTF8
        if ($null -ne $failure) {
            $failures += @{case=$case; format=$kind; cut=$item.cut; boundary=$item.point; error=$failure}
            Save-Json @{failed=$failures} "$run\failures.json"
        }
    }
    Stop-VM -VM $vm
    if ($failures.Count) { throw "$($failures.Count) failed cases; $passed passed. See $run\failures.json" }
    Save-Json @{powerCutsPassed=$passed; powerCutsExpected=($kinds.Count * $cuts.Count * $points.Count * $Repetitions); measuredCuts=($kinds.Count * $measureCuts.Count); repetitions=$Repetitions; evidence=$run} "$run\completed.json"
    Write-Host "Passed $passed guest power cuts. Measurements and hashes: $run"
} catch {
    Save-Json @{error=$_.Exception.Message; location=$_.InvocationInfo.PositionMessage} "$run\run-error.json"
    throw
} finally {
    if ($session) { Remove-PSSession $session -ErrorAction SilentlyContinue }
    if ((Get-VM -Id $vm.Id).State -eq 'Running') { Stop-VM -VM $vm }
}
