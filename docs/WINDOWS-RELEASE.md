# Build and sign a Windows release

In PowerShell, build the x64 binaries and package them. The default package and the CI workflow are unsigned.

```powershell
$env:RUSTFLAGS = '-C target-feature=+crt-static'
cargo build --locked --release --workspace --target x86_64-pc-windows-msvc
if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }
$bin = 'target/x86_64-pc-windows-msvc/release'
python .github/scripts/package_windows.py $bin target/portable
```

## Optional Authenticode signing

Use the Windows SDK's SignTool, a trusted code-signing certificate in the signing account's **Personal** store (`Cert:\CurrentUser\My`), access to its private key, and your provider's RFC 3161 timestamp URL for SignTool. List the available code-signing certificate thumbprints with `Get-ChildItem Cert:\CurrentUser\My -CodeSigningCert | Select-Object Subject, Thumbprint`. Choose the release certificate explicitly.

```powershell
$thumbprint = Read-Host 'Code-signing certificate thumbprint'
$tsa = Read-Host 'RFC 3161 timestamp server URL'
python .github/scripts/package_windows.py $bin target/portable-signed --sign --certificate-thumbprint $thumbprint --timestamp-url $tsa
```

Run from a shell with `signtool.exe` on `PATH`, or append `--signtool` followed by the quoted path to the SDK executable. SignTool uses SHA-256 for the file digest and the timestamp digest. Its `/sha1` option identifies the certificate by thumbprint. The script verifies each signature with Authenticode policy and requires a timestamp. Sign or verification warnings fail the command. If the certificate is missing, SignTool reports that no matching certificate was found. [Microsoft SignTool documentation](https://learn.microsoft.com/en-us/windows/win32/seccrypto/signtool)

Publish `target/portable-signed/ArcSafe-Windows-x64.zip` and, for individual downloads, the two executables in its companion folder. The script creates those files and their `SHA256SUMS.txt` from the signed binaries only after both signatures have passed verification. The original Cargo binaries stay available for another build or unsigned packaging.

## Verification evidence

On 4 December 2026, SignTool verified the SHA-256 Authenticode signature and RFC 3161 timestamp for both executables signed by the packager in an isolated Windows guest. The lab used a test certificate and a local timestamp authority. [Test report, file hashes, and SignTool log](../lab/signing/results/2026-12-04/README.md)
