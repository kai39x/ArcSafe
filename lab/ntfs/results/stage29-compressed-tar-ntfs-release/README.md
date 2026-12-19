# Stage 29 — compressed TAR forward sparse release

**52/52 local Windows NTFS Release CLI cases passed.** The exact portable CLI SHA-256 is `579a5390e30020b9fe19d963ad4edb038459c51d80128d3c3361abe8f4a9f981`. All archives were generated for this test in temporary directories. No original or personal archive was used.

| Profile | Safe and source hash | Corrupt source and insufficient-headroom refusals | Max-Space process kill and resume |
| --- | --- | --- | ---: |
| `tar.gz` | PASS | PASS (2) | 10/10 |
| `tar.bz2` | PASS | PASS (2) | 10/10 |
| `tar.xz` | PASS | PASS (2) | 10/10 |
| `tar.zst` | PASS | PASS (2) | 10/10 |

Python generated USTAR archives and independently compressed their byte slices with gzip, bzip2, XZ and Zstandard. The multi-unit layout contains three complete-entry restart groups, including a file spanning two compression units. A separate single-unit archive is tested for whole-stream release. Each fixture contains three regular files with deterministic reference SHA-256 values. The corruption and reserved-free-space cases were refused before output creation, with unchanged source bytes. The first group began at physical source byte zero. In each of the 40 destructive cases the real Release process was killed at a controlled checkpoint and restarted from its journal.

The interruptions cover stage writing, a torn journal frame, publication, synchronized group authorization (`SolidReady`), setting the sparse attribute, zeroing the first range, source synchronization, first recorded release, second recorded release and the recorded release of a single-unit archive. The four torn journal cases retained 100 bytes of an incomplete last record and recovered successfully. Cold source bytes matched the original archive with only the verified authorized zero ranges changed. All 40 final journals reached `Done` and every output SHA-256 matched the generated reference. All four first-recorded-cut cases also refused a modified retained compressed byte and a modified published file before successful recovery, and restored the complete remaining groups into a ZIP with matching payload hashes. All 80 original cold/final journals are retained with their per-case records.

## Measured source allocation

The measurements below are bytes, queried from Windows `GetFileInformationByHandleEx(FileStandardInfo).AllocationSize`. The net volume free-space change is measured from `SolidReady` (output already published and journal authorization recorded) to the first `SolidRecorded` interruption. The source EOF was unchanged in every case.

| Format | Initial allocation (multi-unit) | After first release (allocation freed) | After second release, cumulative | Final allocation freed, multi-unit | Single-unit final release | Volume free-space gain at first release |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| gz | 6,492,160 | 2,035,712 | 3,084,288 | 4,132,864 | 6,230,016 | 2,035,712 |
| bz2 | 6,520,832 | 2,064,384 | 3,112,960 | 4,161,536 | 6,254,592 | 1,593,344 |
| xz | 6,492,160 | 2,035,712 | 3,084,288 | 4,132,864 | 6,230,016 | 2,068,480 |
| zst | 6,492,160 | 2,035,712 | 3,084,288 | 4,132,864 | 6,230,016 | 2,035,712 |

The first logical hole is 2,097,152 bytes for each layout. NTFS sparse conversion itself increased source allocation by 32,768 bytes for bzip2 and 61,440 for the other fixtures at the sparse-marked boundary. The physical allocation release therefore differs from the logical zeroed range. System volume free-space changes can also include other writers; per-file allocation measurements isolate the reclaimed source data. The multi-unit groups retain unaligned compressed edges; the single-unit layout combines all output before releasing its larger aligned prefix.

## GUI and workspace checks

The final Windows GUI SHA-256 is `9b9f0ab2be8bdea8b2c4f273fb29d78b80f847a7f7d3bf7d221c95d2a0a82747`. It opened in Safe by default. The experimental compressed TAR checkbox accepted a generated `tar.gz` Max-Space preflight and displayed the logical/physical space estimates and an unchecked destructive confirmation. Safe preflight and extraction were then completed for all three files. The original archive SHA-256 was unchanged and the GUI journal reached `Done`. GUI hashes and checkpoint (local evidence: `gui-safe.json`)

The locked workspace regression suite includes a compressed TAR integration test exercising all four codecs, directory entries, a TAR member crossing compression units, actual NTFS allocation, first group interruption/resume, restore, single-unit planning and checksum-disabled XZ/Zstandard refusals. Locked builds, Clippy and formatting checks were run. All 78 workspace tests passed. After the final CLI help-text edit, the CLI unit test passed again and the full Release lab matrix was rerun. Test output is retained in `workspace-tests.txt` and `cli-test.txt`.

These cases exercise process termination while NTFS remains mounted. Guest hard-power-off and physical host/storage power loss, an actually full test volume, destructive GUI interruption and non-Windows runtime tests of the new profile have not run. The experimental profile requires explicit selection and Max-Space confirmation; Safe is the default. One compression stream/frame needs the entire group output before release; arbitrary intra-stream restart state is outside this implementation.

## Reproduction

On Windows NTFS, with Python `zstandard` installed, run:

```powershell
python lab/ntfs/compressed_tar.py target/x86_64-pc-windows-msvc/release/arcsafe.exe lab/ntfs/results/stage29-retest
```

Summary (local evidence: `summary.json`) · [Per-interruption allocation and hashes](release-results.csv) · [Evidence SHA-256 manifest](SHA256SUMS.txt)


The public evidence includes the reviewed summary, published hash/allocation tables where available, and the original SHA-256 manifest for the locally retained raw case reports and journals. Individual raw files are retained on the test machine.
