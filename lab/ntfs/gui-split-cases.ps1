# Invoked by run.ps1 after preparing the dedicated guest and data volume.
function Start-LabGui([string]$Mode) {
    Invoke-Command -Session $session {
        param($mode,$dir,$expectedHash)
        $app = 'C:\ArcSafeLab\arcsafe-gui.exe'
        if ((Get-FileHash -LiteralPath $app).Hash -ne $expectedHash) { throw 'GUI hash mismatch after boot' }
        $exe = if ($mode -eq 'extract') { 'C:\ArcSafeLab\gui-breakpoint.exe' } else { $app }
        $action = if ($mode -eq 'extract') { New-ScheduledTaskAction -Execute $exe -Argument $dir }
            else { New-ScheduledTaskAction -Execute $exe -WorkingDirectory 'C:\ArcSafeLab' }
        $user = "$env:COMPUTERNAME\ArcSafeWorker"
        $principal = New-ScheduledTaskPrincipal -UserId $user -LogonType Interactive -RunLevel Limited
        Register-ScheduledTask -TaskName ArcSafeGui -Action $action -Principal $principal -Force | Out-Null
        $deadline = (Get-Date).AddMinutes(3)
        do {
            if ((Get-CimInstance Win32_ComputerSystem).UserName -ieq $user) { break }
            Start-Sleep -Seconds 1
        } while ((Get-Date) -lt $deadline)
        Start-ScheduledTask -TaskName ArcSafeGui
        $deadline = (Get-Date).AddSeconds(30)
        do {
            $gui = @(Get-CimInstance Win32_Process -Filter "Name='arcsafe-gui.exe'" | Where-Object ExecutablePath -EQ $app)
            if ($gui.Count -eq 1 -and ($mode -ne 'extract' -or (Select-String -LiteralPath C:\ArcSafeLab\work\debug.log -Pattern '^READY' -Quiet -ErrorAction SilentlyContinue))) {
                if ($gui[0].SessionId -eq 0) { throw 'GUI is not on the interactive desktop' }
                $gui[0] | Invoke-CimMethod -MethodName GetOwnerSid | Select-Object -ExpandProperty Sid
                return
            }
            Start-Sleep -Milliseconds 300
        } while ((Get-Date) -lt $deadline)
        $trace = Get-Content -LiteralPath C:\ArcSafeLab\work\debug.log -ErrorAction SilentlyContinue | Out-String
        $task = Get-ScheduledTaskInfo -TaskName ArcSafeGui
        $desktop = (Get-CimInstance Win32_ComputerSystem).UserName
        throw "Portable GUI did not start in $mode mode. Desktop user = '$desktop'. Task returned $($task.LastTaskResult). $trace"
    } -ArgumentList $Mode,$guestDir,$guiHash
}

function Stop-TestOS {
    Invoke-Command -Session $session {
        Start-Process "$env:SystemRoot\System32\shutdown.exe" -ArgumentList '/s','/f','/t','1' -WindowStyle Hidden
    }
    $deadline = (Get-Date).AddMinutes(2)
    while ((Get-VM -Id $vm.Id).State -ne 'Off') {
        if ((Get-Date) -gt $deadline) { throw 'The guest did not shut down after collecting evidence' }
        Start-Sleep -Seconds 1
    }
    Remove-PSSession $session
}

