#requires -Version 5.1
#requires -RunAsAdministrator
#requires -Modules Hyper-V
param(
    [Parameter(Mandatory)][string]$VMName,
    [Parameter(Mandatory)][pscredential]$GuestCredential,
    [Parameter(Mandatory)][ValidateRange(23,29)][int]$Phase,
    [ValidateSet('split-stored','split-compressed','stored-hole','stored-stream','stored-adaptive','aes-zip','aes-zip-split','aes-zip64','aes-zip64-split','tar-gz-multi','tar-gz-single','tar-bz2-multi','tar-bz2-single','tar-xz-multi','tar-xz-single','tar-zst-multi','tar-zst-single')][string]$Profile,
    [Parameter(Mandatory)][string]$Boundary,
    [ValidateRange(1,1000)][int]$Occurrence = 1,
    [Parameter(Mandatory)][string]$CliPath,
    [Parameter(Mandatory)][string]$ReportPath,
    [Parameter(Mandatory)][switch]$ConfirmLabPowerOff,
    [securestring]$WorkerPassword,
    [string]$BootBaseline,
    [string]$DataDiskPath
)
$ErrorActionPreference = 'Stop'
if (-not $ConfirmLabPowerOff -or $VMName -notmatch '^ArcSafe-') {
    throw 'Supply a dedicated ArcSafe-* disposable guest and explicitly confirm its forced power-off.'
}
$vm = Get-VM -Name $VMName
if ($vm.Name -cne $VMName -or $vm.State -ne 'Running') {
    throw 'The exact dedicated lab guest must be running.'
}
$id = $vm.Id
$cli = (Resolve-Path -LiteralPath $CliPath).Path
$hostRoot = Join-Path ([IO.Path]::GetTempPath()) ('ArcSafePowerLab-' + [guid]::NewGuid())
$fixtures = Join-Path $hostRoot 'fixtures'
$runId = [guid]::NewGuid().ToString('N')
$guestRoot = "R:\ArcSafeCases\Verification-$runId"
$session = $null

# Metadata-only handle shared with the destructive worker. Query actual NTFS
# cluster allocation, including sparse holes, separately from logical EOF.
$measureSource = {
    param($root,$parts)
    if (-not ('ArcSafePowerAllocation' -as [type])) {
        Add-Type -TypeDefinition @'
using System;
using System.Runtime.InteropServices;
using Microsoft.Win32.SafeHandles;
public static class ArcSafePowerAllocation {
    [StructLayout(LayoutKind.Sequential)]
    private struct StandardInfo {
        public long AllocationSize, EndOfFile;
        public uint NumberOfLinks;
        public byte DeletePending, Directory;
    }
    [DllImport("kernel32.dll", CharSet=CharSet.Unicode, ExactSpelling=true, SetLastError=true)]
    private static extern SafeFileHandle CreateFileW(string path, uint access, uint sharing,
        IntPtr security, uint creation, uint flags, IntPtr template);
    [DllImport("kernel32.dll", SetLastError=true)]
    private static extern bool GetFileInformationByHandleEx(SafeFileHandle handle,
        int infoClass, out StandardInfo info, uint size);
    public static long[] Measure(string path) {
        using (var handle = CreateFileW(path, 0x80, 7, IntPtr.Zero, 3, 0, IntPtr.Zero)) {
            if (handle.IsInvalid) throw new System.ComponentModel.Win32Exception(Marshal.GetLastWin32Error());
            StandardInfo info;
            if (!GetFileInformationByHandleEx(handle, 1, out info, (uint)Marshal.SizeOf(typeof(StandardInfo))))
                throw new System.ComponentModel.Win32Exception(Marshal.GetLastWin32Error());
            return new long[] { info.AllocationSize, info.EndOfFile };
        }
    }
}
'@
    }
    $perPart = @{}
    $allocated = 0L
    foreach ($part in $parts) {
        $path = Join-Path $root $part
        if (Test-Path -LiteralPath $path -PathType Leaf) {
            $info = [ArcSafePowerAllocation]::Measure($path)
            $perPart[$part] = @{allocated=$info[0]; length=$info[1]}
            $allocated += $info[0]
        } else { $perPart[$part] = $null }
    }
    @{allocated=$allocated; parts=$perPart; free=[IO.DriveInfo]::new('R').TotalFreeSpace}
}

