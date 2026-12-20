#requires -Version 5.1
#requires -RunAsAdministrator
#requires -Modules Hyper-V
param([Parameter(Mandatory)][ValidatePattern('^[a-f0-9]{32}$')][string]$RunId)
$ErrorActionPreference = 'Stop'
$repo = (Resolve-Path "$PSScriptRoot\..\..").Path
$target = (Resolve-Path -LiteralPath "$repo\target").Path
$reportPath = Join-Path $target "lab-cleanup-$RunId.json"
$progressPath = Join-Path $target "lab-cleanup-progress-$RunId.log"
$report = [ordered]@{ state='running'; inventory=@(); removedVMs=@(); stopped=@(); sessionsClosed=0; detached=@(); removedDisks=@(); removedBytes=0L; volumeFreeBefore=0L; volumeFreeAfter=0L; remainingVMs=@(); unverifiedArcSafeVMs=@(); error=$null }

function Progress([string]$message) {
    "$(Get-Date -Format o) $message" | Add-Content -LiteralPath $progressPath
}

function Assert-Local([string]$path, [string]$parent) {
    $item = Get-Item -LiteralPath $path -Force
    $resolved = (Resolve-Path -LiteralPath $item.FullName).Path
    if (-not $resolved.StartsWith($target + '\',[StringComparison]::OrdinalIgnoreCase) -or
        ($parent -and (Split-Path -Parent $resolved) -ine $parent)) { throw "Unexpected lab path: $resolved" }
    $node = $item
    while ($node) {
        if ($node.Attributes -band [IO.FileAttributes]::ReparsePoint) { throw "Reparse point in lab path: $($node.FullName)" }
        if ($node.FullName -ieq $target) { break }
        $node = if ($node -is [IO.DirectoryInfo]) { $node.Parent } else { $node.Directory }
    }
    if (-not $node) { throw "Unexpected lab path ancestor: $resolved" }
    return $item
}

function Add-Disks($dir, [string]$pattern) {
    foreach ($file in Get-ChildItem -LiteralPath $dir.FullName -File -Filter '*.vhdx') {
        if ($file.Name -notmatch $pattern) { throw "Unrecognized lab disk: $($file.FullName)" }
        $item = Assert-Local $file.FullName $dir.FullName
        $candidates[$item.FullName] = @{root=$dir.FullName; bytes=[long]$item.Length; parent=$null}
    }
}

try {
    Progress 'Checking official base path'
    $base = (Assert-Local "$target\ntfs-media\Windows-Server-2025-Datacenter-Evaluation-en-US.vhdx" "$target\ntfs-media").FullName
    $known = @{}
    $candidates = @{}
    # Stage 32 groups multiple guest runs under each filesystem matrix.
    $stage32Progress = @{}
    foreach ($matrix in Get-ChildItem -LiteralPath "$repo\lab\ntfs\results" -Directory -Filter 'stage32-powerloss-*') {
        $matrixReport = Join-Path $matrix.FullName 'progress.json'
        if (-not (Test-Path -LiteralPath $matrixReport -PathType Leaf)) { continue }
        $records = Get-Content -LiteralPath $matrixReport -Raw | ConvertFrom-Json
        foreach ($record in $records) {
            if ($record.status -notin @('PASS','FAIL')) { throw "Stage 32 guest is still being tested: $($record.root)" }
            if ($record.filesystem -notin @('ReFS','exFAT','FAT32')) { throw 'Unexpected filesystem lab profile' }
            $leaf = Split-Path -Leaf $record.root
            if ($leaf -notmatch '^verification-privileged-[a-f0-9]{32}$' -or (Split-Path -Parent $record.root) -ine $target) { throw 'Unexpected stage 32 guest root' }
            $progress = Join-Path $matrix.FullName "$($record.filesystem)\vm-progress.json"
            if (-not (Test-Path -LiteralPath $progress -PathType Leaf)) { throw "Missing stage 32 guest identity: $leaf" }
            if ($stage32Progress.ContainsKey($leaf)) { throw "Duplicate stage 32 guest root: $leaf" }
            $stage32Progress[$leaf] = $progress
        }
    }
    foreach ($dir in Get-ChildItem -LiteralPath $target -Directory -Filter 'verification-privileged-*') {
        Progress "Checking verification directory $($dir.Name)"
        if ($dir.Name -notmatch '^verification-privileged-([a-f0-9]{32})$') { continue }
        $run = $Matches[1]
        $null = Assert-Local $dir.FullName $target
        $namePath = Join-Path $dir.FullName 'vm-name.txt'
        $progressFile = @(Get-ChildItem -LiteralPath "$repo\lab\ntfs\results" -Directory | Where-Object Name -like "*-$run" | ForEach-Object {
            $p = Join-Path $_.FullName 'vm-progress.json'
            if (Test-Path -LiteralPath $p -PathType Leaf) { $p }
        })
        if ($stage32Progress.ContainsKey($dir.Name)) { $progressFile += $stage32Progress[$dir.Name] }
        if ($progressFile.Count -ne 1 -or -not (Test-Path -LiteralPath $namePath -PathType Leaf)) { continue }
        $name = (Get-Content -LiteralPath $namePath -Raw).Trim()
        $progress = Get-Content -LiteralPath $progressFile[0] -Raw | ConvertFrom-Json
        if ($name -notmatch '^ArcSafe-Verification-[a-f0-9]{32}$' -or $progress.vm -cne $name) { throw 'Unexpected verification guest identity' }
        $known[$name] = @{root=$dir.FullName; id=[guid]$progress.id}
        Add-Disks $dir '^(guest-baseline|data|boot-initial|boot-[a-f0-9-]{36}|diagnostic-[a-f0-9]{32})\.vhdx$'
    }
    foreach ($dir in Get-ChildItem -LiteralPath $target -Directory -Filter 'ArcSafe-*') {
        if ($dir.Name -notmatch '^ArcSafe-[a-f0-9]{8}(-[a-f0-9]{4}){3}-[a-f0-9]{12}$') { continue }
        $meta = Join-Path $dir.FullName 'environment.json'
        if (-not (Test-Path -LiteralPath $meta -PathType Leaf)) { continue }
        $null = Assert-Local $dir.FullName $target
        $null = Assert-Local $meta $dir.FullName
        $record = Get-Content -LiteralPath $meta -Raw | ConvertFrom-Json
        $known[$dir.Name] = @{root=$dir.FullName; id=[guid]$record.vm}
        Add-Disks $dir '^(guest|data|boot-[a-f0-9-]{36})\.vhdx$'
    }
    foreach ($dir in Get-ChildItem -LiteralPath $target -Directory -Filter 'ArcSafeFullLab-*') {
        if ($dir.Name -notmatch '^ArcSafeFullLab-[a-f0-9]{8}(-[a-f0-9]{4}){3}-[a-f0-9]{12}$') { continue }
        $null = Assert-Local $dir.FullName $target
        Add-Disks $dir '^disposable\.vhdx$'
    }

    Progress "Inventorying VMs and $($candidates.Count) disposable disk candidates"
    $vms = @(Get-VM)
    $lab = @()
    foreach ($vm in $vms) {
        Progress "Checking VM $($vm.Name)"
        $drives = @(Get-VMHardDiskDrive -VM $vm)
        $snapshots = @(Get-VMSnapshot -VM $vm)
        $report.inventory += @{name=$vm.Name; id=[string]$vm.Id; state=[string]$vm.State; path=[string]$vm.Path; disks=@($drives | ForEach-Object {$_.Path}); snapshots=$snapshots.Count}
        if ($known.ContainsKey($vm.Name) -and $vm.Id -eq $known[$vm.Name].id) {
            $root = $known[$vm.Name].root
            if ($vm.Path -ine $root -and -not ([string]$vm.Path).StartsWith($root+'\',[StringComparison]::OrdinalIgnoreCase)) { throw "Unexpected VM location: $($vm.Name)" }
            if ($snapshots.Count) { throw "Unexpected checkpoints on $($vm.Name)" }
            foreach ($drive in $drives) {
                if (-not $candidates.ContainsKey($drive.Path) -or $candidates[$drive.Path].root -ine $root) { throw "Unexpected VM disk: $($vm.Name) $($drive.Path)" }
            }
            $lab += $vm
        } else {
            if ($vm.Name -like 'ArcSafe-*') { $report.unverifiedArcSafeVMs += $vm.Name }
            $allDrives = @($drives)
            foreach ($snapshot in $snapshots) { $allDrives += @(Get-VMHardDiskDrive -VMSnapshot $snapshot) }
            foreach ($drive in $allDrives) {
                $path = $drive.Path
                $seen = @{}
                while ($path) {
                    if ($candidates.ContainsKey($path)) { throw "Another VM depends on a lab disk: $($vm.Name)" }
                    if (-not (Test-Path -LiteralPath $path -PathType Leaf)) { break }
                    if ($seen.ContainsKey($path)) { throw 'Invalid disk ancestry' }
                    $seen[$path] = $true
                    $path = (Get-VHD -Path $path).ParentPath
                }
            }
        }
    }
    foreach ($path in @($candidates.Keys)) {
        Progress "Checking parent of $path"
        $parent = (Get-VHD -Path $path).ParentPath
        if ($parent -and $parent -ine $base -and -not $candidates.ContainsKey($parent)) { throw "Unexpected disk parent: $path -> $parent" }
        $candidates[$path].parent = $parent
    }

    $report.volumeFreeBefore = [IO.DriveInfo]::new([IO.Path]::GetPathRoot($target)).AvailableFreeSpace
    foreach ($vm in $lab) {
        Progress "Removing verified VM $($vm.Name)"
        if ((Get-VM -Id $vm.Id).State -ne 'Off') {
            Stop-VM -VM $vm -TurnOff -Force -Confirm:$false
            $report.stopped += $vm.Name
        }
        if ((Get-VM -Id $vm.Id).State -ne 'Off') { throw "Guest remains active: $($vm.Name)" }
        foreach ($drive in Get-VMHardDiskDrive -VM $vm) {
            if (-not $candidates.ContainsKey($drive.Path) -or $candidates[$drive.Path].root -ine $known[$vm.Name].root) { throw 'Disk attachment changed' }
            Progress "Detaching $($drive.Path)"
            Remove-VMHardDiskDrive -VMHardDiskDrive $drive -Confirm:$false
            $report.detached += $drive.Path
        }
        Progress "Unregistering $($vm.Name)"
        Remove-VM -VM $vm -Force -Confirm:$false
        $report.removedVMs += @{name=$vm.Name; id=[string]$vm.Id}
    }
    foreach ($process in Get-CimInstance Win32_Process -Filter "Name='vmconnect.exe'") {
        if (-not $process.CommandLine) { continue }
        $matching = @($lab | Where-Object { $process.CommandLine -match [regex]::Escape($_.Name) -or $process.CommandLine -match [regex]::Escape($_.Id.ToString()) })
        if (-not $matching.Count) { continue }
        $window = Get-Process -Id $process.ProcessId -ErrorAction SilentlyContinue
        if ($window) {
            $null = $window.CloseMainWindow()
            if (-not $window.WaitForExit(2000)) { Stop-Process -InputObject $window }
            $report.sessionsClosed++
        }
    }
    foreach ($path in @($candidates.Keys)) {
        Progress "Checking attachment of $path"
        if ((Get-VHD -Path $path).Attached) { throw "Still-attached disk: $path" }
    }
    # Remove disposable descendants before their disposable parents. The
    # official image is outside the candidate map and remains untouched.
    $remaining = @($candidates.Keys)
    while ($remaining.Count) {
        $parents = @($remaining | ForEach-Object { $candidates[$_].parent } | Where-Object {$_})
        $leaves = @($remaining | Where-Object {$_ -notin $parents})
        if (-not $leaves.Count) { throw 'Invalid disposable disk parent graph' }
        foreach ($path in $leaves) {
            Progress "Deleting $path"
            $item = Assert-Local $path $candidates[$path].root
            if ($item.FullName -ieq $base) { throw 'Official image was selected' }
            Remove-Item -LiteralPath $item.FullName -Force
            if (Test-Path -LiteralPath $path) { throw "Disk remains: $path" }
            $report.removedDisks += @{path=$path; bytes=$candidates[$path].bytes}
            $report.removedBytes += $candidates[$path].bytes
        }
        $remaining = @($remaining | Where-Object {$_ -notin $leaves})
    }
    $report.volumeFreeAfter = [IO.DriveInfo]::new([IO.Path]::GetPathRoot($target)).AvailableFreeSpace
    $report.remainingVMs = @(Get-VM | Select-Object Name,Id,State,Path)
    if (@(Get-VM | Where-Object { $_.Id -in $lab.Id }).Count) { throw 'A removed guest remains registered' }
    $report.state = 'complete'
    Progress 'Cleanup complete'
} catch {
    $report.state = 'failed'
    $report.error = $_.Exception.Message
    throw
} finally {
    $report | ConvertTo-Json -Depth 10 | Set-Content -LiteralPath $reportPath -Encoding UTF8
}

