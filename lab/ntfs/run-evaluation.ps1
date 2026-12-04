# Launch the local Microsoft evaluation lab after the host's Hyper-V reboot.
# This entry point is suitable for an ordinary (non-elevated) interactive login.
param([switch]$SplitZip, [switch]$GuiSplit, [switch]$ZipDisks)
$ErrorActionPreference = 'Stop'
$principal = [Security.Principal.WindowsPrincipal]::new([Security.Principal.WindowsIdentity]::GetCurrent())
if (-not $principal.IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator)) {
    $argsForAdmin = '-NoProfile -ExecutionPolicy RemoteSigned -File "{0}"' -f $PSCommandPath
    if ($SplitZip) { $argsForAdmin += ' -SplitZip' }
    if ($GuiSplit) { $argsForAdmin += ' -GuiSplit' }
    if ($ZipDisks) { $argsForAdmin += ' -ZipDisks' }
    Start-Process -WindowStyle Hidden -FilePath "$env:SystemRoot\System32\WindowsPowerShell\v1.0\powershell.exe" -ArgumentList $argsForAdmin -Verb RunAs
    return
}
$repo = (Resolve-Path "$PSScriptRoot\..\..").Path
$media = "$repo\target\ntfs-media"
$transcript = Join-Path $media ("lab-console-{0}-{1}.log" -f (Get-Date -Format 'yyyyMMdd-HHmmss'),$PID)
Start-Transcript -LiteralPath $transcript | Out-Null
try {
    $metadata = Get-Content -Raw -LiteralPath "$media\download.json" | ConvertFrom-Json
    $imagePath = Join-Path $media 'Windows-Server-2025-Datacenter-Evaluation-en-US.vhdx'
    if ((Get-Item -LiteralPath $imagePath).Length -ne $metadata.bytes -or
        (Get-FileHash -LiteralPath $imagePath).Hash -ne $metadata.sha256) {
        throw 'Local evaluation image differs from the verified download'
    }
    (Get-Service vmms).WaitForStatus('Running', [TimeSpan]::FromMinutes(2))
    if ($ZipDisks -and (Get-VHD -Path $imagePath).Attached) {
        # Another lab may still be using the verified original as its parent.
        # Use a fresh standalone copy and leave that guest and its disks alone.
        $copyFolder = (New-Item -ItemType Directory -Path "$repo\target\zip-disks-media-$([guid]::NewGuid())").FullName
        $copy = Join-Path $copyFolder (Split-Path $imagePath -Leaf)
        Copy-Item -LiteralPath $imagePath -Destination $copy
        if ((Get-Item -LiteralPath $copy).Length -ne $metadata.bytes -or (Get-FileHash -LiteralPath $copy).Hash -ne $metadata.sha256) {
            throw 'The dedicated NTFS lab copy does not match the verified evaluation image'
        }
        $imagePath = $copy
    }
    & "$PSScriptRoot\run.ps1" -BaseVhdx $imagePath -EvaluationFirstBoot -SplitZip:$SplitZip -GuiSplit:$GuiSplit -ZipDisks:$ZipDisks
} finally { Stop-Transcript | Out-Null }
