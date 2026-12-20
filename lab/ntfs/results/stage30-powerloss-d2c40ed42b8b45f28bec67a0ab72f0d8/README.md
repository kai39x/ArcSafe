# Stage 30 — Hyper-V hard-power-off verification

Completed 20 December 2026 on an offline Windows Server 2025 (10.0.26100) Hyper-V guest, with a dedicated 8 GiB local NTFS data disk and an ordinary ArcSafeWorker account. The CLI was the exact stage 30 portable Release executable, SHA-256 `d17419eebee52a3b75e3659381543003c787886ac6b5fd5a5e62dcd16ef7e84d`. The official Windows base image and all three stage 30 portable delivery files matched their original SHA-256 after the run.

**64/64 cases passed**, 16 per codec. All 64 cold boot identities were distinct. The host independently verified the generated reference, original source, remaining source bytes and authorized zero ranges, copied journal and staged/published output before resuming. The final source and output SHA-256, final journal and actual allocation were verified again. Each final journal ended in Done. The 128 cold/final journal copies of successful cases were cross-checked against the reports.

The matrix reproduced the 14 multi-unit process-interruption points per format and two single-unit points (publication, final hole zeroing). It included mid-output, before/during/after journal writes, durable authorization, sparse marking, zeroing, source synchronization, first and second recorded streaming cuts, final publication and the final recorded release.

## Measured source allocation after reboot (bytes)

| Codec | Passed | First recorded release | Second recorded release, cumulative | Final recorded release, cumulative | Volume free delta at first cut since authorization |
| --- | ---: | ---: | ---: | ---: | ---: |
| GZ | 16/16 | 2,035,712 | 4,132,864 | 6,230,016 | 2,064,384 |
| XZ | 16/16 | 2,035,712 | 4,132,864 | 6,230,016 | 2,064,384 |
| ZST | 16/16 | 2,035,712 | 4,132,864 | 6,230,016 | 3,833,856 |
| BZ2 | 16/16 | 2,064,384 | 4,161,536 | 6,258,688 | 3,338,240 |

Source allocation was measured using NTFS FileStandardInfo.AllocationSize. The volume free-space delta also reflects changes in NTFS metadata across boot. All multi-unit fixtures retained their original logical EOF. The first durable staged output prefix was 2,131,968 bytes, the second 4,294,656 bytes and the final output 6,490,112 bytes.

| Verified decoded bytes | SHA-256 |
| ---: | --- |
| 2,131,968 | `eda7d1388fd91abf17fe17adbbb513d8c08060eb93ef6e8b88c154e8342eab63` |
| 4,294,656 | `e56f2d0c149ec327325f55dec834007bad0fb22332b7a8c7885e7af775a32a74` |
| 6,490,112 | `b2b896fb8a748fdec4bf034a0707bb2bf181efeb1d53f4d30fdad52b670b5989` |

The eight single-unit cases verified the complete 2,131,968-byte output before releasing any source allocation. The unsynchronized final hole rolled back at reboot. Resume then completed release of 2,068,480 bytes for GZ/XZ/ZST and 2,076,672 bytes for BZ2.

## Crash recovery observations

- All four interruptions after StreamHoleZeroed and before source synchronization retained the original authorized range at cold boot. All four interruptions after StreamHoleSynced retained zeroed ranges and released allocation. Recorded cuts survived cold boot.
- All 64 completed cold journals contained complete readable frames. The earlier process-kill matrix separately verified recovery from a 40-byte torn final frame.
- The first harness attempt verified the guest checkpoint but failed to copy the cold source because PowerShell Join-Path tried to resolve the guest R: drive on the host. The corrected helper uses System.IO.Path.Combine for guest paths, and the same case passed on a fresh generated fixture. The failed attempt and error are retained, and excluded from the 64 successful cases.
- The dedicated guest stopped after completion. The original image remained unchanged. Guest hard-power-off exercises virtualized storage on a powered host. Physical host/storage power loss, actual full-volume interruption, destructive GUI interruption and non-Windows runtime remain outside this matrix.

## Evidence

- [Per-boot SHA-256, checkpoint and allocation table](boot-hashes.csv)
- [Recorded cut measurements](recorded-cuts.csv)
- Per-case host reference, cold/final validation JSON and copied journals.
- [Evidence SHA-256 manifest](SHA256SUMS.txt)

Run the host verifier using:

```powershell
python lab/ntfs/stage30_power_evidence.py lab/ntfs/results/stage30-powerloss-d2c40ed42b8b45f28bec67a0ab72f0d8 target/stage30-delivery/ArcSafe-Windows-x64/arcsafe.exe --require-complete
```

Safe remains the factory default. The tested single-file Max-Space profile requires explicit opt-in and confirmation on eligible fixed local NTFS.
