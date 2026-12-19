# Stage 29 — compressed TAR Hyper-V hard-power-off verification

**PASS, 44/44 cold boots and resumes.** The tested portable Release CLI SHA-256 is `579a5390e30020b9fe19d963ad4edb038459c51d80128d3c3361abe8f4a9f981`.

The offline Windows Server 2025 guest (10.0.26100) was started from the verified Microsoft evaluation VHDX and used a disposable 8 GiB NTFS data VHDX with 4 KiB allocation units. Extraction and recovery ran as `ArcSafeWorker` with administrator membership false. Only this dedicated guest was forcibly powered off. Every case used a newly generated USTAR archive with three deterministic regular files. All four codecs used independent, checksummed compression units. The multi-unit archive contains three complete-entry restart groups, including a TAR member that spans two compression units. Each codec also used a single-unit archive. No personal archive was used.

| Profile | Multi-unit cases | Single-unit cases | Result |
| --- | ---: | ---: | --- |
| TAR.GZ | 10 | 1 | PASS |
| TAR.BZ2 | 10 | 1 | PASS |
| TAR.XZ | 10 | 1 | PASS |
| TAR.ZST | 10 | 1 | PASS |

The matrix interrupted stage writing, a partial journal write, publication, durable group authorization (`SolidReady`), marking sparse, zeroing the first aligned range, source synchronization, and each of the three recorded releases. The single-unit interruption occurred after its recorded whole-stream release. The host used `Stop-VM -TurnOff` and verified a distinct cold boot with the same data disk, partition and NTFS volume serial. Each cold status verified the version 17 journal and source/output fingerprints. Independently, the host compared the retained compressed byte ranges to the exact original fixture, checked committed holes and the authorized pending range, and verified SHA-256 of each published file and copied cold journal before resuming. Every final journal reached Done; every final file SHA-256 matched. The original archive's logical EOF was preserved in each case.

## Measured source allocation retained after reboot

Values are cumulative bytes reclaimed from the source's original NTFS `FileStandardInfo.AllocationSize`. The first three columns are the multi-unit layout; the last column is a separate single-unit layout that releases after all members are published.

| Format | First recorded release | Second recorded release | Third recorded release | Single-unit whole-stream release |
| --- | ---: | ---: | ---: | ---: |
| TAR.GZ | 2,035,712 | 3,084,288 | 4,132,864 | 6,230,016 |
| TAR.BZ2 | 2,064,384 | 3,112,960 | 4,161,536 | 6,254,592 |
| TAR.XZ | 2,035,712 | 3,084,288 | 4,132,864 | 6,230,016 |
| TAR.ZST | 2,035,712 | 3,084,288 | 4,132,864 | 6,230,016 |

The first logical hole was the 2,097,152-byte range beginning at source byte zero. The guest volume free-space gain from the first `SolidReady` authorization to cold boot after `SolidRecorded` exactly matched the physical source allocation reclaimed for every codec. The next two recorded ranges each returned 1,048,576 more bytes, and each survived reboot. Net free space measured from the beginning of extraction includes the newly allocated outputs and journal; it decreased by 102,400 bytes at the first recorded release for gzip, XZ and Zstandard and by 73,728 bytes for bzip2. The independent source-allocation measurement isolates the freed compressed data. Unaligned compressed edges remain allocated.

All four `SolidPartZeroed` power cuts before source synchronization rolled back their unrecorded zeroing. Marking the file sparse had increased source allocation by 61,440 bytes for gzip, XZ and Zstandard and 32,768 bytes for bzip2. The durable group authorization and published output survived, and resume safely repeated the release. In every `SolidSynced` case the zeroed range and actual allocation release survived cold boot. The `JournalMidWrite` cases recovered the previous complete journal without a surviving partial frame; the preceding local process-kill matrix separately exercised surviving torn frames.

## Reference output SHA-256

| File | SHA-256 |
| --- | --- |
| `first.bin` | `3bb96f26f673e1bce5c50db10447958659df36b98e98f583749f2ecea99c9913` |
| `second.bin` | `2409c14dbeef25e3b8964880fd1b7da116163b8c13c6a86f0ed6ba8e51a3dbb0` |
| `third.bin` | `a4a9dd9d9bea5a9c7066153b32e6bbc8852c7d848873a1cea296ff6266dbad41` |

The [boot-hashes.csv](boot-hashes.csv) index includes 44 boot times, cold/final journal SHA-256, retained source and published/final output SHA-256, verified checkpoints, authorized/committed ranges, source allocation at the interruption and after reboot, and the actual volume free-space deltas. Every report retains its generated reference manifest, independent cold and final validation JSON and both copied journals. All 88 journal copies have been checked. The [SHA256SUMS.txt](SHA256SUMS.txt) manifest covers the evidence files.

Safe remains the default. The compressed TAR profile remains experimental and explicitly selected with `--hole-punch` and Max-Space confirmation on fixed local NTFS. This matrix tests whole independently checksummed compression units at complete TAR entry boundaries; single streams release only after all output is published. Physical host/storage power loss, an actually full volume during compressed TAR extraction, destructive GUI guest power-off, and non-Windows runtime testing were not run. The dedicated guest was stopped after the matrix and its definition and data disks remain for inspection. The portable executable was unchanged.

## Reproduction

With the verified Microsoft evaluation image, the tested portable binary and Python `zstandard` installed, run from elevated Windows PowerShell:

```powershell
$run = [guid]::NewGuid().ToString('N')
.\lab\ntfs\stage29-privileged.ps1 -RunId $run
python lab/ntfs/stage29_power_evidence.py "lab/ntfs/results/stage29-powerloss-$run" target/stage29-delivery/ArcSafe-Windows-x64/arcsafe.exe --require-complete
```


The public evidence includes the reviewed summary, published hash/allocation tables where available, and the original SHA-256 manifest for the locally retained raw case reports and journals. Individual raw files are retained on the test machine.
