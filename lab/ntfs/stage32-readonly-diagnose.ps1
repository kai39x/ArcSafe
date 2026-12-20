#requires -RunAsAdministrator
#requires -Modules Hyper-V
$ErrorActionPreference='Stop'
$repo=(Resolve-Path "$PSScriptRoot\..\..").Path
$root=(Resolve-Path "$repo\target\verification-privileged-6ee173e21940475ea63c067576ebd3fc").Path
$e=(Resolve-Path "$repo\lab\ntfs\results\stage32-powerloss-0244e43a17094e1a8f99e10052ac884f\ReFS").Path
$diskPath=Join-Path $root 'data.vhdx'
$mount=Join-Path $root 'cold-readonly'
Start-Transcript "$e/readonly-transcript.log" | Out-Null
try {
 $vhd=Get-VHD -Path $diskPath
 if($vhd.Attached){throw 'Disposable guest data disk is still attached'}
 $disk=Mount-VHD -Path $diskPath -ReadOnly -NoDriveLetter -PassThru | Get-Disk
 try {
  if($disk.IsBoot -or $disk.IsSystem -or (Get-VHD -Path $diskPath).DiskNumber -ne $disk.Number){throw 'Unexpected test disk identity'}
  if($disk.IsOffline){Set-Disk -Number $disk.Number -IsOffline $false}
  $partition=@(Get-Partition -DiskNumber $disk.Number | Where-Object {($_ | Get-Volume -ErrorAction SilentlyContinue).FileSystem -eq 'ReFS'})
  if($partition.Count -ne 1){throw 'Expected one ReFS test partition'}
  Add-PartitionAccessPath -DiskNumber $disk.Number -PartitionNumber $partition[0].PartitionNumber -AccessPath $mount
  try {
   $case=Join-Path $mount 'ArcSafeCases/Verification-56357623d4524a81ae7c201d92b8b390'
   $source=Join-Path $case 'sample.zip'
   $reference=Get-Content "$e/filesystem-zip-Truncated-1.json.reference.json" -Raw|ConvertFrom-Json
   $prefix=[int]$reference.cuts[0]
   $file=[IO.File]::OpenRead($source)
   try {
    $bytes=New-Object byte[] $prefix
    $read=0
    while($read -lt $prefix){$n=$file.Read($bytes,$read,$prefix-$read); if($n -eq 0){throw 'Unexpected EOF'}; $read+=$n}
    $sha=[Security.Cryptography.SHA256]::Create()
    try {$prefixSha=([BitConverter]::ToString($sha.ComputeHash($bytes))).Replace('-','').ToLowerInvariant()}finally{$sha.Dispose()}
   }finally{$file.Dispose()}
   $out=[ordered]@{sourceLength=(Get-Item $source).Length; sourceSha256=(Get-FileHash $source).Hash.ToLowerInvariant(); retainedPrefixSha256=$prefixSha; expectedPrefixSha256=$reference.prefixHashes."$prefix"; journalSha256=(Get-FileHash "$case/journal").Hash.ToLowerInvariant(); published=@{}}
   Get-ChildItem "$case/out" -File | ForEach-Object {$out.published[$_.Name]=(Get-FileHash $_.FullName).Hash.ToLowerInvariant()}
   $out | ConvertTo-Json -Depth 5 | Set-Content "$e/filesystem-zip-Truncated-1.json.readonly-evidence.json" -Encoding UTF8
   Copy-Item -LiteralPath $source -Destination "$e/filesystem-zip-Truncated-1.cold.zip"
  }finally{Remove-PartitionAccessPath -DiskNumber $disk.Number -PartitionNumber $partition[0].PartitionNumber -AccessPath $mount}
 }finally{Dismount-VHD -Path $diskPath}
} catch { $_ | Out-String | Set-Content "$e/readonly-error.txt"; throw } finally {Stop-Transcript | Out-Null}
