# Windows release process

Build on Windows x64 with Rust, Python 3.12 or newer, and the WiX CLI. The CI workflow builds unsigned artifacts. Install WiX once in a project-local tool directory using a .NET SDK and the .NET 6 runtime.

```powershell
dotnet tool install wix --version 5.0.2 --tool-path target/wix
$env:RUSTFLAGS = '-C target-feature=+crt-static'
cargo build --locked --release --workspace --target x86_64-pc-windows-msvc
$bin = 'target/x86_64-pc-windows-msvc/release'
python .github/scripts/package_windows.py $bin target/windows-release --installer --wix target/wix/wix.exe
```

The MSI installs for the current user under `%LOCALAPPDATA%\Programs\ArcSafe` and adds ArcSafe to Start and the archive context menu without administrator permissions. Its version comes from the Cargo workspace. Uninstalling removes the installer's menu and preserves preferences, journals and any active portable integration. The portable ZIP includes both executables, licenses, the Windows guide and a checksum file for the executables. [Windows Installer contexts](https://learn.microsoft.com/en-us/windows/win32/msi/installation-context)

## Test packaging without signing or installing

Run `python .github/scripts/test_package_windows.py -v` from the repository root with Python 3.12 or newer. The tests use temporary inputs and simulate WiX and SignTool. They exercise portable and full packaging with and without `--sign`, compare the manifests with the final bytes and check that the input files stay intact. A simulated signing or verification error (exit 1) or warning (exit 2) must stop packaging without creating the requested output. A failed portable signing attempt also leaves an existing ZIP untouched. These tests require no certificate and provide no evidence of a real signature.

## Sign a release

Use the Windows SDK's SignTool and a trusted code-signing certificate with an accessible private key in `Cert:\CurrentUser\My`. Use your provider's RFC 3161 timestamp URL. The packager signs and verifies staging copies of the executables before building the MSI and ZIP. It signs and verifies the finished MSI, then generates SHA-256 checksums. An unavailable certificate, timestamp or valid signature fails the command before publishing the output directory.

```powershell
$thumbprint = Read-Host 'Code-signing certificate thumbprint'
$tsa = Read-Host 'RFC 3161 timestamp server URL'
python .github/scripts/package_windows.py $bin target/windows-release-signed --installer --wix target/wix/wix.exe --sign --certificate-thumbprint $thumbprint --timestamp-url $tsa
```

