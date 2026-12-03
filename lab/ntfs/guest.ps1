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
$archive = Join-Path $root 'source.zip'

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
    @{
        files = $files; archive = $source; journalSha256 = $journalHash; token=$token
    } | ConvertTo-Json -Compress -Depth 6
    return
}

if ($Action -eq 'measure') {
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
        if ($Action -eq 'measure' -and $number -eq 1 -and $point -in 'BeforeTruncate','BeforeAllocation','CutSynced') {
            $samples[$point] = @{
                allocated = [ArcSafeAllocation]::Bytes($archive)
                free = [IO.DriveInfo]::new('R').TotalFreeSpace
                length = (Get-Item -LiteralPath $archive).Length
            }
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
    @{
        before=$samples.BeforeTruncate; afterEof=$samples.BeforeAllocation; after=$samples.CutSynced; token=$token
        allocatedReleased = [long]$samples.BeforeTruncate.allocated - $samples.CutSynced.allocated
        volumeFreeDelta = [long]$samples.CutSynced.free - $samples.BeforeTruncate.free
        logicalReleased = [long]$samples.BeforeTruncate.length - $samples.CutSynced.length
    } | ConvertTo-Json -Compress -Depth 5
}