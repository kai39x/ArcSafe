# ArcSafe verification report

[Release 1.0 performance, interruption and integrity results](docs/RESULTS-1.0.md) · [Changes since stage 32](docs/RELEASE-1.0.md)

Phases 23â€“26, verification and hardening only. 18 December 2026.

## Environment and method

- Windows NT 10.0.26200, local NTFS, x64 Release CLI built with the static CRT. Rust and Cargo 1.100.0, locked workspace dependencies. 7-Zip generated the real Solid LZMA2 fixtures.

- Release CLI SHA-256 `f5597d6fe2c333f933a2cf228e6ae91356074870c378bf4ad314da68f0e50850`. The test fixture archives were created specifically for this run. Temporary copies or freshly generated files were the only sources altered.

- Tests proceeded in order 23, 24, 25, 26. PASS means the code was executed and its assertions succeeded. Process termination leaves Windows and its storage powered. The lab observes actual NTFS allocation with `GetFileInformationByHandleEx(FileStandardInfo)` and volume free space with the OS. Peak measurements are sampled at operation boundaries. System-volume measurements can also reflect other processes.

- Fault tests use `status --verify-json` to validate the retained source, journal and durable staged/published data, then compare final SHA-256 against the generated reference. Actual partial journal frames were produced by killing the process after its record body was written and before its digest was written. The complete corrupt-frame test expects refusal and verifies the source/output were not changed by that refusal. A valid last authorization was preserved for torn-tail recovery.

- No Git metadata or applicable AGENTS.md was present in the opened project. This report is for the local workspace build. Safe remains the default and the newer destructive strategies require explicit opt-in and confirmation.

Raw evidence is under [lab/ntfs/results/2026-12-18-verification](lab/ntfs/results/2026-12-18-verification).

## Step 1 and 2 â€” bottom-up tests and fault injection

| Phase | Test | Result | Notes |

| --- | --- | --- | --- |

| 23 | Stored ZIP and ZIP64 sparse release on NTFS | PASS | 12 process-kill cases. First released range returned 5,181,440 bytes of physical source allocation in each format. Final hashes and retained ranges verified. [Evidence](lab/ntfs/results/2026-12-18-verification/phase23-baseline.json) |

| 23 | TAR sparse release, including a 128 MiB member | PASS | Six TAR baseline cases and a large TAR stopped after the synchronized hole. The large source allocation decreased from 134,225,920 to 1,114,112 bytes, releasing 133,111,808 bytes. Output SHA-256 matched. [Evidence](lab/ntfs/results/2026-12-18-verification/phase23-faults.json) |

| 23 | Journal publication and sync precede each hole | PASS | Verified process-level ordering at publication, before sparse marking, after the hole and before/after recording it. A complete synced authorization was required by recovery. Persistence after power loss needs a separate test. |

| 23 | Truncation fallback for unsupported sparse layout | PASS | Explicit sparse preflight refused a Bzip2 ZIP without modifying it. Existing adaptive selector chose Truncation. Killed after cut sync, verified and resumed. |

| 23 | Unsupported physical filesystem or failed sparse ioctl | NOT RUN | Local test volume is NTFS. No alternate isolated filesystem or controlled ioctl failure was available. Windows Max-Space on other filesystems is refused by policy. |

| 23 | Process kill during partial output, all distinct journal transition types, release and completion | PASS | 39 expanded fixture cases (one complete trace and 38 kills), plus the large TAR and fallback cases. Includes eight fixed-seed randomized boundary selections, seed 20261241. |

| 23 | Corrupt final journal digest / torn final release record | PASS | Complete corrupt digest refused without changing source or published files. The valid journal with a truncated trailing frame resumed and produced matching SHA-256. |

| 23 | Storage-full error after a committed release | PASS | Rust test injected `ErrorKind::StorageFull` during the next partial output write, then verified recovery and final bytes. The separate actual-volume exhaustion follow-up also passed. |

| 24 | Single-file ZIP Deflate streaming, 64 MiB target | PASS | First verified checkpoint at 67,121,373 decoded bytes. Source allocation released 64,970,752 bytes at first hole. Kill in next partial batch discarded uncommitted output and restarted from the saved checkpoint. |

| 24 | ZIP64 Deflate, 128 and 256 MiB targets | PASS | Verified checkpoints at 134,226,944 and 268,436,135 decoded bytes. Physical source releases of 131,039,232 and 263,159,808 bytes respectively. |

| 24 | Automatic 256 MiB choice, single 600 MiB real ZIP Deflate member | PASS | Process killed after first recorded checkpoint at 268,436,135 bytes. 263,192,576 bytes of physical archive allocation released. Final SHA-256 `c09d16d3b429783102752f12de963f38b15e580c1b8f7cddc3109a2962ea4e59`. [Evidence](lab/ntfs/results/2026-12-18-verification/phase24-auto-256.json) |

| 24 | Auto selection under constrained headroom | FAIL | Initial attempt on the shared system volume encountered an actual reserve shortfall before recording a release. No PASS claimed for this attempt. See investigation below. |

| 24 | Auto selection under constrained headroom, exact rerun | PASS | 167,772,160-byte member completed with 134,217,728 bytes allowed headroom. Ordinary truncation preflight refused the same budget. Automatic 128 MiB also verified on the ZIP64 fixture. [Evidence](lab/ntfs/results/2026-12-18-verification/phase24-baseline.json) |

| 24 | Stored and TAR streaming regressions | PASS | Both resumed at 67,108,864 bytes after release and final hashes matched. |

| 24 | Process kills, actual partial journal frames and partial output | PASS | 11 baseline kills, plus 52 expanded cases (one complete trace, 51 kills). Eight fixed-seed additional boundary selections, seed 20261242. [Evidence](lab/ntfs/results/2026-12-18-verification/phase24-faults.json) |

| 24 | Journal corruption/truncation and retained-source/stage tampering | PASS | Complete damaged digest and modified staged/source bytes refused. Valid torn final release record recovered. Final output SHA-256 matched. |

| 24 | Storage-full error during next streaming batch | PASS | Injected OS-style storage-full failure with a prior released checkpoint, then resumed and checked payload bytes. The separate actual-volume exhaustion follow-up also passed. |

| 25 | LZMA2 restart detection on real 7-Zip Solid archives | PASS | Three verified member-boundary intervals each started with control byte 225 (hex E1, complete dictionary reset). Unsupported-reset fixture produced one complete-block fallback. |

| 25 | Resume inside single and numbered split Solid blocks | PASS | 20 baseline kills across restart/fallback profiles. First recorded interval released 2,048,000 bytes on a single 7z and 1,974,272 on split 7z. The fallback released 8,339,456 and 8,093,696 bytes at its whole-block boundary. Final SHA-256 matched all three files. [Evidence](lab/ntfs/results/2026-12-18-verification/phase25-baseline.json) |

| 25 | Missing volume and tampered retained volume or published member | PASS | Refused resume before additional release. Restored the generated fixture bytes and resumed successfully. |

| 25 | Process kills at output publication, journal transitions and multi-volume release | PASS | 44 expanded split Solid cases (one complete trace and 43 kills), including eight fixed-seed selections, seed 20261243. [Evidence](lab/ntfs/results/2026-12-18-verification/phase25-faults.json) |

| 25 | Corrupt and torn journal records | PASS | Complete invalid digest refused without further modification. Partial final release record recovered and all member SHA-256 matched. |

| 25 | Storage-full error after first Solid interval | PASS | Injected during partial write of next member, then verified journal/source/output and resumed. The separate actual-volume exhaustion follow-up also passed. |

