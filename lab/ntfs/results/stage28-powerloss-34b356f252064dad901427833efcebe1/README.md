# Stage 28 — encrypted ZIP AES Hyper-V hard-power-off verification

**PASS, 40/40 cold boots and resumes.**

The portable Windows x64 Release CLI (SHA-256 `f83a922e9c7277f42d563e5b342199161844e676578d758caaea0e94f6827fb3`) ran in an offline Windows Server 2025 guest (10.0.26100) with a disposable 8 GiB NTFS data VHDX, formatted with 4 KiB allocation units. The baseline was the existing verified Microsoft evaluation VHDX. All extraction and recovery ran as `ArcSafeWorker`, with administrator membership false. Every case used a newly generated AES-256 archive; no personal archives were used.

| Profile | Cases | Result |
| --- | ---: | --- |
| ZIP AES, single file | 9 | PASS |
| ZIP64 AES, single file | 9 | PASS |
| ZIP AES, numbered split (`.zip.001` onward), selected from the second part | 11 | PASS |
| ZIP64 AES, numbered split (`.zip.001` onward), selected from the second part | 11 | PASS |

Each fixture contained three regular members, two with Stored AES and one with Deflate AES. 7-Zip generated and independently tested the AES payloads. ZIP64 fixtures use explicit 64-bit local/central sizes, offsets, directory end record and locator around the original authenticated payloads. The fixture is small enough for a disposable disk; archives exceeding 4 GiB were not tested in this power-loss matrix. AES salts vary by case, so original archive SHA-256 values are stored per case.

The matrix interrupted staged output, a partial journal write, publication, the point immediately before truncation, truncation or split-part truncation/synchronization/deletion, cut synchronization, and each of the three recorded cuts. The host forced only the lab guest off using `Stop-VM -TurnOff`, then checked a different boot identity and the same disk, partition and NTFS serial. The guest verified the cold journal and published files; independently, the host compared every extant source part against the exact original byte prefix and validated the copied version 16 journal and its SHA-256 before allowing resume. All final journals reached `Done`, all final output hashes matched, and all source allocation was reclaimed. In 36 cases where a complete encrypted member remained, the wrong password was rejected with exit code 5 without changing retained source or published files. The four interruptions after the last recorded cut had no remaining member to authenticate; they were resumed with the correct supplied password.

## Source allocation after cold boot

The source originally occupied 5,603,328 bytes in every case. These are cumulative physical source allocation bytes released, measured independently from NTFS `FileStandardInfo.AllocationSize` for each part.

| Profile | After first recorded cut | After second recorded cut | After third recorded cut | Net volume free-space delta after first cut |
| --- | ---: | ---: | ---: | ---: |
| ZIP AES | 3,100,672 | 4,403,200 | 5,603,328 | −8,192 |
| ZIP64 AES | 3,100,672 | 4,403,200 | 5,603,328 | −8,192 |
| ZIP AES split | 3,100,672 | 4,403,200 | 5,603,328 | −16,384 |
| ZIP64 AES split | 3,100,672 | 4,403,200 | 5,603,328 | −16,384 |

Net free space accounts for extracted files, the journal and filesystem metadata as well as release of source clusters; the first member occupies 3,100,000 bytes uncompressed. Unsynchronized source truncation rolled back at the `Truncated`/`PartTruncated` cold boots. The synchronized intermediate split-part releases survived with 360,448 bytes reclaimed. Cut synchronization and every recorded cut survived with the expected allocation. The four mid-journal-write interruptions recovered the prior complete journal with no surviving partial frame; all resumed successfully. The earlier local process-kill suite exercised surviving torn journal tails.

## Output SHA-256 references

| File | SHA-256 |
| --- | --- |
| `alpha.bin` | `547ddde35b262d6505214041a09e511aeae4ca2c0ebd911e897972c17ae645f5` |
| `beta.bin` | `af0c01f0f2c7256fcb490b3dba56939d2fca49c3cb0c66065723d54886e82f79` |
| `gamma.bin` | `36c89f0dbd2b7c05ef5dc0efcc140dfc20d217baf2fe5aa10577bdac4989759d` |

[boot-hashes.csv](boot-hashes.csv) records all 40 boot times, per-part retained SHA-256, published and final output SHA-256, cold/final journal SHA-256, verified checkpoint, source allocation and actual volume free-space delta. Every case has a reference manifest, a report, two original journal copies and two independent prefix validation reports. All 80 copied journals were checked. See [SHA256SUMS.txt](SHA256SUMS.txt) for evidence checksums.

Safe remains the default and Max-Space requires explicit selection and confirmation. ZIP AES remains an experimental opt-in on fixed local NTFS. Encrypted PKWARE `.z01` sets, ZipCrypto, 7z AES and encrypted RAR remain Safe-only. Real storage/host power loss, actual disk-full interruption with the encrypted profile, destructive GUI power-off and non-Windows runtime testing were not run. The dedicated guest was stopped after the final matrix; disks and VM definition remain available for inspection.

## Reproduction

From elevated Windows PowerShell, using the verified Windows evaluation image and the exact stage 28 portable binaries, run:

```powershell
$run = [guid]::NewGuid().ToString('N')
.\lab\ntfs\stage28-privileged.ps1 -RunId $run
python lab/ntfs/stage28_power_evidence.py "lab/ntfs/results/stage28-powerloss-$run" target/stage28-delivery/ArcSafe-Windows-x64/arcsafe.exe --require-complete
```


The public evidence includes the reviewed summary, published hash/allocation tables where available, and the original SHA-256 manifest for the locally retained raw case reports and journals. Individual raw files are retained on the test machine.
