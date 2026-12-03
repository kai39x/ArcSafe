# Launch the local Microsoft evaluation lab after the host's Hyper-V reboot.
# This entry point is suitable for an ordinary (non-elevated) interactive login.
$ErrorActionPreference = 'Stop'
$principal = [Security.Principal.WindowsPrincipal]::new([Security.Principal.WindowsIdentity]::GetCurrent())
if (-not $principal.IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator)) {
    $argsForAdmin = '-NoProfile -ExecutionPolicy RemoteSigned -File "{0}"' -f $PSCommandPath
    Start-Process -FilePath "$env:SystemRoot\System32\WindowsPowerShell\v1.0\powershell.exe" -ArgumentList $argsForAdmin -Verb RunAs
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
    & "$PSScriptRoot\run.ps1" -BaseVhdx $imagePath -EvaluationFirstBoot
} finally { Stop-Transcript | Out-Null }
