#Requires -Version 5.1
[CmdletBinding(SupportsShouldProcess)]
param(
    [ValidatePattern('^v?[0-9]+\.[0-9]+\.[0-9]+$')]
    [string]$Version,
    [switch]$Interactive
)

$ErrorActionPreference = 'Stop'
$platform = [System.Runtime.InteropServices.RuntimeInformation]
if (-not $platform::IsOSPlatform([System.Runtime.InteropServices.OSPlatform]::Windows) -or
    $platform::OSArchitecture -ne [System.Runtime.InteropServices.Architecture]::X64) {
    throw 'The ArcSafe MSI requires Windows x64.'
}

$repo = 'kai39x/ArcSafe'
$assetName = 'ArcSafe-Windows-x64.msi'
$releaseEndpoint = if ($Version) { 'tags/v' + $Version.TrimStart('v') } else { 'latest' }
$release = Invoke-RestMethod -Uri "https://api.github.com/repos/$repo/releases/$releaseEndpoint" `
    -UserAgent 'ArcSafe-Installer' -TimeoutSec 45
$tag = $release.tag_name
if ($tag -notmatch '^v[0-9]+\.[0-9]+\.[0-9]+$' -or $release.draft -or $release.prerelease -or
    ($Version -and $tag -ne ('v' + $Version.TrimStart('v')))) {
    throw 'GitHub did not return the requested stable ArcSafe release.'
}
$matching = @($release.assets | Where-Object { $_.name -ceq $assetName })
if ($matching.Count -ne 1 -or $matching[0].digest -notmatch '^sha256:([a-f0-9]{64})$') {
    throw "The $tag release does not provide an MSI with a SHA-256 digest."
}
$expected = $Matches[1]

$work = Join-Path ([System.IO.Path]::GetTempPath()) ('ArcSafe-install-' + [guid]::NewGuid().ToString('N'))
[void][System.IO.Directory]::CreateDirectory($work)
$msi = Join-Path $work $assetName
try {
    Invoke-WebRequest -UseBasicParsing -Uri "https://github.com/$repo/releases/download/$tag/$assetName" `
        -OutFile $msi -TimeoutSec 180
    if ((Get-FileHash -Algorithm SHA256 -LiteralPath $msi).Hash -ine $expected) {
        throw "The downloaded $assetName does not match the SHA-256 published for $tag."
    }
    if ($PSCmdlet.ShouldProcess("ArcSafe $tag", 'Install for the current Windows user')) {
        $msiexec = Join-Path $env:SystemRoot 'System32\msiexec.exe'
        $options = if ($Interactive) { '/norestart' } else { '/quiet /norestart' }
        $result = Start-Process -FilePath $msiexec -ArgumentList "/i `"$msi`" $options" `
            -Wait -PassThru -WindowStyle Hidden
        if ($result.ExitCode -eq 3010) {
            Write-Warning "ArcSafe $tag was installed. Windows requested a restart."
        } elseif ($result.ExitCode -ne 0) {
            throw "ArcSafe installation failed. Windows Installer exit code: $($result.ExitCode)."
        } else {
            Write-Output "Installed ArcSafe $tag for the current user. Open ArcSafe from Start."
        }
    }
} finally {
    [System.IO.File]::Delete($msi)
    [System.IO.Directory]::Delete($work)
}
