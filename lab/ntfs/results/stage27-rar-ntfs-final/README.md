# Stage 27 — Advanced RAR verification

Executed on Windows x64, build 26200, local NTFS, using generated fixtures and the portable Release binaries. WinRAR 7.22 generated the RAR5 fixtures. The Rust `rars` fixture builder generated the RAR4/RAR5 unit-test sets. WinRAR is a lab fixture generator, independent of the application build and runtime dependencies. No elevated volume flush was used.

## Results

| Scenario | Result | Evidence |
| --- | --- | --- |
| RAR4 and RAR5 stored and compressed sets, start from a middle part in another folder, missing part, Safe resume, selective extraction and Max-Space resume after deleting a consumed volume | PASS | `experimental_rar_volumes_preserve_and_release_explicit_sets` in `crates/core/tests/volumes.rs` |
| RAR5 split Stored and compressed, Safe source preservation, list, verify, missing part, corruption refusal before journal creation and opt-in requirement | PASS | `split-stored-safe.json`, `split-compressed-safe.json` |
| RAR5 split Stored, process killed at nine critical points and the second recorded cut | 10/10 PASS | `split-stored-*.json` and matching cold/final journals |
| RAR5 split compressed, same fault matrix | 10/10 PASS | `split-compressed-*.json` and matching cold/final journals |
| Single-volume Stored RAR, sparse release after publishing | 5/5 PASS | `stored-hole-*.json` and journals |
| Single 130 MiB Stored RAR member, 64 MiB streaming checkpoints | 3/3 PASS | `stored-stream-*.json` and journals |
| Single 130 MiB Stored RAR member, adaptive streaming with 96 MiB usable headroom at setup | PASS | `stored-adaptive-StreamChunkRecorded-1.json` and journals |
| Single and split Solid RAR, Max-Space refusal and Safe output/source hashes | PASS | `solid-safe.json`, `solid-split-safe.json` |
| Windows portable GUI, Safe default, RAR picker across directories, experimental Max-Space preflight, Safe preflight and extraction | PASS | `gui-safe.json`, `gui-safe.final.journal` |
| Workspace build, tests, Clippy with warnings denied, formatting | PASS | 73 tests executed on Windows |
| Windows GUI destructive execution, RAR guest hard power-off, physical storage power loss, Linux and macOS execution | NOT RUN | No new guest power-loss or cross-platform run was performed. Destructive RAR changes remain experimental opt-in. |

The 29 process-kill cases used controlled checkpoints and actual process termination. The verified checkpoint reopened the journal, checked retained source ranges and checked all published files. Every resumed output matched its SHA-256 reference. The split cases independently compared each extant part to the original byte prefix and verified absent parts were a suffix. The journal mid-write cases retained torn records, and the complete corrupt-record cases refused further extraction without changing the remaining source. Restore produced valid ZIP files containing the intact retained members after the recorded cut.

## Actual NTFS allocation release

These are source allocation bytes measured by querying `FileStandardInfo.AllocationSize` after each killed process. The net free space of the entire volume also depends on the extracted files, journal, filesystem metadata and concurrent activity. Each case records its observed volume free-space delta independently.

| Fixture | First recorded release (bytes) | Second recorded cut, if applicable (cumulative bytes) | Final allocated release (bytes) |
| --- | ---: | ---: | ---: |
| Split RAR5 Stored, six volumes | 1,298,432 | 4,800,512 | 5,599,232 |
| Split RAR5 compressed, six volumes | 1,302,528 | 4,808,704 | 5,607,424 |
| Single Stored RAR, 9 + 10 MiB files, hole punching | 9,375,744 | — | 17,764,352 |
| Single Stored RAR, 130 MiB, `--stream=64` | 65,998,848 | — | 135,204,864 |
| Single Stored RAR, 130 MiB, `--adaptive` | 15,667,200 | — | 135,204,864 |

The split RAR fixtures contain a logical file spanning several volumes. The final source retains its first volume's main header. The sparse profiles preserve the original logical archive size. The GUI test selected a generated 1.2 MiB two-volume RAR with the second part in a different folder and verified both output files, both original parts, and its completed journal.

## Reproduction

```powershell
python lab/ntfs/rar_advanced.py target/x86_64-pc-windows-msvc/release/arcsafe.exe lab/ntfs/results/stage27-retest
```

The script creates its fixtures in a temporary directory and preserves only evidence. `summary.json` includes the tested CLI SHA-256 and all fault outcomes. `SHA256SUMS.txt` covers the evidence files. Power-off must be tested separately on disposable guest disks, since killing a process leaves NTFS mounted and storage powered.


The public evidence includes the reviewed summary, published hash/allocation tables where available, and the original SHA-256 manifest for the locally retained raw case reports and journals. Individual raw files are retained on the test machine.

[Local evidence hash manifest](SHA256SUMS.txt).
