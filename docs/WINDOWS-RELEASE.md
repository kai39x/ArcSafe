# Windows release process

Build on Windows x64 with Rust, Python 3.12 or newer, and the WiX CLI. The CI workflow builds unsigned artifacts. Install WiX once in a project-local tool directory using a .NET SDK and the .NET 6 runtime.

```powershell
dotnet tool install wix --version 5.0.2 --tool-path target/wix
$env:RUSTFLAGS = '-C target-feature=+crt-static'
cargo build --locked --release --workspace --target x86_64-pc-windows-msvc
$bin = 'target/x86_64-pc-windows-msvc/release'
python .github/scripts/package_windows.py $bin target/windows-release --installer --wix target/wix/wix.exe
```

The MSI installs for the current user under `%LOCALAPPDATA%\Programs\ArcSafe` and adds an ArcSafe entry to Start. Its version comes from the Cargo workspace. Enable Explorer commands from the installed app if desired. Uninstalling preserves preferences and journals. The portable ZIP includes both executables, licenses, the Windows guide and a checksum file for the executables.

## Sign a release

Use the Windows SDK's SignTool and a trusted code-signing certificate with an accessible private key in `Cert:\CurrentUser\My`. Use your provider's RFC 3161 timestamp URL. The packager signs and verifies staging copies of the executables before building the MSI and ZIP. It signs and verifies the finished MSI, then generates SHA-256 checksums. An unavailable certificate, timestamp or valid signature fails the command before publishing the output directory.

```powershell
$thumbprint = Read-Host 'Code-signing certificate thumbprint'
$tsa = Read-Host 'RFC 3161 timestamp server URL'
python .github/scripts/package_windows.py $bin target/windows-release-signed --installer --wix target/wix/wix.exe --sign --certificate-thumbprint $thumbprint --timestamp-url $tsa
```

Add `--signtool` with the full path to SignTool if it is outside `PATH`. The script uses SHA-256 for the Authenticode and timestamp digests. The `/sha1` option selects the certificate by thumbprint. [Microsoft SignTool documentation](https://learn.microsoft.com/en-us/windows/win32/seccrypto/signtool)

## Verify and publish

1. On a Windows account with no ArcSafe MSI installed, run `python .github/scripts/windows_distribution_smoke.py target/windows-release-signed`. The smoke test verifies the checksums, exercises Safe extraction from both distributions, and removes its test installation. Open the GUI from each distribution and confirm Safe is selected on a fresh launch.
2. For a signed release, run `signtool verify /pa /tw` on each executable and the MSI. Compare the actual downloads with `SHA256SUMS.txt`.
3. Publish the MSI, ZIP, `arcsafe-gui.exe`, `arcsafe.exe` and `SHA256SUMS.txt` from the same output directory. Use the tested source revision for the release tag.

The output directory must be new for a complete release. Both the MSI and ZIP embed the same executable bytes supplied for standalone downloads. Building without `--installer` still produces the portable ZIP alone.

## Verification

On 14 December 2026, Windows 11 launched both GUIs with Safe selected. The distribution smoke test matched the released SHA-256 digests against the portable and installed executables, ran Safe extraction, and removed the test installation. The Start shortcut was removed and the existing portable Explorer menu was preserved.

In an isolated Windows guest, the packager signed both executables and the MSI with a test certificate and obtained three SHA-256 RFC 3161 timestamps. SignTool returned zero warnings and zero errors for all three files. The signed MSI installed and uninstalled in the guest, and both signed distributions passed Safe extraction. The unsigned delivery ZIP retained its original SHA-256. [SignTool log](../lab/distribution/results/2026-12-14/verification.log) · [Signed test file hashes](../lab/distribution/results/2026-12-14/result.json) · [Guest cleanup record](../lab/distribution/results/2026-12-14/status.json)

[Stage 8 test certificate, timestamps and SignTool log](../lab/signing/results/2026-12-04/README.md)