| 26 | Adaptive strategy, 96 MiB Stored ZIP and six numbered parts | PASS | Hole Punching selected for the single ZIP (109,080,576 vs 31,492,096 bytes required). Truncation selected for split ZIP (29,404,540 vs 50,388,348 bytes Safe peak). First cut physically released 20,983,808 bytes. |

| 26 | Adaptive dynamic batch resizing | PASS | Actual batches of 16, 64 and 16 MiB. Physical source allocation decreased by 99,553,280 bytes overall. Volume free space increased 15,667,200 bytes at first release in this run. |

| 26 | Safe wait before starting, actual generated pressure file | PASS | Reserve-adjusted wait observed, removing the file increased volume free space by 100,663,296 bytes. Source SHA-256 preserved, output matched. |

| 26 | Max-Space wait after first cut, actual generated pressure file | PASS | Removing 197,124,096 bytes of real temporary allocation enabled automatic reopen of the journal and completion. [Evidence for these five baseline cases](lab/ntfs/results/2026-12-18-verification/phase26-baseline.json) |

| 26 | Tight 48 MiB estimate experiment, initial attempt | FAIL | The shared volume fell below the reserve-adjusted requirement between planning and execution. Extraction refused before journal creation. The exact constrained case passed on a later attempt. |

| 26 | Sampling actual allocation while a split part is locked for deletion, initial attempt | FAIL | The verifier's ordinary Python read handle could not coexist with the source's DELETE-access handle. The measurement code was corrected without changing the acceptance criteria. |

| 26 | Runtime waiting, repeat-run timeout | FAIL | The repeated baseline harness reached its 120-second timeout during this case. A separate unchanged retry passed. This initial timeout was not attributed to a proven product defect. [Retry evidence](lab/ntfs/results/2026-12-18-verification/phase26-runtime-retry.json) |

| 26 | Minimum-space calculation against actual NTFS usage, corrected measurement and complete rerun | PASS | With 48 MiB headroom, sparse estimate 31,492,096 bytes, observed peak file allocation increase 19,857,408 bytes and sampled volume-use increase 19,861,504 bytes. Split truncation estimate 29,404,612 bytes, observed peak file allocation increase 20,979,712 bytes. Final hashes matched in both. [Evidence](lab/ntfs/results/2026-12-18-verification/phase26-space.json) |

| 26 | Adaptive group partial-output, all distinct record types, partial journal and every release boundary | PASS | 52 expanded cases (one complete trace, 51 kills). Eight fixed-seed additional boundary selections, seed 20261244. This matrix was rerun after the measurement-handle fix. [Evidence](lab/ntfs/results/2026-12-18-verification/phase26-faults.json) |

| 26 | Complete corrupt journal digest and truncated final release record | PASS | Complete damaged frame refused without source/output changes. Torn-tail recovery finished with correct SHA-256. |

| 26 | OS-style storage-full error after adaptive release, automatic wait and reopen | PASS | Injected StorageFull during the next streamed batch. Observer saw the waiting event, the same journal was reopened and final bytes matched. |

| 23â€“26 | Actual NTFS volume exhaustion | PASS | Follow-up elevated run on a newly created 1.5 GiB disposable NTFS VHDX. All four cases reached zero available bytes and an OS ENOSPC error, then resumed and matched SHA-256. See the follow-up results below. |

| 23â€“26 | Guest power-off/reboot persistence at selected critical authorization and release boundaries | PASS | Follow-up Hyper-V matrix completed 28/28 forced power-offs, seven per phase, with the ordinary guest worker token and a separate NTFS data VHDX. Every cold journal and retained source/output verified and all final SHA-256 matched. |

| 23â€“26 | Physical host storage power interruption | NOT RUN | The host remained powered during Hyper-V hard power-offs. No physical-drive or host power outage was attempted. |

## Step 3 â€” integration gate

| Phase | Test | Result | Notes |

| --- | --- | --- | --- |

| 24 + 26 | Real Deflate ZIP + adaptive grouped release + kill | PASS | Five microcheckpoints authorized together, with a verified 83,943,249-byte staging prefix. First partial hole released 14,667,776 bytes of source allocation. Resumed using the authorized group and matched SHA-256 `c500d7cfab6916c8de2077a63f6ad54bf082c1582fb35eadeae9e9824033ed71`. |

| 25 + 26 | Split Solid 7z + adaptive selection + low space + process kill + resume | PASS | Hole Punching selected. Killed while waiting after the first committed interval, with 1,974,272 bytes of source allocation released. Removing temporary pressure increased available space by 195,952,640 bytes. The surviving journal verified one completed interval and the next packed offset of 3,193,981. All final member SHA-256 matched and the journal was done. |

| 23â€“26 | Fixed-seed randomized checkpoint interruption | PASS | 32 additional selections across the four generated phase fixtures. Seeds 20261241â€“20261244. Randomized selections address reproducible boundary/occurrence combinations. Arbitrary timing inside kernel syscalls remains outside this run. |

| 23â€“26 | Formatting, locked Clippy and Windows workspace build | PASS | `cargo fmt --all --check`, `cargo clippy --locked --workspace --all-targets -- -D warnings`, `cargo build --locked --workspace` and static-CRT Release build completed. |

| 23â€“26 | Full locked workspace tests | PASS | 72 tests passed, zero failed, zero ignored. Includes the four new phase-specific StorageFull injection tests. [Workspace log](lab/ntfs/results/2026-12-18-verification/workspace-tests.log) |

| 23â€“26 | Windows Release CLI regression smoke | PASS | Single and split ZIP/ZIP64, disk-style ZIP volumes, TAR, Safe source preservation, Max-Space confirmation and refusal, checksum verification, keep-free and resume passed. [Smoke log](lab/ntfs/results/2026-12-18-verification/windows-smoke.log) |

| 23â€“26 | Interactive GUI and non-Windows runtime | NOT RUN | This run exercised the Windows Release CLI and workspace code. Linux, macOS and interactive GUI execution were outside the current environment and matrix. |

[Combined scenario evidence](lab/ntfs/results/2026-12-18-verification/integration.json).

The recorded phase matrices contain 237 process-termination scenarios, counting the two extra Phase 23 format cases and the Phase 24 automatic 256 MiB case, plus two combined integration kills. The 32 random selections are included in those phase totals. Additional diagnostic/retry attempts are documented separately.

## Investigation of the initial Phase 24 shortfall

The exact first run reported 159,687,184,384 available bytes against 159,687,344,128 required bytes after creation of the journal. There was no recorded release in its progress log. The shared volume's actual free space fell below the configured floor despite preflight succeeding. The origin of that competing allocation was not isolated.

I reran the same generated 160 MiB Deflate scenario with a read-only monitor of the staging EOF, NTFS allocation and actual free space. It collected 10,095 samples. The maximum observed staging allocation beyond its EOF was 521,872 bytes, and the lowest observed free space above the reserve was 35,405,824 bytes. This diagnostic extraction completed. The unchanged full Phase 24 baseline and expanded matrix were then rerun successfully from the beginning. No reserve value or acceptance assertion was weakened. An isolated-volume run is still necessary to exclude shared-volume interference.

The Phase 26 constrained preflight initially had 155,418,525,696 bytes available against a reserve-adjusted estimate of 155,471,906,816 bytes. This refusal is consistent with another change in available space on the shared volume. It was recorded as a failed attempt and the original headroom remained 48 MiB on retry.

## Bugs found and fixed

- The verification interface had no deterministic stop during the actual partial write of a journal record or an ordinary staged output. Expanded the existing checkpoint protocol to stop before the record write, after its body and before its digest, before synchronization, after synchronization, and during partial output. This is verification instrumentation. Existing journal versions and extraction options are preserved.

- The Phase 23 fallback fixture originally reused the generated reference ZIP's filename. The independent fixture now has its own directory, and all Phase 23 tests were rerun.

