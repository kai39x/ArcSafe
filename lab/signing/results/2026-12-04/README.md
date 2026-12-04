# Windows Authenticode signing test

On 4 December 2026, the ArcSafe Windows packager ran with `--sign` on temporary copies of the x64 Release CLI and GUI in an isolated Windows Server 2025 evaluation guest. The guest used a test signing certificate and a local RFC 3161 timestamp authority. The test certificates were trusted inside the guest.

SignTool signed both executables using `/fd SHA256 /tr <url> /td SHA256`. The timestamp authority received and independently verified two SHA-256 requests. A second verification of the executable copies from the finished test package used `signtool verify /pa /tw /v` and returned exit code 0 with zero warnings and zero errors for each executable. [Raw verification log](verification.log) · [Recorded results](result.json)

## SHA-256 over the complete files

| File | Original unsigned Release | Test-signed copy |
| --- | --- | --- |
| `arcsafe.exe` | `24d089c4e8bbdbf01fdb385ac608192439dbf0036170e4745030847bcdef9825` | `17caacd99ef7d4cc73d5e27d0e329f267219df88662d627732e0f9915f7c32fc` |
| `arcsafe-gui.exe` | `81f1be990ad99360b4959f828ae9969146b3f25dff9776018fdb34c497ca36db` | `e9ecb25299d77617566686551de5d9192138d665c88d9c30f0967c9796db8b95` |

The `Hash of file (sha256)` lines in SignTool's log show the Authenticode image digests. The table records the digests of the entire files, as used by the package manifest.

The unsigned portable ZIP had the same SHA-256 before and after the test, `2d3b4766073d2477e2427e4bc29bc7168ea391fb91fa111769ccd1721667da42`. The temporary signed copies and test keys were discarded with the guest disk. The lab also removed the guest and its private switch. [Package preservation and cleanup record](status.json) · [Evidence checksums](SHA256SUMS)
