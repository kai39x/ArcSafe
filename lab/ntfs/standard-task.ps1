# The management session submits work over loopback to an endpoint running
# as the authenticated ordinary user. The VM has no network adapter.
param(
    [Parameter(Mandatory)][guid]$Id,
    [ValidateSet('crash','measure','snapshot','inspect','resume')][string]$Action,
    [ValidateSet('Published','BlockMemberPublished','BeforeTruncate','Truncated','CutSynced','CutRecorded','PartTruncated','PartSynced')][string]$Boundary,
    [ValidateRange(0,2)][int]$Cut
)
$ErrorActionPreference = 'Stop'
if (-not $global:ArcSafeWorkerSession -or $global:ArcSafeWorkerSession.State -ne 'Opened') {
    $credential = [pscredential]::new("$env:COMPUTERNAME\ArcSafeWorker", $global:ArcSafeWorkerPassword)
    $global:ArcSafeWorkerSession = New-PSSession -ComputerName localhost -Credential $credential -Authentication Negotiate -ConfigurationName ArcSafeWorker
}
Invoke-Command -Session $global:ArcSafeWorkerSession {
    param($id,$action,$boundary,$cut)
    try { & C:\ArcSafeLab\guest.ps1 $id $action $boundary $cut }
    catch { throw "$action failed: $($_.Exception.Message) at $($_.ScriptStackTrace)" }
} -ArgumentList $Id,$Action,$Boundary,$Cut