- Peak-allocation sampling initially attempted a conventional Python read handle against a split part held by ArcSafe with DELETE access. The metadata observer now opens with FILE_READ_ATTRIBUTES and compatible read/write/delete sharing, then queries actual allocation via FileStandardInfo. This kept the original application's protective locks in place. Both constrained-space cases and the Phase 26 fault matrix passed after the fix. [Microsoft CreateFileW documentation](https://learn.microsoft.com/en-us/windows/desktop/api/fileapi/nf-fileapi-createfilew)

## Bugs found and not fixed

No reproducible production data-loss or incorrect-resume defect was established by the completed local cases. The transient shared-volume capacity refusals and one runtime wait harness timeout remain documented failed attempts. Their specific competing host activity or timeout cause was not conclusively isolated. The unchanged retries passed. Do not treat those retries as evidence of isolation or of actual disk exhaustion.

## Remaining risks

- Max-Space permanently releases original archive bytes. Recovery after release depends on the surviving source ranges, the authorized journal and verified staged or published output. A completely corrupted journal fails closed. Torn trailing completion records are recoverable when the prior authorization survives. Loss of the only valid authorization or staged output after a hole can make recovery impossible.

- Process kills exercise user-mode interruption while Windows and storage remain powered. The follow-up also exercised 28 guest hard power-offs and cold-boot recovery on the same NTFS data disk. A physical host storage power interruption remains outside the measured result.

- Allocation estimates depend on the filesystem and workload. The minimum measured in the constrained test is a conservative working-space estimate for that fixture. With more free space the adaptive engine can deliberately choose a larger batch and a higher temporary peak.

- Actual disk exhaustion and guest power-off were completed in the follow-up laboratory. Other filesystem and external-volume behavior and interactive GUI testing remain outside this matrix.

## How to reproduce the storage and VM tests

Run the following from an elevated Windows PowerShell on a host with Hyper-V. Only run against the dedicated disposable test disk/guest. The scripts generate their own fixtures.

Actual NTFS disk exhaustion on a fresh VHDX (the script creates, checks and mounts its own 1.5 GiB disposable disk, then dismounts it):

```powershell

.\lab\ntfs\verification-full-volume.ps1 `

  -CliPath .\target\x86_64-pc-windows-msvc\release\arcsafe.exe `

  -ReportPath .\target\verification-disk-full.json

```

For a real guest power-off case, use a prepared disposable `ArcSafe-*` VM with an independent NTFS data disk mounted as `R:` and labelled `ArcSafeLab`. Supply guest credentials that can use PowerShell Direct and write to the test tree. Never use the official base image as a writable OS disk. The script verifies the selected VM identity, checks the generated source hashes, waits at an actual checkpoint, turns the guest off, starts it, verifies surviving source/output hashes and journal before resume, and then checks final file hashes. The generated guest case directory is retained for evidence.

```powershell

$credential = Get-Credential

.\lab\ntfs\verification-powerloss.ps1 `

  -VMName 'ArcSafe-Verification' -GuestCredential $credential `

  -Phase 23 -Boundary HoleZeroed -Occurrence 1 `

  -CliPath .\target\x86_64-pc-windows-msvc\release\arcsafe.exe `

  -ReportPath .\target\verification-vm-phase23-holezeroed.json `

  -ConfirmLabPowerOff

