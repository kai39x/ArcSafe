param(
    [Parameter(Mandatory)][guid]$Id,
    [ValidateSet('crash','measure','snapshot','inspect','resume')][string]$Action,
    [string]$Boundary, [int]$Cut
)
$ErrorActionPreference = 'Stop'
$identity = [Security.Principal.WindowsIdentity]::GetCurrent()
$sid = $identity.User.Value
$groups = @($identity.Groups | ForEach-Object { $_.Value })
$privileges = @(& whoami.exe /priv /fo csv /nh | ConvertFrom-Csv -Header Name,Description,State | ForEach-Object Name)
if ($LASTEXITCODE -ne 0 -or -not $privileges -or $identity.Name -ine "$env:COMPUTERNAME\ArcSafeWorker" -or
    $groups -contains 'S-1-5-32-544' -or @($privileges | Where-Object {
        $_ -in 'SeBackupPrivilege','SeRestorePrivilege','SeManageVolumePrivilege'
    }).Count) { throw 'Expected an ordinary guest account without storage privileges' }
$token = @{user=$identity.Name; sid=$sid; groups=$groups; privileges=$privileges}
$vol = [IO.DriveInfo]::new('R')
if ($vol.DriveFormat -ne 'NTFS' -or $vol.VolumeLabel -cne 'ArcSafeLab') {
    throw 'R: must be the dedicated ArcSafeLab NTFS volume'
}
$root = "R:\ArcSafeCases\ArcSafe-$Id"
$parts = @(Get-ChildItem -LiteralPath $root -File -Filter 'source.zip.*' |
    Where-Object Name -Match '^source\.zip\.[0-9]{3}$' | Sort-Object Name)
if ($parts.Count -eq 0 -and (Test-Path -LiteralPath "$root\source.z01")) {
    $parts = @(Get-Item -LiteralPath "$root\source.z01","$root\source.z02","$root\source.zip")
}
$solidSeven = Test-Path -LiteralPath "$root\source.7z" -PathType Leaf
$archive = if ($parts.Count -gt 0) {
    if ($parts.Count -ne 3) { throw 'Expected all three generated ZIP parts' }
    $parts[1].FullName
} elseif ($solidSeven) { Join-Path $root 'source.7z' } else { Join-Path $root 'source.zip' }

if (($Action -eq 'measure' -or ($Action -eq 'snapshot' -and ($parts.Count -gt 0 -or $solidSeven))) -and
    -not ('ArcSafeAllocation' -as [type])) {
    # FILE_STANDARD_INFO.AllocationSize includes cluster rounding. Query through
    # a shared handle while the core still owns and locks the archive.
    Add-Type -TypeDefinition @'
using System;
using System.IO;
using System.Runtime.InteropServices;
using Microsoft.Win32.SafeHandles;
public static class ArcSafeAllocation {
    [StructLayout(LayoutKind.Sequential)]
    private struct StandardInfo {
        public long AllocationSize, EndOfFile;
        public uint NumberOfLinks;
        public byte DeletePending, Directory;
    }
    [DllImport("kernel32.dll", SetLastError=true)]
    private static extern bool GetFileInformationByHandleEx(SafeFileHandle file,
        int infoClass, out StandardInfo info, uint size);
    public static long Bytes(string path) {
        using (var f = new FileStream(path, FileMode.Open, FileAccess.Read,
               FileShare.ReadWrite | FileShare.Delete)) {
            StandardInfo info;
            if (!GetFileInformationByHandleEx(f.SafeFileHandle, 1, out info,
                (uint)Marshal.SizeOf(typeof(StandardInfo))))
                throw new System.ComponentModel.Win32Exception(Marshal.GetLastWin32Error());
            return info.AllocationSize;
        }
    }
}
'@
}

function Measure-Storage {
    $paths = if ($parts.Count -gt 0) { $parts.FullName } else { @($archive) }
    $perPart = @{}
    $allocated = 0L
    $length = 0L
    foreach ($path in $paths) {
        $eof = (Get-Item -LiteralPath $path).Length
        $bytes = [ArcSafeAllocation]::Bytes($path)
        $allocated += $bytes
        $length += $eof
        $perPart[(Split-Path -Leaf $path)] = @{allocated=$bytes; length=$eof}
    }
    @{
        allocated = $allocated; length = $length; parts = $perPart
        free = [IO.DriveInfo]::new('R').TotalFreeSpace
    }
}