function Connect-Lab {
    $deadline = (Get-Date).AddMinutes(5)
    do {
        try { return New-PSSession -VMId $id -Credential $GuestCredential -ErrorAction Stop }
        catch { Start-Sleep -Seconds 3 }
    } until ((Get-Date) -gt $deadline)
    throw 'Could not establish PowerShell Direct to the dedicated guest.'
}

function Invoke-LabWorker([scriptblock]$Code, [object[]]$Values) {
    if (-not $WorkerPassword) {
        return Invoke-Command -Session $session -ScriptBlock $Code -ArgumentList $Values
    }
    Invoke-Command -Session $session -ArgumentList $Code.ToString(),$Values,$WorkerPassword -ScriptBlock {
        param($text,$values,$password)
        if (-not $global:ArcSafeVerificationSession -or $global:ArcSafeVerificationSession.State -ne 'Opened') {
            $credential = [pscredential]::new("$env:COMPUTERNAME\ArcSafeWorker",$password)
            $global:ArcSafeVerificationSession = New-PSSession -ComputerName localhost -Credential $credential -Authentication Negotiate -ConfigurationName ArcSafeWorker
        }
        Invoke-Command -Session $global:ArcSafeVerificationSession -ScriptBlock ([scriptblock]::Create($text)) -ArgumentList ([object[]]$values)
    }
}

function Get-BootIdentity {
    Invoke-Command -Session $session {
        $v = Get-Volume -DriveLetter R
        $p = Get-Partition -DriveLetter R
        $d = Get-Disk -Number $p.DiskNumber
        if ($v.FileSystem -ne 'NTFS' -or $v.FileSystemLabel -cne 'ArcSafeLab' -or $d.IsSystem -or $d.IsBoot) {
            throw 'Unexpected guest data volume'
        }
        @{boot=(Get-CimInstance Win32_OperatingSystem).LastBootUpTime.ToUniversalTime().ToString('o');
          disk=[string]$d.UniqueId; partition=[string]$p.Guid;
          serial=(Get-CimInstance Win32_LogicalDisk -Filter "DeviceID='R:'").VolumeSerialNumber}
    }
}