```

Repeat with the phase and boundary combinations recorded in each phase fault report, including consecutive journal-write occurrences, `StreamBatchWriting`/ `StreamHoleZeroed` for phases 24 and 26 and `SolidPartZeroed` for phase 25. Use a distinct report name for each case. VM power-off validates guest crash recovery while the physical host drive remains powered.

The follow-up ran the privileged volume script and the VM matrix using the ordinary ArcSafeWorker guest account. The standalone power-loss script is also the per-case runner used by the matrix.

## Follow-up privileged storage and guest verification

The elevated Windows run used the same Release CLI SHA-256 as the earlier process matrix. It created a separate dynamic VHDX, verified the disk identity before formatting, mounted only that disk and generated temporary fixture copies. The host test ran elevated. No original archive or host system volume was filled. The VHDX was dismounted after completion.

| Phase | Test | Result | Notes |

| --- | --- | --- | --- |

| 23 | Actual disk full after first sparse release | PASS | Zero bytes free and OS error 28. Removed 1,558,704,128 bytes of temporary allocation. Verified the remaining source and journal, resumed and matched both files. |

| 24 | Actual disk full during later Deflate batch | PASS | Zero bytes free and OS error 28. Available space after removing pressure 1,489,707,008 bytes. Verified and resumed the durable prefix, final SHA-256 matched. |

| 25 | Actual disk full after first split Solid interval | PASS | Zero bytes free and OS error 28. Available space after removing pressure 1,563,721,728 bytes. Verified the parts and journal, resumed and matched all three files. |

| 26 | Actual disk full during adaptive batch, automatic wait | PASS | Zero bytes free and OS error 28. Available space after removing pressure 1,474,293,760 bytes. The waiting job recovered automatically and matched the final SHA-256. |

[Actual disk-full evidence](lab/ntfs/results/verification-physical-eac95a4aed754ca4a20f51993b252c91/disk-full-1.json). Each case records SHA-256 of the generated source/output and final journal. The earlier NOT RUN status for real volume exhaustion is superseded.

The first guest run used an ordinary ArcSafeWorker account on Windows Server 2025 (10.0.26100). It completed the first power-off case and stopped on the second case while parsing the test harness's guest-side reference.

| Phase | Test | Result | Notes |

| --- | --- | --- | --- |

| 23 | Power cut during the second journal frame body (first attempt) | PASS | Cold-boot and final journals copied and hashed. Verified source and output before resume. [Evidence](lab/ntfs/results/verification-physical-eac95a4aed754ca4a20f51993b252c91/phase23-JournalMidWrite-2.json) |

| 23 | Power cut after synchronization of Published record (first attempt) | FAIL | The harness could not parse its copied reference manifest after reboot. Inspection of a read-only VHDX copy showed that the file retained its 445-byte length but contained 445 zero bytes. The ArcSafe journal had complete Staged and Published frames and `status --verify-json` returned exit 0. Original archive and published SHA-256 matched the host reference. [Read-only diagnostic](lab/ntfs/results/verification-physical-eac95a4aed754ca4a20f51993b252c91/diagnostic-213391c5eaf4462ba5949a28c7860e40.json) |

The root cause was a test-harness reference copied with no explicit flush. The corrected harness flushes the copied inputs and supplies the original expected hashes from the host reference file for each cold-boot and final check. It also records the guest reference SHA-256 after reboot. The failed attempt is retained. The complete rerun repeated all four actual disk-full cases successfully and completed all 28 guest power-off cases. All 28 copied guest reference files also matched their host SHA-256 after reboot.

### Completed guest matrix

The follow-up used Windows Server 2025 (10.0.26100) in a newly created, offline Hyper-V guest. ArcSafe ran as the ordinary ArcSafeWorker account with administrator membership false. The guest had a dedicated 8 GiB NTFS data VHDX. Each forced power-off used the same data disk and a cold boot from a fresh disposable OS child. Boot times, disk and partition identity, cold source and published/staged SHA-256, the synchronized journal and final hashes were verified for every case.

| Phase | Fixture | Actual full volume | Forced power-off | Verified recovery evidence |

| --- | --- | --- | --- | --- |

| 23 | Unencrypted Stored ZIP, two files | PASS | 7/7 PASS | Published authorization, interrupted journal update, before/after hole, mid-output, and second recorded hole. After the second recorded hole, the journal retained 15,667,200 bytes of measured source allocation release. |

| 24 | Single 82 MiB ZIP Deflate member | PASS | 7/7 PASS | Verified prefix after authorization and later partial batch, with 67,121,373 decoded bytes and 64,958,464 bytes of recorded source allocation released at the first committed checkpoint. Final payload SHA-256 matched. |

| 25 | Real Solid 7z split into five numbered volumes | PASS | 7/7 PASS | Verified partial volume release and pending Solid authorization across cold boot. At the second recorded interval the journal retained 4,009,984 bytes of measured allocation release. All three final files matched. |

| 26 | 96 MiB Stored ZIP, adaptive grouped streaming | PASS | 7/7 PASS | Group authorization for five microcheckpoints survived with an 83,886,080-byte staged prefix, including a cut during the third hole. First recorded group retained 82,776,064 bytes of measured source allocation release. Automatic disk-full waiting separately passed to completion. |

Every case was counted after the final journal reached Done and final SHA-256 matched the generated reference. The host validator independently compared 56 copied journal SHA-256 values against the per-case reports, checked boot identity and authorization state, verified that the source fingerprint was unchanged before each first release, and generated the per-boot CSV. In this guest matrix every cold journal had complete readable frames, including the cases that stopped during the frame body. The process-kill matrix separately demonstrated recovery from physically partial trailing journal frames.

- [Per-boot SHA-256 and checkpoint evidence (28 rows)](lab/ntfs/results/verification-physical-b50fcbcfa7434cce885dc32b79e9e7e4/boot-hashes.csv)

- [Complete rerun disk-full evidence](lab/ntfs/results/verification-physical-b50fcbcfa7434cce885dc32b79e9e7e4/disk-full-1.json)

- [Guest matrix progress, 28 of 28](lab/ntfs/results/verification-physical-b50fcbcfa7434cce885dc32b79e9e7e4/vm-progress.json)

- [All per-case JSON reports, cold/final journals and SHA-256 manifest](lab/ntfs/results/verification-physical-b50fcbcfa7434cce885dc32b79e9e7e4/)

The test guest was stopped after the last case. The original Microsoft evaluation VHDX remained unchanged, verified by its downloaded SHA-256 `2d175924c8e647969a82e36f931b22397108bd94a030e0e947b7e66e47e0be9a` and length 11,686,379,520 bytes. The generated data disks and evidence remain available for inspection.

## Final verdict

**YES â€” the requested verification gates for the tested Windows NTFS profiles passed.**

The 72 workspace tests, 239 recorded process termination cases, four actual NTFS disk-full cases and 28 guest power-off cases passed on the verified Windows Release binary after documented test-harness corrections. The guest power-off result applies to the tested fixtures and critical boundaries, while physical host power interruption, other filesystems, and interactive GUI testing remain outside this verification. Safe remains the default and experimental profile selection remains explicit. The follow-up changed only verification tooling and evidence.

Phase 27 was not started.

## Stage 27 â€” Advanced RAR guest power-loss follow-up

**PASS: 29/29 forced guest power-offs and resumes.** This verification used the stage 27 portable Release CLI, SHA-256 `ce634d9a4929e5abac907ff0fa41c9a193c1eaed6e4683644c9604a5259bc0c4`, in a disposable offline Windows Server 2025 Hyper-V guest (10.0.26100). The data disk was an 8 GiB NTFS VHDX with 4 KiB allocation units. All extraction ran using the ordinary ArcSafeWorker account. The host independently checked a distinct boot identity and unchanged data disk identity on every reboot.

| Phase | Test | Result | Notes |

| --- | --- | --- | --- |

| 27 | Split RAR5 Stored, distributed parts, interruption at stage/journal/publication/truncation/synchronization/deletion and second recorded cut | 10/10 PASS | Actual allocation released after first recorded cut 1,298,432 bytes; after second 4,800,512 bytes cumulative. |

| 27 | Split RAR5 compressed, same matrix | 10/10 PASS | Actual allocation released after first recorded cut 1,302,528 bytes; after second 4,808,704 bytes cumulative. |

| 27 | Single-volume RAR5 Stored hole punching | 5/5 PASS | 9,375,744 bytes of allocation release survived the first recorded hole and reboot. |

| 27 | Single 130 MiB RAR5 Stored member, 64 MiB streaming | 3/3 PASS | 65,998,848 bytes of allocation release survived the first recorded streamed checkpoint and reboot. |

| 27 | Single 130 MiB RAR5 Stored member, adaptive streaming | 1/1 PASS | 15,667,200 bytes of allocation release survived the first recorded adaptive checkpoint and reboot. |

| 27 | RAR4-specific guest power-off, physical host/storage power loss, destructive GUI and non-Windows execution | NOT RUN | Verified layouts use RAR5 and the Release CLI. |

For each cold boot, the retained source SHA-256, published SHA-256, staged prefix, journal SHA-256 and actual allocation were checked before resuming. The independent host comparison verified each extant split part against the original byte prefix and each sparse source against original and authorized zero ranges. Every final SHA-256 matched the generated reference and every final journal reached Done. All 58 cold/final copied journals were checked.

The first setup attempt stopped before power-off because the host tried to resolve the guest's R: drive via Join-Path. The test harness was corrected and the checkpoint passed on retry. No extraction-engine modification was required. In the unsynchronized HoleZeroed and StreamHoleZeroed cases, allocation release did not survive the power cut, while the synchronized and recorded releases survived. Recovery completed with the expected data and actual allocation reclaimed.

**Safe remains the default.** The phase 27 profiles remain explicitly selected and require confirmation; the results establish recovery for the tested RAR5 layouts. The guest was stopped after the matrix. Its temporary disks are retained for inspection. No original archive was used.

[Detailed report](lab/ntfs/results/stage27-powerloss-bb7abe94a15a47089958f1326a12fed8/README.md) Â· [Every boot's SHA-256 and measured allocation](lab/ntfs/results/stage27-powerloss-bb7abe94a15a47089958f1326a12fed8/boot-hashes.csv)

## Stage 28 â€” encrypted archives (local Windows NTFS)

| Phase | Test | Result | Notes |

| --- | --- | --- | --- |

| 28 | Safe encrypted ZIP AES / ZipCrypto, 7z AES and RAR5 including split and encrypted headers | PASS | 10/10 generated Release CLI cases; source and output SHA-256 verified. |

| 28 | AES ZIP64 authentication-tag corruption, AES PKWARE split ZIP/ZIP64, encrypted RAR4/RAR5 headers and volume sets | PASS | Generated workspace tests; wrong authentication prevents release, Safe preserves all source bytes. |

| 28 | Experimental ZIP AES Max-Space Stored and Deflate, single and numbered split, process kill and resume | PASS | 22/22 cases, 3,211,264 bytes of source allocation released at the first recorded cut for each profile; all final output hashes and journals verified. |

| 28 | Windows GUI encrypted-header 7z Safe preflight and extraction | PASS | Password masked, two matching files, unchanged archive and verified final journal. |

| 28 | Windows Credential Manager save / retrieve / verify / remove | PASS | Synthetic credential, subsequent retrieval rejected. |

| 28 | Locked workspace suite / build, Release build, Clippy, fmt | PASS | 77 tests; portable executable hashes matched the Release evidence. |

| 28 | Guest power-off in the local process-test run, real disk-full experiment, GUI interruption and Linux/macOS execution | NOT RUN | Guest power-off was exercised in the follow-up below. |

Safe is the default. Other encrypted formats remain limited to Safe. The AES Stored/Deflate ZIP Max-Space profile remains experimental and explicitly selected on local NTFS, including confirmation before modification. [Full results, hashes, journals and reproduction script](lab/ntfs/results/stage28-encrypted-ntfs/README.md)

## Stage 28 follow-up â€” encrypted ZIP AES guest power-off

| Phase | Test | Result | Notes |

| --- | --- | --- | --- |

| 28 | Single-volume ZIP AES | 9/9 PASS | All three recorded cuts, mid-stage/journal, publication and both sides of truncation/sync. |

| 28 | Single-volume ZIP64 AES | 9/9 PASS | Explicit ZIP64 framing, matching output and retained prefix. |

| 28 | Numbered split ZIP AES | 11/11 PASS | Starting from part 002, including split-part truncation, synchronization and deletion. |

| 28 | Numbered split ZIP64 AES | 11/11 PASS | Same matrix and all three recorded cuts. |

| 28 | Wrong-password resume while encrypted member remains | 36/36 PASS | Exit 5; no change to retained source or published files. |

| 28 | Actual disk-full interruption with AES, physical host/storage power loss, GUI interruption, non-Windows runtime | NOT RUN | The matrix used the portable Release CLI in a Windows Server 2025 Hyper-V guest. |

The ordinary ArcSafeWorker account passed all 40 forced guest power-offs and resumes. Each profile released 3,100,672 bytes of NTFS source allocation at the first recorded cut, 4,403,200 bytes cumulatively at the second and 5,603,328 bytes at the third. The initial allocation was 5,603,328 bytes. After the first recorded cut, net volume free space changed by âˆ’8,192 bytes for each single-file layout and âˆ’16,384 bytes for each numbered split layout because the output and journal also occupied space. The host independently verified the exact retained encrypted byte prefixes, published files, final output SHA-256, and 80 copied journals. All final journals reached Done; unrecorded truncation and partial journal writes could roll back on reboot, and recovery completed correctly. The guest was stopped after the tests. Safe remains the default and ZIP AES Max-Space remains explicitly selected and confirmed.

[Full evidence and reproduction](lab/ntfs/results/stage28-powerloss-34b356f252064dad901427833efcebe1/README.md) Â· [Per-boot hashes and NTFS allocation](lab/ntfs/results/stage28-powerloss-34b356f252064dad901427833efcebe1/boot-hashes.csv)

## Stage 29 â€” compressed TAR local NTFS verification

| Phase | Test | Result | Notes |

| --- | --- | --- | --- |

| 29 | Safe `tar.gz`, `tar.bz2`, `tar.xz`, `tar.zst` | 4/4 PASS | Source SHA-256 preserved; all three outputs matched per format. |

| 29 | Refusal with corrupt compressed source or insufficient configured headroom | 8/8 PASS | No source modification or output creation. |

| 29 | Experimental Max-Space process termination and resume | 40/40 PASS | Four codecs, ten interruptions per codec including a torn journal, first and second releases, and single-stream fallback. |

| 29 | Modified retained source and published output after first release | 8/8 PASS within the matrix | Recovery refused both modifications; after restoration complete retained groups restored to a standard ZIP and resumed. |

| 29 | Interactive GUI Safe default, Max-Space preflight and Safe extraction | PASS | All three output SHA-256 values matched and original archive preserved. |

| 29 | Locked workspace regression, Release build, Clippy and fmt | PASS | 78 workspace tests; the final CLI unit test and 52-case Release matrix were repeated after the help text update. |

| 29 | Guest power-off, actual full-volume experiment, physical storage power loss, destructive GUI interruption and non-Windows runtime in the local matrix | NOT RUN | Guest power-off was exercised in the follow-up below. |

First recorded physical source allocation returned 2,035,712 bytes for gzip, XZ and Zstandard, and 2,064,384 bytes for bzip2. The first logical hole started at byte zero and covered 2,097,152 bytes. The full suite verified all 80 copied journals and source ranges, plus final file SHA-256. Single-stream archives only released once all members in that stream were published. Stage 29 remains experimental, explicit opt-in and subject to confirmation, with Safe as default. [Evidence and reproduction](lab/ntfs/results/stage29-compressed-tar-ntfs-release/README.md)

## Stage 29 follow-up â€” compressed TAR guest hard-power-off

| Phase | Test | Result | Notes |

| --- | --- | --- | --- |

| 29 | TAR.GZ, multi-unit and single-unit | 11/11 PASS | First, second and third recorded multi-unit releases survived cold boot with 2,035,712, 3,084,288 and 4,132,864 cumulative bytes. |

| 29 | TAR.BZ2, multi-unit and single-unit | 11/11 PASS | Corresponding values 2,064,384, 3,112,960 and 4,161,536 bytes. |

| 29 | TAR.XZ, multi-unit and single-unit | 11/11 PASS | Corresponding values 2,035,712, 3,084,288 and 4,132,864 bytes. |

| 29 | TAR.ZST, multi-unit and single-unit | 11/11 PASS | Corresponding values 2,035,712, 3,084,288 and 4,132,864 bytes. |

| 29 | Actual full-volume interruption, host/storage power loss, destructive GUI guest power-off and non-Windows runtime | NOT RUN | Verified paths ran the portable Release CLI as an ordinary user inside a Windows Server 2025 guest. |

The 44-case hard-power-off matrix verified the cold source SHA-256 against the original bytes and authorized hole ranges, the cold journal SHA-256, published and final SHA-256 and both source allocation and guest volume free space. All 88 copied journals were checked and every final journal reached Done. Single-unit recorded releases survived with 6,230,016 bytes for gzip, XZ and Zstandard and 6,254,592 bytes for bzip2. Unsynchronized zeroing rolled back after the guest hard power-off; the durable group authorization allowed recovery to repeat each release. At source synchronization and every recorded release, the allocation remained reclaimed across reboot. Safe remains the default. The tested portable executable was unchanged and the dedicated guest was stopped after the matrix.

[Per-boot results and reproduction](lab/ntfs/results/stage29-powerloss-5f96d01184ef46bea9be350c07557595/README.md) Â· [SHA-256, journal checkpoints and allocation for every cold boot](lab/ntfs/results/stage29-powerloss-5f96d01184ef46bea9be350c07557595/boot-hashes.csv)

## Stage 30 â€” single compressed files, local Windows NTFS

| Phase | Test | Result | Notes |

| --- | --- | --- | --- |

| 30 | Safe GZ/XZ/ZST/BZ2 on generated disk images | 4/4 PASS | Original source SHA-256 preserved; one decoded output matched the reference. |

| 30 | Truncated source refusal | 4/4 PASS | Source and destination left unchanged. |

| 30 | Multi-unit Max-Space interruption and resume | 56/56 PASS | 14 process-kill boundaries per codec; source ranges, durable prefix and journals independently verified. First recorded physical release 2,035,712 bytes for GZ/XZ/ZST and 2,064,384 bytes for BZ2. |

| 30 | Single-unit fallback with interruption at Published and HoleZeroed | 8/8 PASS | Full output verified before the first release; final SHA-256 matched. |

| 30 | Insufficient configured free-space headroom | 4/4 PASS | Exit 3; no journal or output created, source unchanged. |

| 30 | Torn journal and tamper refusals | PASS | Four 40-byte torn frames recovered. Modified staged prefix, retained bytes and complete journal digest rejected for every codec. |

| 30 | Windows Release GUI | PASS | Safe selected on startup; Max-Space GZ preflight accepted; Safe extraction and final journal matched the generated reference. |

| 30 | Locked workspace build, tests, clippy, fmt and portable build | PASS | 82 workspace tests, including four new integration tests. Portable payloads match the tested Release binaries. |

| 30 | Guest power-off, actual full-volume interruption, host/storage power loss, destructive GUI interruption and Linux/macOS execution | NOT RUN | Local Release CLI matrix uses killed processes and configured headroom; GUI exercised preflight and Safe. |

The initial raw-stream recovery test exposed a zero-length fingerprint range when a hole starts at offset zero. The root cause was the implicit first boundary being inserted as a separate range. Removing zero from the list of explicit end boundaries fixed recovery, and the workspace suite and Release matrix were rerun. Tests then confirmed exact zero ranges using the actual indexed compressed offsets for each codec. All 76 generated Release cases passed. The 64 process-kill cases retain 128 cold/final journals. Safe remains default, and the new destructive profile is explicit and experimental.

[Stage 30 results and measurements](lab/ntfs/results/stage30-single-compressed-ntfs/README.md) Â· [First-release SHA-256 and allocation](lab/ntfs/results/stage30-single-compressed-ntfs/first-release.csv) Â· [Single-unit/space supplement](lab/ntfs/results/stage30-single-compressed-supplement/summary.json)

## Stage 30 follow-up â€” Hyper-V hard-power-off

Windows Server 2025, an ordinary ArcSafeWorker account, a dedicated 8 GiB NTFS data VHDX, and the exact portable stage 30 Release CLI were used. The guest was powered off at each selected checkpoint. Before resume the host independently compared the retained source bytes and authorized ranges, staged prefix or published output SHA-256, copied journal hash, and the verified checkpoint; after resume it verified final hashes and the Done record.

| Format | Guest cases | First recorded release | Second, cumulative | Final, cumulative |

| --- | --- | ---: | ---: | ---: |

| GZ | 16/16 PASS | 2,035,712 | 4,132,864 | 6,230,016 |

| XZ | 16/16 PASS | 2,035,712 | 4,132,864 | 6,230,016 |

| ZST | 16/16 PASS | 2,035,712 | 4,132,864 | 6,230,016 |

| BZ2 | 16/16 PASS | 2,064,384 | 4,161,536 | 6,258,688 |

These values are measured source allocation bytes after boot. The evidence separately records the actual guest free-volume deltas for each authorization and all 64 cold boots. Every complete multi-unit output SHA-256 was `b2b896fb8a748fdec4bf034a0707bb2bf181efeb1d53f4d30fdad52b670b5989`; every single-unit output SHA-256 was `eda7d1388fd91abf17fe17adbbb513d8c08060eb93ef6e8b88c154e8342eab63`. All 128 successful cold/final journal copies were verified. The unsynchronized zeroing rolled back and the synchronized/recorded interior release survived. In the single-unit cases, the complete output was verified before any release; the unsynchronized final hole rolled back and resume released 2,068,480 bytes (GZ/XZ/ZST) or 2,076,672 bytes (BZ2).

The initial harness attempt failed to copy the cold source due to resolution of a guest drive letter on the host. The guest checkpoint was verified and the failed evidence retained. After correcting the remote path construction, the complete 64-case matrix passed. No extraction engine change was needed. Guest power-off is now PASS for the tested stage 30 profiles. Actual full-volume interruption (configured headroom refusal passed locally), physical host/storage power loss, destructive GUI interruption and Linux/macOS runtime remain NOT RUN. Safe remains the default. The official Windows base and stage 30 portable SHA-256 were rechecked and unchanged.

[Guest results](lab/ntfs/results/stage30-powerloss-d2c40ed42b8b45f28bec67a0ab72f0d8/README.md) Â· [Per-boot SHA-256 and allocation](lab/ntfs/results/stage30-powerloss-d2c40ed42b8b45f28bec67a0ab72f0d8/boot-hashes.csv) Â· [Recorded cuts](lab/ntfs/results/stage30-powerloss-d2c40ed42b8b45f28bec67a0ab72f0d8/recorded-cuts.csv)

## Stage 31 â€” Extended formats, local Windows NTFS

20 December 2026. All inputs were generated in temporary directories. Before editing, the locked workspace build and 82 existing tests passed. The final locked workspace build, 85 tests, formatting, Clippy with warnings denied and static-CRT Windows x64 Release build passed. The new Release CLI was tested directly from the portable package directory. Its SHA-256 is `e2957e0dc63825d0e5c2ecdaa4b3662104412bc6ad22164873803a19d2af29d6`.

| Test | Result | Notes |

| --- | --- | --- |

| ISO 9660, Joliet, UDF | PASS | Three images generated with pycdlib, including nested Japanese and Chinese filenames. Safe full/selected extraction and completed journal reopening preserved the source. |

| AR, DEB, RPM | PASS | Short/GNU/BSD AR names; classic DEB container; generated RPM lead/header plus gzip CPIO newc payload. SHA-256 matched each extracted file and unchanged source. |

| SFX ZIP | PASS | Generated PE-plus-ZIP fixture. Only the appended ZIP data was read; the executable was never launched. |

| Standalone LZ4/Brotli | PASS | Generated using Python LZ4/Brotli, including Unicode payload name. Safe full/selected extraction matched SHA-256. |

| ZIP PPMd/XZ and 7z PPMd/LZ4/Brotli | PASS | Rust core fixtures, interrupted after publication and resumed. Source and extracted content matched. New 7z codecs refused for Max-Space. |

| Long Unicode filename | PASS | A 124 UTF-16-unit component containing 120 Japanese characters on NTFS. |

| Malformed inputs | PASS | Eight cases rejected before outputs or journals were created: truncated AR, traversal AR, thin AR, truncated RPM and LZ4, trailing Brotli data, corrupted ISO extent and UDF descriptor. Source hashes unchanged. |

| Max-Space release and process-kill recovery | PASS | 162 cases, 54 per profile (AR, ZIP/XZ and ZIP64/XZ). 159 process kills, covering both cuts, staging/publication, all seven journal frames at four write/sync points, corrupted and truncated journal recovery. Every retained source matched a reference prefix and every final output matched SHA-256. |

| Guest hard-power-off | PASS | Follow-up matrix below: 60/60, with preserved source/outcome hashes, cold/final journals and actual allocation. |

| Physical host power loss, real full-volume recovery | NOT RUN | No physical power-loss or full-volume test was conducted for stage 31. |

| Portable GUI | PASS (startup) | Window titled ArcSafe created, isolated settings directory. Interactive extraction/resume was NOT RUN. Existing GUI tests passed. |

| Existing Windows Release smoke suite | PASS | ZIP/ZIP64, split and PKWARE sets, TAR, shortfall, keep-free, source checksums, confirmation and resume. Initial sandboxed attempt could not create a hard link; the same suite passed outside that restriction. |

| Linux/macOS runtime, hosted CI, cargo-deny | NOT RUN | Local Windows only. Windows CI steps added for the generated cases; no push or remote run. cargo-deny was unavailable locally. |

Measured allocation on NTFS (two deterministic incompressible 2 MiB + 1 byte members per profile; ZIP64 used actual ZIP64 metadata with small files):

| Profile | Cases | Source allocation before | After first synchronized cut | Released at first cut | Released at completion |

| --- | ---: | ---: | ---: | ---: | ---: |

| AR | 54/54 | 4,198,400 | 2,101,248 | 2,097,152 | 4,194,304 |

| ZIP/XZ | 54/54 | 4,198,400 | 2,101,248 | 2,097,152 | 4,198,400 |

| ZIP64/XZ | 54/54 | 4,198,400 | 2,101,248 | 2,097,152 | 4,198,400 |

These are source allocation bytes measured from the filesystem; they are distinct from net volume free space after writing outputs. Each remaining source hash and both final payload hashes are recorded in the case JSON. All 324 stopped/final journal files match their recorded SHA-256. The initial UDF fixture exposed a file-set reference covering two sectors; the parser was corrected to validate its extent and terminator, then the fixtures were rerun. Safe remains the factory default and destructive operations require explicit confirmation. Split ZIP/XZ and other unqualified layouts retain Safe-only behavior. See [limits](LIMITATIONS.md#extended-formats-stage-31).

[Safe results and selective SHA-256](lab/ntfs/results/stage31-safe.json) Â· [Release cases and first-cut measurements](lab/ntfs/results/stage31-max-space.json) Â· [Raw journals](lab/ntfs/results/stage31-journals/) Â· [GUI startup](lab/ntfs/results/stage31-gui-start.json)

Local portable bundle: `target/stage31-delivery/ArcSafe-Windows-x64.zip`. SHA-256 `37619e417a3bd9a4bc05754a3aa6440fa5f64f5bc72def583f94a0e26aa45899`. The binaries have the existing development workspace version `0.2.5`; the bundle has not been published or signed.

### Stage 31 follow-up â€” Hyper-V hard-power-off

**60/60 PASS**, 20 per profile, on Windows Server 2025 (10.0.26100), an ordinary account and a dedicated local NTFS data disk. Each successful cold boot had its own boot identity and the host verified both output and retained source hashes, raw journal SHA-256, actual allocation and the verified checkpoint before resume and at completion. The 120 successful cold/final journal copies were rechecked. All final journals ended in Done.

| Profile | Cases | First recorded release retained after boot (bytes) | Second cumulative release (bytes) | First cut free-volume delta since publication (bytes) |

| --- | ---: | ---: | ---: | ---: |

| AR | 20/20 | 2,097,152 | 4,194,304 | 2,097,152 |

| ZIP/XZ | 20/20 | 2,097,152 | 4,198,400 | 2,097,152 |

| ZIP64/XZ | 20/20 | 2,097,152 | 4,198,400 | 2,097,152 |

Unsynchronized truncation rolled back. Synchronized and recorded cuts survived, and the 12 mid-journal-write interruptions yielded complete cold journal frames. The original incomplete AR harness attempt is preserved separately; the host validator now accepts an omitted default options field, and its retry passed. No core change was required. The exact tested portable package and official Windows base image retained their SHA-256. Physical host/storage power loss, actual full-volume interruption, destructive GUI interruption and Linux/macOS runtime for stage 31 remain NOT RUN. Safe remains the factory default.

[Guest matrix and SHA-256 manifest](lab/ntfs/results/stage31-powerloss-cd6486ca6f03434c8d2bc9094e2f02cb/README.md) Â· [Per-boot hashes and actual allocation](lab/ntfs/results/stage31-powerloss-cd6486ca6f03434c8d2bc9094e2f02cb/boot-hashes.csv) Â· [Recorded cuts](lab/ntfs/results/stage31-powerloss-cd6486ca6f03434c8d2bc9094e2f02cb/recorded-cuts.csv)

## Stage 32 â€” Filesystem capabilities and Safe extraction

20 December 2026. The previous locked build and 85 workspace tests passed before editing. The final locked workspace build, 86 tests, formatting, Clippy with warnings denied, static-CRT Windows x64 Release build, and existing Windows Release smoke suite passed. The exact final portable CLI SHA-256 is `12c460613380f63690fe16ddf68e06b175b2c70dce57d273d4b620c5278cc4b9`.

| Test | Result | Notes |

| --- | --- | --- |

| exFAT | PASS | A generated 2 GiB dynamic VHD on Windows. Safe process kill after first publication, verified journal, resume and all SHA-256 checks passed. No sparse or hard-link flags reported. |

| FAT32 | PASS | Same Safe recovery with a 2 GiB VHD. A genuine compressed ZIP64 member of 4,294,967,296 bytes was rejected before writing output; selective extraction of the small member succeeded and preserved the source. Guard boundary tested in Rust. |

| ReFS Dev Drive | PASS | Standard ReFS formatting was refused by the Windows client; a newly created 64 GiB dynamic VHD formatted as a Dev Drive succeeded. Safe process kill/resume and all SHA-256 checks passed. Sparse and hard-link flags reported, but Max-Space was refused. |

| New-filesystem capability refusal | PASS | On all three Windows VHDs, Max-Space/adaptive preflight and explicit confirmed Max-Space extraction were refused, and the source stayed unchanged. |

| Existing NTFS release | PASS | Windows Release smoke suite: ZIP/ZIP64, split and PKWARE sets, TAR, low estimated space, source checksums, confirmation and resume. Workspace tests also cover the existing sparse/streaming paths. |

| Portable GUI startup | PASS | Window titled ArcSafe created using an isolated settings directory. Interactive GUI extraction was NOT RUN for this phase. |

| Linux capability mapping | PASS (unit test) | The Linux filesystem classification and FAT boundary were tested on Windows. Linux runtime and new-filesystem extraction were NOT RUN: no Linux installation/WSL available. |

| macOS APFS | NOT RUN | APFS detection and no-replace publication implemented, no macOS host available. |

| New-filesystem destructive qualification | NOT RUN | No destructive source release, guest hard-power-off or physical power-loss tests were conducted on exFAT/FAT32/ReFS/APFS. They remain Safe-only. |

Each Windows Safe case used two generated files, one with a Unicode name and one 256 MiB member. After killing the worker, one completed output was present, `status --verify-json` passed, and after resume two completed outputs matched their reference SHA-256. Cold/final journal SHA-256 and source SHA-256 are preserved in the per-filesystem JSON. The VHD provisioning was elevated on the host; the tests are process interruption, without host or guest reboot. All temporary VHDs were removed. The first two preliminary runs and final exact-binary run are preserved.

[Final exFAT result](lab/ntfs/results/stage32-filesystems-f3b8e2db5ff640e394361f73d29842cc/exFAT.json) Â· [FAT32 result and file-size limit](lab/ntfs/results/stage32-filesystems-f3b8e2db5ff640e394361f73d29842cc/FAT32.json) Â· [ReFS result](lab/ntfs/results/stage32-filesystems-f3b8e2db5ff640e394361f73d29842cc/ReFS.json) Â· [Host transcript](lab/ntfs/results/stage32-filesystems-f3b8e2db5ff640e394361f73d29842cc/host-transcript.log)

Filesystem name and reported features are discovered separately from the release qualification. Safe remains the factory default. No new destructive filesystem is admitted, and the journal representation and prior NTFS/Linux release protocols are preserved. The Linux and macOS additions need native runtime verification before any further release qualification. [Limits](LIMITATIONS.md#filesystem-capabilities-stage-32)

Local portable bundle: `target/stage32-delivery/ArcSafe-Windows-x64.zip`. SHA-256 `ddb2b92c9baed0f989ef9962d67c31dfea927be3d39b60d7a2e6b4d952afd8d7`. The ZIP and its two executable payloads passed checksum validation. The workspace version remains 0.2.5; no publication was requested.

## Stage 32 follow-up: Windows non-NTFS destructive qualification

All destructive cases use generated ZIP and forced ZIP64 fixtures (one Stored and one Deflate member), an isolated Hyper-V Windows Server evaluation guest, a dedicated dynamic VHD, and the ordinary ArcSafeWorker account. The harness stops the VM at explicit checkpoint-stdio boundaries and cold-boots with the same test data device. The original Microsoft image remains read-only. The raw journal, independent host reference, hashes before resume and after resume, actual file allocation from FileStandardInfo, and actual volume free bytes are recorded per boot. Hyper-V hard-off simulates guest power interruption; physical host or disk power removal is outside this experiment.

| Test | Result | Evidence |

| --- | --- | --- |

| Original Windows locked workspace build and tests | PASS | 86 tests passed |

| Default workspace tests and all-feature Clippy after recovery fix | PASS | 86 tests passed; fmt and Clippy with warnings denied |

| Initial ReFS Release (4 preceding checkpoints) | PASS | Four cases, including rename and publication, recovered with matching hashes |

| Initial ReFS Release, first Truncated checkpoint | FAIL | Original EOF returned with changed tail bytes. Retained prefix and published output matched; status correctly refused the full archive fingerprint |

| Initial exFAT run | NOT RUN to completion | First guest hard-off executed during staging; PowerShell Copy-Item failed while transferring the journal from FAT-family media. Transport changed to raw bytes |

| Initial FAT32 run | NOT RUN | Lab volume label check was case-sensitive; corrected for FAT labels |

The ReFS failure was diagnosed through a read-only mount of the stopped guest's disposable data VHD. Source length after reboot was 8,390,102 bytes; the authorized 4,194,344-byte prefix SHA-256 was `b37cd713f8be0d6ba7324981b8d1f39fd848c83cdcc8333a75563c086f576a6f`, exactly matching its host reference. Published second.bin SHA-256 was `416cfff80cdfe5629ba055d12571177c329e7e9700148d2faf8eff595f197362`. The complete source SHA-256 had changed to `e8559f6f0aa6a088b877ccf1573b0f912eab708e21f9747cd147f7a99b5716ca`. The corrected candidate verifies the retained prefix and the durable Published authorization before resuming; unrelated corruption is refused. The original failure remains recorded.

[Initial run and failed checkpoint](lab/ntfs/results/stage32-powerloss-0244e43a17094e1a8f99e10052ac884f/progress.json) · [Read-only diagnosis](lab/ntfs/results/stage32-powerloss-0244e43a17094e1a8f99e10052ac884f/ReFS/filesystem-zip-Truncated-1.json.readonly-evidence.json) · [Recovery qualification progress](lab/ntfs/results/stage32-powerloss-a0bd570f1c3d4eb79ac0834712cad97e/progress.json)

The corrected ReFS Release qualified all 40/40 cases (20 per ZIP/ZIP64). The default-feature CLI rebuilt byte-for-byte identically to the tested binary (SHA-256 `47b14299e3afe47d90fef0ec11d03f97cce57ac69949b0fb498ea4093986feef`). Every cold boot and final output/journal was independently validated.

| Filesystem/profile | First source allocation released (bytes) | Second release (bytes) | Volume free immediately after first recorded cut | Volume free delta after cold boot, relative to publication |
| --- | ---: | ---: | ---: | ---: |
| ReFS ZIP | 4,194,304 | 4,198,400 | 0 | +19,181,568 |
| ReFS ZIP64 | 4,194,304 | 4,198,400 | 0 | +19,181,568 |

The volume free counter includes filesystem metadata activity, so it is reported separately from the directly observed source allocation. The ZIP64 first recorded-cut case additionally paused the worker for 15 seconds before the hard-off: the source allocation stayed 4,198,400 bytes, and the free-space counter increased by 6,094,848 bytes relative to publication. The planner intentionally grants no anticipated release credit on ReFS. The first cut during EOF rollback also recovered without data loss on the corrected build. ReFS remains limited to the tested ordinary ZIP/ZIP64 EOF profile. Safe remains the default.

[ReFS 40-case index with per-boot hashes](lab/ntfs/results/stage32-powerloss-a0bd570f1c3d4eb79ac0834712cad97e/ReFS/boot-hashes.csv) · [Recorded-cut measurements](lab/ntfs/results/stage32-powerloss-a0bd570f1c3d4eb79ac0834712cad97e/ReFS/recorded-cuts.csv) · [ZIP64 deferred-space samples and recovery](lab/ntfs/results/stage32-powerloss-a0bd570f1c3d4eb79ac0834712cad97e/ReFS/filesystem-zip64-CutRecorded-1.json)

The lab-only exFAT and FAT32 candidates both failed at the first Truncated hard-off checkpoint. After each reboot, the original source was whole and matched its reference, the raw journal still contained the Published frame, the final second.bin pathname was missing, and the staging payload matched its expected SHA-256. Resume correctly refused to continue. This demonstrates a namespace durability failure even after the publication and journal sync sequence. The FAT-family candidate stays outside the normal build. A focused diagnostic at CutSynced and CutRecorded for ZIP and ZIP64 reproduced the missing final name in all four additional cold boots on each filesystem. The first source cut reduced allocated size by 4,194,304 bytes and the actual free-space counter increased by 4,194,304 bytes before shutdown and after each reboot. The remaining archive prefix and staged payload SHA-256 matched, and raw journal frames were intact (Staged/Published, with Cut present at CutRecorded). The verified status command refused recovery in every case. The 39 remaining cases of the main qualification matrix for each FAT filesystem were NOT RUN after the first qualification failure; the four focused diagnostic cases per filesystem were conducted separately. This is a reproducible durability blocker, irrespective of early space reclamation. No relaxation of publication verification is admitted.

| Filesystem | Corrected guest power-off results | First synced/recorded cut allocation released (ZIP and ZIP64) | Normal build |
| --- | --- | ---: | --- |
| ReFS | PASS 40/40 | 4,194,304 bytes | Max-Space qualified for the stated EOF profile |
| exFAT | FAIL 5/5 tested checkpoints | 4,194,304 bytes | Safe-only |
| FAT32 | FAIL 5/5 tested checkpoints | 4,194,304 bytes | Safe-only |

[exFAT diagnostic cold hashes and journal states](lab/ntfs/results/stage32-powerloss-9e95188d5fd7433b889fb6d77326617e/exFAT/cold-failures.csv) · [FAT32 diagnostic cold hashes and journal states](lab/ntfs/results/stage32-powerloss-21916bbfd5974048867c7a0e5a15772f/FAT32/cold-failures.csv)

| Filesystem | First Truncated cold source SHA-256 | Cold journal SHA-256 | Published name | Source allocation released after boot |
| --- | --- | --- | --- | ---: |
| exFAT | c07331daedfa3111c1365dec89b44a3e4e02a80fe41d2418aff05c000701f92a | 3682c69ca40f23bff1c6364736aa9d895b58c8438e7504540e1dd66e40a645c5 | Missing; correct staged payload | 0 |
| FAT32 | 1bef217bfc26ee2025ff5fdd64be056d47080024ae594ebdaff301a862ed2805 | 203b5d808e2494c32bafdac9eaa86b5a1339d19b1cb6acd5d9a450518cc94754 | Missing; correct staged payload | 0 |

[exFAT cold evidence and journal](lab/ntfs/results/stage32-powerloss-a0bd570f1c3d4eb79ac0834712cad97e/exFAT/filesystem-zip-Truncated-1.json) · [FAT32 cold evidence and journal](lab/ntfs/results/stage32-powerloss-a0bd570f1c3d4eb79ac0834712cad97e/FAT32/filesystem-zip-Truncated-1.json)

The final default build passed the locked workspace build, 86 tests, all-feature Clippy and formatting. The portable CLI passed the existing Windows NTFS smoke suite, including ZIP/ZIP64, both split ZIP layouts, TAR, source checksums, confirmation, insufficient space and resume. On newly created host VHDs, the same portable executable passed Safe process interruption and recovery on exFAT, FAT32, and ReFS Dev Drive. The production Max-Space guard refused both FAT filesystems with the original preserved. ReFS Dev Drive accepted the eligible confirmed job, extracted a 256 MiB payload and Unicode filename with matching hashes, and released 1,175,552 source allocation bytes; the no-confirmation attempt was refused. [Final production VHD results](lab/ntfs/results/stage32-filesystems-f1cbdf7613f2416eb6d22aa1a7390726/progress.json) · [ReFS Dev Drive evidence](lab/ntfs/results/stage32-filesystems-f1cbdf7613f2416eb6d22aa1a7390726/ReFS.json).

Portable package SHA-256: `48ea6a0ad5bed3114514925e3d0b4336cae1cd4190ac5c321896065d835c7e88` (local output: `target/stage32-filesystem-delivery/ArcSafe-Windows-x64.zip`). The shared core is built into the GUI and CLI. The new GUI binary was compiled and its unit tests passed; interactive GUI power-off was not part of this qualification.