$passed = 0
foreach ($kind in $kinds) {
    $folder = "$run\$kind"
    $case = [guid]::NewGuid().ToString()
    $guestDir = "R:\ArcSafeCases\ArcSafe-$case"
    $boot = Invoke-Command -Session $session {
        param($dir,$volume)
        if ((Get-Volume -DriveLetter R).UniqueId -ne $volume) { throw 'Unexpected test volume' }
        New-Item -ItemType Directory -Path $dir | Out-Null
        (Get-CimInstance Win32_OperatingSystem).LastBootUpTime.ToUniversalTime().ToString('o')
    } -ArgumentList $guestDir,$activeVolume
    foreach ($fixture in Get-ChildItem -LiteralPath $folder -File | Where-Object Name -Match '^source\.zip\.[0-9]{3}$') {
        $destination = "$guestDir\$($fixture.Name)"
        Copy-Item -ToSession $session -LiteralPath $fixture.FullName -Destination $destination
        $digest = Invoke-Command -Session $session {param($p) (Get-FileHash -LiteralPath $p).Hash} -ArgumentList $destination
        if ($digest -ne (Get-FileHash -LiteralPath $fixture.FullName).Hash) { throw 'Fixture transfer mismatch' }
    }
    if ((Start-LabGui extract) -ne $guestInfo.workerSid) { throw 'The GUI is not running as the standard worker' }
    Save-Json @{phase='extract'; vm=$name; kind=$kind; archive="$guestDir\source.zip.002"
                output="$guestDir\out"; journal="$guestDir\journal"; guiSHA256=$guiHash} "$run\gui-state.json"
    $deadline = (Get-Date).AddMinutes(20)
    $armed = $null
    do {
        $armed = Invoke-Command -Session $session {
            $path = 'C:\ArcSafeLab\work\armed.json'
            if (Test-Path -LiteralPath $path) { Get-Content -LiteralPath $path -Raw }
        }
        if (-not $armed) { Start-Sleep -Milliseconds 250 }
    } until ($armed -or (Get-Date) -gt $deadline)
    if (-not $armed) { throw 'The second GUI cut did not reach its breakpoint' }
    $arm = $armed | ConvertFrom-Json
    if ($arm.cut -ne 2 -or $arm.boundary -ne 'PartTruncated' -or $arm.part -ne 2 -or $arm.eof -ne 0 -or $arm.allocated -le 0) {
        throw 'The paused GUI is outside the required cut point'
    }
    $event = Invoke-Command -Session $session {
        param($dir,$guiPid)
        $gui = Get-CimInstance Win32_Process -Filter "ProcessId=$guiPid"
        if ($gui.ExecutablePath -ne 'C:\ArcSafeLab\arcsafe-gui.exe') { throw 'Pause did not belong to the portable GUI' }
        @{workerSid=($gui | Invoke-CimMethod -MethodName GetOwnerSid).Sid
          lengths=@(Get-ChildItem -LiteralPath $dir -File | Where-Object Name -Match '^source\.zip\.[0-9]{3}$' | Sort-Object Name | ForEach-Object Length)
          files=@(Get-Item -LiteralPath "$dir\out\a.bin","$dir\out\sub\b.bin" | ForEach-Object Name)
          trace=(Get-Content -LiteralPath C:\ArcSafeLab\work\debug.log -Raw)}
    } -ArgumentList $guestDir,$arm.guiPid
    if ($event.workerSid -ne $guestInfo.workerSid -or ($event.lengths -join ',') -ne '1572864,0,0' -or $event.files.Count -ne 2) {
        throw 'Second cut does not show both published files and the expected partially released source'
    }
    Stop-VM -VM $vm -TurnOff -Confirm:$false
    if ((Get-VM -Id $vm.Id).State -ne 'Off') { throw 'Hyper-V did not power off the guest' }
    Save-Json @{previousBoot=$boot;armed=$arm;observed=$event;offUtc=[DateTime]::UtcNow.ToString('o')} "$folder\off.json"
    Remove-PSSession $session
    Start-CleanGuestOS
    $session = Connect-Guest
    $activeVolume = Get-LabVolume
    $cold = Check-Evidence $folder PartTruncated 2 "$folder\cold.json"
    if ([datetime]$cold.boot -le [datetime]$boot) { throw 'The guest did not cold boot' }
    if ((Start-LabGui resume) -ne $guestInfo.workerSid) { throw 'Resume GUI is not running as the standard worker' }
    Save-Json @{phase='resume';vm=$name;kind=$kind;journal="$guestDir\journal";guiSHA256=$guiHash} "$run\gui-state.json"
    $deadline = (Get-Date).AddMinutes(20)
    $done = $false
    do {
        $done = Invoke-Command -Session $session {
            param($dir)
            $parts = @(Get-ChildItem -LiteralPath $dir -File | Where-Object Name -Match '^source\.zip\.[0-9]{3}$')
            $stage = @(Get-ChildItem -LiteralPath "$dir\out" -Directory -Force -Filter '.arcsafe-*')
            $parts.Count -eq 3 -and @($parts | Where-Object Length -NE 0).Count -eq 0 -and $stage.Count -eq 0
        } -ArgumentList $guestDir
        if (-not $done) { Start-Sleep -Seconds 1 }
    } until ($done -or (Get-Date) -gt $deadline)
    if (-not $done) { throw 'GUI resume did not finish' }
    $final = Check-Evidence $folder Finished 2 "$folder\final.json"
    [pscustomobject][ordered]@{
        format=$kind; bootUtc=$cold.boot; partSHA256=($cold.parts | ConvertTo-Json -Depth 4 -Compress)
        journalSHA256=$cold.journalSha256; pending=$cold.state.pending; recordedLength=$cold.state.recordedLength
        aBinSHA256=$cold.files.'a.bin'; subBBinSHA256=$cold.files.'sub/b.bin'
        finalJournalSHA256=$final.journalSha256; finalDone=$final.state.done
    } | Export-Csv -LiteralPath "$run\boot-hashes.csv" -NoTypeInformation -Append -Encoding UTF8
    ++$passed
    Stop-TestOS
    $session = $null
    if ($passed -lt $kinds.Count) {
        Start-CleanGuestOS
        $session = Connect-Guest
        $activeVolume = Get-LabVolume
    }
}
Save-Json @{phase='completed';powerCutsPassed=$passed;guiSHA256=$guiHash} "$run\gui-state.json"