if ($Action -eq 'snapshot') {
    $files = @{}
    $out = Join-Path $root 'out'
    if (Test-Path -LiteralPath $out) {
        Get-ChildItem -LiteralPath $out -Recurse -File -Force | ForEach-Object {
            $name = $_.FullName.Substring($out.Length + 1).Replace('\','/')
            $files[$name] = (Get-FileHash -LiteralPath $_.FullName).Hash.ToLowerInvariant()
        }
    }
    $source = if (Test-Path -LiteralPath $archive) {
        @{ length = (Get-Item -LiteralPath $archive).Length
           sha256 = (Get-FileHash -LiteralPath $archive).Hash.ToLowerInvariant() }
    }
    $journalPath = Join-Path $root 'journal'
    $journalHash = if (Test-Path -LiteralPath $journalPath) { (Get-FileHash -LiteralPath $journalPath).Hash }
    $partState = @{}
    foreach ($part in $parts) {
        $partState[$part.Name] = @{length=$part.Length; sha256=(Get-FileHash -LiteralPath $part.FullName).Hash.ToLowerInvariant()}
    }
    $storage = if ($parts.Count -gt 0 -or $solidSeven) { Measure-Storage }
    if (-not $journalHash) { throw 'No journal survived' }
    @{
        files = $files; archive = $source; parts = $partState; journalSha256 = $journalHash; token=$token; storage=$storage
    } | ConvertTo-Json -Compress -Depth 6
    return
}


$journal = "$root\journal"
$start = [Diagnostics.ProcessStartInfo]::new()
$start.FileName = 'C:\ArcSafeLab\arcsafe.exe'
$start.Arguments = switch ($Action) {
    'inspect' { "status $journal --verify-json" }
    'resume'  { "resume $journal --yes" }
    default   { "extract $archive -o $root\out --journal $journal --mode max-space --yes --checkpoint-stdio" }
}
$start.UseShellExecute = $false
$start.CreateNoWindow = $true
$start.RedirectStandardInput = $true
$start.RedirectStandardOutput = $true
$start.RedirectStandardError = $true
$proc = [Diagnostics.Process]::Start($start)
$samples = @{}
try {
    $errors = $proc.StandardError.ReadToEndAsync()
    while ($null -ne ($line = $proc.StandardOutput.ReadLine())) {
        if ($Action -eq 'inspect') { $line; continue }
        if ($line -notmatch '^CHECKPOINT (\d+) (\w+)$') { throw "Unexpected CLI output $line" }
        $number = [int]$Matches[1]
        $point = $Matches[2]
        if ($Action -eq 'crash' -and $number -eq $Cut -and $point -eq $Boundary) {
            $event = @{event='armed'; id="$Id"; cut=$number; boundary=$point; token=$token}
            'ARCSAFE_LAB ' + ($event | ConvertTo-Json -Depth 5 -Compress)
            # CLI remains blocked on its anonymous stdin pipe until VM power-off.
            while ($true) { Start-Sleep -Seconds 1 }
        }
        if ($Action -eq 'measure' -and $number -eq $Cut -and $point -in 'BeforeTruncate','BeforeAllocation','PartTruncated','CutSynced') {
            $samples[$point] = Measure-Storage
        }
        $proc.StandardInput.WriteLine('continue')
        $proc.StandardInput.Flush()
    }
    $proc.WaitForExit()
    if ($proc.ExitCode -ne 0) { throw "Release CLI $Action failed: $($errors.Result)" }
    if ($Action -eq 'crash') { throw 'Missing release checkpoint' }
} finally { $proc.Dispose() }
if ($Action -eq 'measure') {
    if ($samples.Count -ne 3) { throw 'Missing allocation samples' }
    $afterEof = if ($parts.Count -gt 0) { $samples.PartTruncated } else { $samples.BeforeAllocation }
    @{
        cut=$Cut; before=$samples.BeforeTruncate; afterEof=$afterEof; after=$samples.CutSynced; token=$token
        allocatedReleased = [long]$samples.BeforeTruncate.allocated - $samples.CutSynced.allocated
        volumeFreeDelta = [long]$samples.CutSynced.free - $samples.BeforeTruncate.free
        logicalReleased = [long]$samples.BeforeTruncate.length - $samples.CutSynced.length
    } | ConvertTo-Json -Compress -Depth 5
}
