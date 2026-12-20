# Stage 31 — Hyper-V hard-power-off verification

Completed on 20 December 2026 using an offline Windows Server 2025 guest (10.0.26100), an ordinary ArcSafeWorker account, and a dedicated 8 GiB NTFS data disk with 4 KiB clusters. The host cut power using Hyper-V `Stop-VM -TurnOff` while the worker was blocked at the selected checkpoint. The same data disk was attached after each cold boot. The guest booted from a fresh differencing child of its configured OS baseline.

**60/60 cases passed**, 20 per profile. The exact portable Release CLI had SHA-256 `e2957e0dc63825d0e5c2ecdaa4b3662104412bc6ad22164873803a19d2af29d6`. The generated reference had two deterministic 2 MiB + 1 byte files per archive. AR was a contiguous short-name layout, ZIP used compression method 95 (XZ), and ZIP64 used actual ZIP64 local and central metadata around small payloads. The host checked the original source hashes, permitted retained prefix hashes, published output hashes, journal records, and verified checkpoint before resume and again at completion. All 60 successful cold boot identities were distinct; all 120 successful cold/final journal copies matched their SHA-256.

## Allocation measured after cold boot

| Profile | Cases | Initial source allocation | After first recorded cut | Cumulative release after first cut | Cumulative release after second cut | Free-volume delta since first publication |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| AR | 20/20 | 4,198,400 | 2,101,248 | 2,097,152 | 4,194,304 | 2,097,152 |
| ZIP/XZ | 20/20 | 4,198,400 | 2,101,248 | 2,097,152 | 4,198,400 | 2,097,152 |
| ZIP64/XZ | 20/20 | 4,198,400 | 2,101,248 | 2,097,152 | 4,198,400 | 2,097,152 |

All measurements are bytes. Source allocation uses NTFS FileStandardInfo.AllocationSize. The independent free-volume measurement compares the durable publication checkpoint immediately before release to the state after reboot. Across the entire operation through the first recorded cut, net volume free space was 12,288 bytes lower than at the start for each profile, accounting for the extracted output and filesystem/journal metadata. AR retains its eight-byte signature and one allocated cluster; the tested ZIP and ZIP64 sources end at zero bytes.

## SHA-256 after the first recorded cut

| Profile | Retained source SHA-256 |
| --- | --- |
| AR | `d99243b31cf9468ceb240e0f47c35cb48c2333ac91e138b1689ed5b4b57b2fb0` |
| ZIP/XZ | `c9b7bbb79b1f2786f506ca40e22676ee34adcfbcc2531b76c971cae961e6cd64` |
| ZIP64/XZ | `9362d9cb076095ae92465b5fa5a7c524d08bf46b3be5dad436f85dbdf3c55a02` |

The published `second.bin` SHA-256 was `b162d1639f4dcc05af00aee8b8a8c067fa03ad26572da7a5b032ce6aa04cb978` for all three profiles. After every completed resume, `first.bin` SHA-256 was `6efa8cf97f336e262c354614ff45a8733768132d8f596b1b5baedc10214cb8ed` and `second.bin` matched its published reference.

## Recovery observations

- Each profile tested StageWriting, Renamed, Published, BeforeTruncate, Truncated, BeforeAllocation, CutSynced and CutRecorded for both members, plus mid-write interruptions for the four publication/cut journal frames (2, 3, 5, 6).
- In all six Truncated and six BeforeAllocation cases, the unsynchronized cut rolled back to the preceding retained length at cold boot. All six CutSynced and six CutRecorded cases retained the released allocation. All 12 mid-journal-write interruptions recovered complete cold frames; there were zero residual torn bytes. The earlier process-kill matrix separately covered partially written frames that survived interruption.
- The first AR StageWriting attempt reached the cold boot and verified through the CLI, but the host validator assumed the optional `options` field was always serialized. The validator was corrected to interpret an omitted field as the existing default. Its parser was checked against the retained process-kill journals, and a fresh generated case passed. The original incomplete attempt and its cold journal are preserved and excluded from the 60 passes.
- The dedicated guest was stopped when the matrix completed. The official Windows base image and all three portable delivery files matched their original hashes after testing. No extraction engine or factory-default setting was modified. Safe is the default. Physical host/storage power loss, actual full-volume failure, GUI destructive power interruption and other operating systems were not tested in this run.

## Evidence

- [Per-boot SHA-256, journal checkpoint and allocation table](boot-hashes.csv)
- [Recorded cuts](recorded-cuts.csv)
- 60 successful reports, independent reference manifests, cold/final validation JSON and both journal copies per case.
- [Evidence SHA-256 manifest](SHA256SUMS.txt)

Run the host index verifier from the project root:

```powershell
python lab/ntfs/stage31_power_evidence.py lab/ntfs/results/stage31-powerloss-cd6486ca6f03434c8d2bc9094e2f02cb target/stage31-delivery/ArcSafe-Windows-x64/arcsafe.exe --require-complete
```