Add `--signtool` with the full path to SignTool if it is outside `PATH`. The script uses SHA-256 for the Authenticode and timestamp digests. The `/sha1` option selects the certificate by thumbprint. [Microsoft SignTool documentation](https://learn.microsoft.com/en-us/windows/win32/seccrypto/signtool)

## Verify the final files locally

For a full build, use a fresh destination. The inner `SHA256SUMS.txt` covers the two EXEs after any signing and verification, before ZIP creation and MSI assembly. The outer manifest covers the ZIP, both standalone EXEs and the finished MSI after any MSI signing and verification. A portable-only build has just the inner manifest. The ZIP container itself receives no Authenticode signature.

Run the following from the complete output directory. For downloads, authenticate the manifest first using [build provenance](#build-provenance) for the exact CI files or a separately trusted copy for a different build. Matching a checksum alone does not identify the publisher.

```powershell
$files = 'arcsafe.exe', 'arcsafe-gui.exe', 'ArcSafe-Windows-x64.msi', 'ArcSafe-Windows-x64.zip'
$lines = @(Get-Content -LiteralPath SHA256SUMS.txt -ErrorAction Stop)
if ($lines.Count -ne $files.Count) { throw 'Unexpected manifest length' }
foreach ($file in $files) {
    $hash = (Get-FileHash -LiteralPath $file -Algorithm SHA256 -ErrorAction Stop).Hash
    if ($lines -notcontains "$hash  $file") { throw "Checksum mismatch for $file" }
}
```

For an edition expected to carry Windows signatures, run the following with the Windows SDK from the same directory. Inspect the publisher, certificate chain and timestamp in the output for each file. Check the publisher against the expected release identity. Accept only exit code 0. With `/tw`, a missing timestamp triggers a warning. [SignTool verification and exit codes](https://learn.microsoft.com/en-us/windows/win32/seccrypto/signtool)

```powershell
$tool = (Get-Command signtool.exe -ErrorAction Stop).Source
foreach ($file in 'arcsafe.exe', 'arcsafe-gui.exe', 'ArcSafe-Windows-x64.msi') {
    & $tool verify /pa /tw /v $file
    if ($LASTEXITCODE -ne 0) { throw "Signature or timestamp check failed for $file" }
}
```

## Distribution checklist for an isolated Windows guest

Use a disposable Windows x64 guest with a snapshot and a standard test account. Record the build and hashes. Start with no ArcSafe MSI installed. Run the checks above before launching anything.

- [ ] **Portable ZIP**. Extract into a fresh folder. Compare both EXEs against the inner and outer hashes. Open the GUI with factory settings and confirm Safe. Extract a generated ZIP with the CLI and verify both the output and the unchanged source.
- [ ] **Automated install and removal**. From the repository root in the guest, run `python .github/scripts/windows_distribution_smoke.py target/windows-release` with the actual complete output directory. This command installs and removes the MSI. It checks portable and installed CLI extraction, EXE hashes, Explorer verbs and restoration of the prior menu. Use Python with assertions enabled.
- [ ] **Manual install**. In a fresh snapshot, record the Explorer menu. Install per user, check the default folder under `%LOCALAPPDATA%\Programs\ArcSafe`, both hashes, the Start shortcut and GUI Safe default with fresh settings. Verify Explorer opens the intended executable. Save test preferences and a journal.
- [ ] **Removal**. Uninstall, check both EXEs and the shortcut are gone, confirm the previous menu was restored and verify the saved preferences and journal are intact. Repeat with a pre-existing portable menu to check its preservation. Record results and restore the snapshot.

## Verify and publish

Use the tested source revision for the tag and the five verified files from the same output directory. Report GitHub build provenance and Windows Authenticode status separately. [GitHub attestations](https://docs.github.com/en/actions/concepts/security/artifact-attestations) link file digests to a build workflow and source revision. They do not establish a Windows publisher signature. Describe an EXE or MSI as Authenticode-signed only after checking that exact file. For a ZIP, describe the verified executables inside it.

## Troubleshooting update checks

If a custom development shell mixes PowerShell module versions, Windows PowerShell may be unable to load Get-FileHash. Installation then stops before the MSI can run. Launch ArcSafe from the Start menu or Explorer with the standard Windows environment. Alternatively, download the release manually and verify the provenance below.

## Build provenance

Push a version tag such as `vX.Y.Z` on the release commit after the version in `Cargo.toml` matches it. The `release-provenance` job waits for the Ubuntu, Windows and macOS matrix and the dependency audit. It checks the checksum manifest against the Windows files from the same CI run and records GitHub build attestations for the MSI, ZIP, both executables and checksum manifest. The CI run supplies the exact files under `ArcSafe-Windows-x64` and the Sigstore bundle under `ArcSafe-build-provenance`. [GitHub artifact attestations](https://docs.github.com/en/actions/how-tos/secure-your-work/use-artifact-attestations/use-artifact-attestations)

Use those exact files for the GitHub release. Changing a file, including Authenticode signing or rebuilding the package, changes the digest. Sign an edition before generating attestations for its final bytes. The current CI job attests the unsigned build from the Windows matrix. Publishing the release remains a maintainer step.

Verify a downloaded file with GitHub CLI. Set `$tag` to the published release tag and use the same command for the other files. With the GitHub bundle downloaded, add `--bundle <path>` to verify against that bundle.

```powershell
$tag = 'vX.Y.Z'
gh attestation verify .\ArcSafe-Windows-x64.zip --repo kai39x/ArcSafe `
  --signer-workflow kai39x/ArcSafe/.github/workflows/ci.yml --source-ref "refs/tags/$tag"
```

## PowerShell, WinGet and Scoop

- Run `.\install.ps1` from the repository on Windows x64 to download, verify and install the current stable MSI for your account. Use `-Version 1.0.0` to select that version, or `-WhatIf` to download and verify without launching Windows Installer.
- The [WinGet manifests](../packaging/winget/k/Kai39x/ArcSafe/1.0.0) install the MSI at user scope. For a new version, copy the manifest directory to the new version, update all `PackageVersion` fields, the MSI URL and `InstallerSha256`, and run `winget validate --manifest <directory>`. A submission to the WinGet community repository is a separate publication step. [Microsoft manifest documentation](https://learn.microsoft.com/en-us/windows/package-manager/package/manifest)
- The [Scoop manifest](../bucket/arcsafe.json) installs the x64 portable ZIP and adds a CLI shim and a GUI shortcut. Update its version, asset URL and SHA-256 with the release. Scoop's update definition reads the hash for the ZIP from `SHA256SUMS.txt`. [Scoop manifest documentation](https://github.com/ScoopInstaller/Scoop/wiki/App-Manifests)

## Verification

On 14 December 2026, Windows 11 launched both GUIs with Safe selected. The distribution smoke test matched the released SHA-256 digests against the portable and installed executables, ran Safe extraction, and removed the test installation. The Start shortcut was removed and the existing portable Explorer menu was preserved.

In an isolated Windows guest, the packager signed both executables and the MSI with a test certificate and obtained three SHA-256 RFC 3161 timestamps. SignTool returned zero warnings and zero errors for all three files. The signed MSI installed and uninstalled in the guest, and both signed distributions passed Safe extraction. The unsigned delivery ZIP retained its original SHA-256. [SignTool log](../lab/distribution/results/2026-12-14/verification.log) · [Signed test file hashes](../lab/distribution/results/2026-12-14/result.json) · [Guest cleanup record](../lab/distribution/results/2026-12-14/status.json)

[Stage 8 test certificate, timestamps and SignTool log](../lab/signing/results/2026-12-04/README.md)
