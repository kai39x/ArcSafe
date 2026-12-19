# Stage 27 — Hyper-V hard-power-off verification

**PASS, 29/29 cold boots and resumes.**

Executed on an offline Windows Server 2025 guest (10.0.26100) using the verified Microsoft evaluation image and a disposable 8 GiB data VHDX formatted as NTFS with 4 KiB allocation units. The tested portable Release CLI SHA-256 is `ce634d9a4929e5abac907ff0fa41c9a193c1eaed6e4683644c9604a5259bc0c4`. The extraction account was ArcSafeWorker with administrator membership false. The host checked different boot identities and the same data disk, partition and volume serial after every forced power-off.

| Profile | Cases | Result |
| --- | ---: | --- |
| Split RAR5 Stored | 10 | PASS |
| Split RAR5 compressed | 10 | PASS |
| Stored RAR5 sparse release | 5 | PASS |
| Stored RAR5 fixed streaming, 130 MiB member | 3 | PASS |
| Stored RAR5 adaptive streaming, 130 MiB member | 1 | PASS |

## Actual allocation and free space after the first recorded release

Measurements use NTFS `FileStandardInfo.AllocationSize` on physical source files before extraction and after cold boot. Net free-space change also includes the new output, journal and NTFS metadata.

| Profile | Source allocation released after boot (bytes) | Net volume free-space change (bytes) | Final source allocation released (bytes) |
| --- | ---: | ---: | ---: |
| Split RAR5 Stored | 1,298,432 | −16,384 | 5,599,232 |
| Split RAR5 compressed | 1,302,528 | −12,288 | 5,607,424 |
| Stored RAR hole punching | 9,375,744 | −1,114,112 | 17,764,352 |
| Stored RAR `--stream=64` | 65,998,848 | −1,114,112 | 135,204,864 |
| Stored RAR `--adaptive` | 15,667,200 | −1,118,208 | 135,204,864 |

Second recorded cut, cumulative source allocation: 4,800,512 bytes for split Stored and 4,808,704 bytes for split compressed.

## Per-boot verification

[boot-hashes.csv](boot-hashes.csv) contains all 29 boot times, the cold and final journal SHA-256, source SHA-256 by part, published and final output SHA-256, staged prefix hashes, verified checkpoint, measured allocation at the interruption and cold boot, and actual volume free-space delta. Each report has corresponding cold and final journal copies and independent reference validation JSON. The final journal ended in `Done` in every case.

## Observations and limits

- The first harness attempt failed before any power-off because host-side PowerShell `Join-Path` tried to resolve the guest R: drive. The path handling was corrected and the same checkpoint passed as retry2. The failed attempt log is retained.
- Interruption before source synchronization could discard an unrecorded physical change. In the Stored RAR `HoleZeroed` and `StreamHoleZeroed` cases, cold source allocation was 61,440 bytes higher than the original, even though allocation had dropped before power-off. The retained data or authorized output still verified, and resume released the expected final allocation. Synchronized and recorded releases survived reboot.
- The split RAR fixtures used real WinRAR-generated RAR5 volumes distributed between two directories. The independent host check matched every retained part against the exact original prefix. Sparse fixtures were checked against original bytes and the authorized zero ranges before resume. All 58 cold and final journal hashes were independently checked.
- Physical host power loss, RAR4-specific guest power-offs, destructive GUI execution and non-Windows execution were not run. Safe remains the default. The explicitly selected stage-27 profiles retain confirmation and opt-in.
- The guest was stopped at the end. Its temporary disks and VM definition are retained for inspection. All tested archives were generated for the lab.

## Reproduction

With the existing verified official image, run from elevated Windows PowerShell:

```powershell
$run = [guid]::NewGuid().ToString('N')
.\lab\ntfs\stage27-privileged.ps1 -RunId $run
python lab/ntfs/stage27_power_evidence.py "lab/ntfs/results/stage27-powerloss-$run" target/stage27-delivery/ArcSafe-Windows-x64/arcsafe.exe --require-complete
```

Evidence files are covered by [SHA256SUMS.txt](SHA256SUMS.txt).


The public evidence includes the reviewed summary, published hash/allocation tables where available, and the original SHA-256 manifest for the locally retained raw case reports and journals. Individual raw files are retained on the test machine.