try {
    New-Item -ItemType Directory -Path $hostRoot | Out-Null
    if ($Phase -in 27,28,29) {
        if (-not $Profile) { throw 'Phase requires a format profile' }
        python "$PSScriptRoot\vm_fixtures.py" $Phase $fixtures --profile $Profile
    } else { python "$PSScriptRoot\vm_fixtures.py" $Phase $fixtures }
    if ($LASTEXITCODE -ne 0) { throw 'Fixture generation failed' }
    $manifestJson = Get-Content -LiteralPath "$fixtures\manifest.json" -Raw
    $manifest = $manifestJson | ConvertFrom-Json
    $manifestSha = (Get-FileHash -LiteralPath "$fixtures\manifest.json").Hash.ToLowerInvariant()
    if ($Phase -in 28,29) { Copy-Item -LiteralPath "$fixtures\manifest.json" -Destination "$ReportPath.reference.json" }
    $session = Connect-Lab
    $bootBefore = Get-BootIdentity
    Invoke-Command -Session $session -ArgumentList $guestRoot -ScriptBlock {
        param($root)
        $v = [IO.DriveInfo]::new('R')
        if ($env:SystemDrive -eq 'R:' -or $v.DriveFormat -ne 'NTFS' -or
            $v.VolumeLabel -cne 'ArcSafeLab' -or (Test-Path -LiteralPath $root)) {
            throw 'Expected an unused directory on the dedicated R: ArcSafeLab NTFS disk.'
        }
        New-Item -ItemType Directory -Path $root -Force | Out-Null
    }
    Copy-Item -LiteralPath $cli -Destination "$guestRoot\arcsafe.exe" -ToSession $session
    Copy-Item -LiteralPath "$fixtures\manifest.json" -Destination "$guestRoot\manifest.json" -ToSession $session
    if ($Phase -eq 28) {
        foreach ($passwordFile in @('password.txt','wrong-password.txt')) {
            Copy-Item -LiteralPath "$fixtures\$passwordFile" -Destination "$guestRoot\$passwordFile" -ToSession $session
        }
    }
    foreach ($part in $manifest.parts) {
        $destination = [IO.Path]::Combine($guestRoot,$part)
        Invoke-Command -Session $session -ArgumentList ([IO.Path]::GetDirectoryName($destination)) -ScriptBlock {
            param($directory)
            [IO.Directory]::CreateDirectory($directory) | Out-Null
        }
        Copy-Item -LiteralPath (Join-Path $fixtures $part) -Destination $destination -ToSession $session
    }
    # Copy-Item alone does not make the test harness reference durable.
    # Flush every generated input before starting the destructive worker.
    # The independent expected values always come from the host reference.
    Invoke-Command -Session $session -ArgumentList $guestRoot,$manifestJson -ScriptBlock {
        param($root,$reference)
        $fixture = $reference | ConvertFrom-Json
        $names = @('arcsafe.exe','manifest.json') + @($fixture.parts)
        if ($fixture.phase -eq 28) { $names += @('password.txt','wrong-password.txt') }
        foreach ($name in $names) {
            $file = [IO.File]::Open((Join-Path $root $name),[IO.FileMode]::Open,[IO.FileAccess]::ReadWrite,[IO.FileShare]::Read)
            try { $file.Flush($true) } finally { $file.Dispose() }
        }
    }
    $before = Invoke-LabWorker -Values @($guestRoot,$Boundary,$Occurrence,[bool]$WorkerPassword,$manifestJson,$manifestSha,$measureSource.ToString()) -Code {
        param($root,$boundary,$occurrence,$requireOrdinary,$reference,$referenceSha,$measureText)
        $identity = [Security.Principal.WindowsIdentity]::GetCurrent()
        $principal = [Security.Principal.WindowsPrincipal]::new($identity)
        $isAdmin = $principal.IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator)
        if ($requireOrdinary -and ($isAdmin -or $identity.Name -notlike '*\ArcSafeWorker')) {
            throw 'Expected the ordinary lab worker token'
        }
        $manifest = $reference | ConvertFrom-Json
        if ((Get-FileHash -LiteralPath "$root\manifest.json").Hash.ToLowerInvariant() -ne $referenceSha) {
            throw 'Guest fixture reference differs from host'
        }
        foreach ($part in $manifest.parts) {
            if ((Get-FileHash -LiteralPath (Join-Path $root $part)).Hash.ToLowerInvariant() -ne
                $manifest.sourceHashes.$part) { throw "Fixture differs: $part" }
        }
        $measure = [scriptblock]::Create($measureText)
        $initial = & $measure $root $manifest.parts
        $flags = @($manifest.flags)
        if ($manifest.profile -eq 'stored-adaptive') {
            $flags += @('--keep-free', [string]($initial.free - 96MB))
        }
        $info = New-Object System.Diagnostics.ProcessStartInfo
        $info.FileName = "$root\arcsafe.exe"
        $info.Arguments = 'extract "{0}" -o "{1}" --journal "{2}" --mode max-space {3} --yes --checkpoint-stdio' -f
            (Join-Path $root $manifest.selected), "$root\out", "$root\journal", ($flags -join ' ')
        $info.WorkingDirectory = $root
        $info.UseShellExecute = $false
        $info.CreateNoWindow = $true
        $info.RedirectStandardInput = $true
        $info.RedirectStandardOutput = $true
        $info.RedirectStandardError = $true
        $global:ArcSafeVerificationWorker = [Diagnostics.Process]::Start($info)
        $global:ArcSafeVerificationError = $global:ArcSafeVerificationWorker.StandardError.ReadToEndAsync()
        $worker = $global:ArcSafeVerificationWorker
        $seen = 0
        $beforeRelease = $null
        $deadline = (Get-Date).AddMinutes(5)
        do {
            $read = $worker.StandardOutput.ReadLineAsync()
            if (-not $read.Wait(120000)) { throw 'Timed out waiting for a checkpoint' }
            $line = $read.Result
            if ($null -eq $line) { throw "Worker exited before checkpoint: $($global:ArcSafeVerificationError.Result)" }
            if ($line -match '^CHECKPOINT \d+ (\w+)$') {
                $point = $Matches[1]
                if ($manifest.phase -eq 29 -and $point -ceq 'SolidReady') {
                    $beforeRelease = & $measure $root $manifest.parts
                }
                if ($point -ceq $boundary) {
                    $seen++
                    if ($seen -eq $occurrence) {
                        return @{checkpoint=$line; free=[IO.DriveInfo]::new('R').TotalFreeSpace;
                            initialStorage=$initial; checkpointStorage=(& $measure $root $manifest.parts);
                            beforeReleaseStorage=$beforeRelease;
                            account=$identity.Name; administrator=$isAdmin;
                            cliSha256=(Get-FileHash -LiteralPath "$root\arcsafe.exe").Hash.ToLowerInvariant()}
                    }
                }
                $worker.StandardInput.WriteLine('continue')
                $worker.StandardInput.Flush()
            }
        } until ((Get-Date) -gt $deadline)
        throw 'Requested checkpoint not reached'
    }
    if ($before.cliSha256 -ne (Get-FileHash -LiteralPath $cli).Hash.ToLowerInvariant()) {
        throw 'Guest CLI differs from the tested binary'
    }
    $report = @{phase=$Phase; profile=$Profile; vmId=$id.ToString(); boundary=$Boundary; occurrence=$Occurrence; referenceSha256=$manifestSha;
        before=$before; bootBefore=$bootBefore; expected=$manifest.expected; originalSource=$manifest.sourceHashes}
    $report | ConvertTo-Json -Depth 12 | Set-Content -LiteralPath $ReportPath -Encoding UTF8
    # Leave the worker blocked at its checkpoint and cut only the verified guest.
    $current = Get-VM -Id $id
    if ($current.Name -cne $VMName -or $current.State -ne 'Running') {
        throw 'Lab guest identity or state changed'
    }
    Stop-VM -VM $current -TurnOff -Force -Confirm:$false
    if ((Get-VM -Id $id).State -ne 'Off') { throw 'Guest did not power off' }
    Remove-PSSession $session
    $session = $null
    if ($BootBaseline) {
        $devices = @(Get-VMHardDiskDrive -VM (Get-VM -Id $id))
        $bootDevice = @($devices | Where-Object Path -ne $DataDiskPath)
        if ($devices.Count -ne 2 -or $bootDevice.Count -ne 1 -or
            @($devices | Where-Object Path -eq $DataDiskPath).Count -ne 1) {
            throw 'Unexpected guest disk attachments'
        }
        $parent = Split-Path -Parent $BootBaseline
        $child = New-VHD -Differencing -Path (Join-Path $parent "boot-$([guid]::NewGuid()).vhdx") -ParentPath $BootBaseline
        Set-VMHardDiskDrive -VMHardDiskDrive $bootDevice[0] -Path $child.Path
    }
    Start-VM -VM (Get-VM -Id $id) | Out-Null
    $session = Connect-Lab
    $bootAfter = Get-BootIdentity
    if ($bootAfter.disk -ne $bootBefore.disk -or $bootAfter.partition -ne $bootBefore.partition -or
        $bootAfter.serial -ne $bootBefore.serial -or $bootAfter.boot -eq $bootBefore.boot) {
        throw 'Cold boot or data disk identity verification failed'
    }
    $report.bootAfter = $bootAfter
    $report | ConvertTo-Json -Depth 12 | Set-Content -LiteralPath $ReportPath -Encoding UTF8
    Copy-Item -FromSession $session -LiteralPath "$guestRoot\journal" -Destination "$ReportPath.cold.journal"
    $after = Invoke-LabWorker -Values @($guestRoot,$manifestJson,$measureSource.ToString()) -Code {
        param($root,$reference,$measureText)
        $v = [IO.DriveInfo]::new('R')
        if ($v.DriveFormat -ne 'NTFS' -or $v.VolumeLabel -cne 'ArcSafeLab') { throw 'Lab volume identity changed' }
        $manifest = $reference | ConvertFrom-Json
        $guestReference = if (Test-Path -LiteralPath "$root\manifest.json") {
            (Get-FileHash -LiteralPath "$root\manifest.json").Hash.ToLowerInvariant()
        } else { $null }
        $source = @{}
        foreach ($part in $manifest.parts) {
            $path = Join-Path $root $part
            $source[$part] = if (Test-Path -LiteralPath $path) {
                (Get-FileHash -LiteralPath $path).Hash.ToLowerInvariant()
            } else { $null }
        }
        $published = @{}
        foreach ($name in $manifest.expected.PSObject.Properties.Name) {
            $path = Join-Path "$root\out" $name
            if (Test-Path -LiteralPath $path -PathType Leaf) {
                $published[$name] = (Get-FileHash -LiteralPath $path).Hash.ToLowerInvariant()
                if ($published[$name] -ne $manifest.expected.$name) { throw "Published output differs: $name" }
            }
        }
        $journalSha = (Get-FileHash -LiteralPath "$root\journal").Hash.ToLowerInvariant()
        $staged = @{}
        if (Test-Path -LiteralPath "$root\out") {
            Get-ChildItem -LiteralPath "$root\out" -Recurse -Force -File |
                Where-Object {$_.Name -eq 'payload.part'} | ForEach-Object {
                    $staged[$_.FullName.Substring($root.Length+1)] = @{
                        sha256=(Get-FileHash -LiteralPath $_.FullName).Hash.ToLowerInvariant(); length=$_.Length}
                }
        }
        $status = & "$root\arcsafe.exe" status "$root\journal" --verify-json
        if ($LASTEXITCODE -ne 0) { throw 'Cold-boot journal/source/output verification failed' }
        @{source=$source; published=$published; staged=$staged; journalSha256=$journalSha; guestReferenceSha256=$guestReference;
            storage=(& ([scriptblock]::Create($measureText)) $root $manifest.parts);
            verifiedCheckpoint=($status | ConvertFrom-Json); free=$v.TotalFreeSpace;
            account=[Security.Principal.WindowsIdentity]::GetCurrent().Name}
    }
    # Persist cold-boot evidence before any additional release.
    if ((Get-FileHash -LiteralPath "$ReportPath.cold.journal").Hash.ToLowerInvariant() -ne $after.journalSha256) {
        throw 'Copied cold journal differs'
    }
    $report.afterBoot = $after
    $report | ConvertTo-Json -Depth 12 | Set-Content -LiteralPath $ReportPath -Encoding UTF8
    if ($Phase -eq 27) {
        python "$PSScriptRoot\stage27_cold_check.py" $fixtures $ReportPath afterBoot
        if ($LASTEXITCODE -eq 2) {
            if ($manifest.parts.Count -ne 1) { throw 'Unexpected multi-volume sparse recovery' }
            $coldCopy = Join-Path $hostRoot 'cold-source.rar'
            Copy-Item -FromSession $session -LiteralPath ([IO.Path]::Combine($guestRoot,$manifest.parts[0])) -Destination $coldCopy
            python "$PSScriptRoot\stage27_cold_check.py" $fixtures $ReportPath afterBoot --cold-copy $coldCopy
        }
        if ($LASTEXITCODE -ne 0) { throw 'Independent cold source reference verification failed' }
    }
    if ($Phase -eq 28) {
        python "$PSScriptRoot\stage28_cold_check.py" $fixtures $ReportPath afterBoot
        if ($LASTEXITCODE -ne 0) { throw 'Independent cold AES source reference verification failed' }
    }
    if ($Phase -eq 29) {
        python "$PSScriptRoot\stage29_cold_check.py" $fixtures $ReportPath afterBoot
        if ($LASTEXITCODE -eq 2) {
            if ($manifest.parts.Count -ne 1) { throw 'Unexpected compressed TAR volume set' }
            $coldCopy = Join-Path $hostRoot 'cold-source.tar-compressed'
            Copy-Item -FromSession $session -LiteralPath ([IO.Path]::Combine($guestRoot,$manifest.parts[0])) -Destination $coldCopy
            python "$PSScriptRoot\stage29_cold_check.py" $fixtures $ReportPath afterBoot --cold-copy $coldCopy
        }
        if ($LASTEXITCODE -ne 0) { throw 'Independent cold compressed TAR source verification failed' }
    }
    $final = Invoke-LabWorker -Values @($guestRoot,$manifestJson,$measureSource.ToString()) -Code {
        param($root,$reference,$measureText)
        $manifest = $reference | ConvertFrom-Json
        $wrongPasswordExit = $null
        $resumeFlags = @()
        if ($manifest.phase -eq 28) {
            $statusBefore = & "$root\arcsafe.exe" status "$root\journal" --verify-json | ConvertFrom-Json
            if ($LASTEXITCODE -ne 0) { throw 'Pre-resume verification failed' }
            $total = @($manifest.expected.PSObject.Properties.Name).Count
            if ($statusBefore.completed -lt $total -and ($statusBefore.completed -lt $total - 1 -or -not $statusBefore.pending)) {
                $beforeWrong = @{}
                foreach ($part in $manifest.parts) {
                    $path = Join-Path $root $part
                    $beforeWrong[$part] = if (Test-Path -LiteralPath $path) { (Get-FileHash -LiteralPath $path).Hash } else { $null }
                }
                $beforePublished = @{}
                foreach ($name in $manifest.expected.PSObject.Properties.Name) {
                    $path = Join-Path "$root\out" $name
                    $beforePublished[$name] = if (Test-Path -LiteralPath $path) { (Get-FileHash -LiteralPath $path).Hash } else { $null }
                }
                $wrong = & "$root\arcsafe.exe" resume "$root\journal" --yes --password-file "$root\wrong-password.txt" 2>&1
                $wrongPasswordExit = $LASTEXITCODE
                if ($wrongPasswordExit -ne 5) { throw "Wrong password did not refuse recovery: $wrongPasswordExit $wrong" }
                foreach ($part in $manifest.parts) {
                    $path = Join-Path $root $part
                    $actual = if (Test-Path -LiteralPath $path) { (Get-FileHash -LiteralPath $path).Hash } else { $null }
                    if ($actual -ne $beforeWrong[$part]) { throw 'Wrong password changed retained source' }
                }
                foreach ($name in $manifest.expected.PSObject.Properties.Name) {
                    $path = Join-Path "$root\out" $name
                    $actual = if (Test-Path -LiteralPath $path) { (Get-FileHash -LiteralPath $path).Hash } else { $null }
                    if ($actual -ne $beforePublished[$name]) { throw 'Wrong password changed published output' }
                }
            }
            $resumeFlags = @('--password-file', "$root\password.txt")
        }
        $log = & "$root\arcsafe.exe" resume "$root\journal" --yes @resumeFlags 2>&1
        if ($LASTEXITCODE -ne 0) { throw "Resume failed: $log" }
        $status = & "$root\arcsafe.exe" status "$root\journal" --verify-json
        if ($LASTEXITCODE -ne 0) { throw 'Final journal verification failed' }
        $state = $status | ConvertFrom-Json
        if (-not $state.done) { throw 'Journal is incomplete' }
        $actual = @{}
        foreach ($name in $manifest.expected.PSObject.Properties.Name) {
            $actual[$name] = (Get-FileHash -LiteralPath (Join-Path "$root\out" $name)).Hash.ToLowerInvariant()
            if ($actual[$name] -ne $manifest.expected.$name) { throw "Final SHA-256 differs: $name" }
        }
        $source = @{}
        foreach ($part in $manifest.parts) {
            $path = Join-Path $root $part
            $source[$part] = if (Test-Path -LiteralPath $path) {
                (Get-FileHash -LiteralPath $path).Hash.ToLowerInvariant()
            } else { $null }
        }
        @{output=$actual; source=$source; checkpoint=$state; wrongPasswordExit=$wrongPasswordExit;
          storage=(& ([scriptblock]::Create($measureText)) $root $manifest.parts);
          journalSha256=(Get-FileHash -LiteralPath "$root\journal").Hash.ToLowerInvariant()}
    }
    Copy-Item -FromSession $session -LiteralPath "$guestRoot\journal" -Destination "$ReportPath.final.journal"
    if ((Get-FileHash -LiteralPath "$ReportPath.final.journal").Hash.ToLowerInvariant() -ne $final.journalSha256) {
        throw 'Copied final journal differs'
    }
    $report.final = $final
    $report | ConvertTo-Json -Depth 12 | Set-Content -LiteralPath $ReportPath -Encoding UTF8
    if ($Phase -eq 27) {
        python "$PSScriptRoot\stage27_cold_check.py" $fixtures $ReportPath final
        if ($LASTEXITCODE -ne 0) { throw 'Independent final source reference verification failed' }
    }
    if ($Phase -eq 28) {
        python "$PSScriptRoot\stage28_cold_check.py" $fixtures $ReportPath final
        if ($LASTEXITCODE -ne 0) { throw 'Independent final AES source reference verification failed' }
    }
    if ($Phase -eq 29) {
        python "$PSScriptRoot\stage29_cold_check.py" $fixtures $ReportPath final
        if ($LASTEXITCODE -ne 0) { throw 'Independent final compressed TAR source verification failed' }
    }
    Write-Host "Verified guest power-loss case: $ReportPath"
} finally {
    if ($session) { Remove-PSSession $session -ErrorAction SilentlyContinue }
    if (Test-Path -LiteralPath $hostRoot) {
        $resolved = (Resolve-Path -LiteralPath $hostRoot).Path
        if ($resolved -cne $hostRoot -or (Split-Path $resolved -Leaf) -notmatch '^ArcSafePowerLab-[0-9a-f-]+$') {
            throw 'Unexpected fixture temporary directory'
        }
        Remove-Item -LiteralPath $resolved -Recurse -Force
    }
    Write-Host "Guest test data retained for inspection: $guestRoot"
}
