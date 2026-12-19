# Stage 28 encrypted archives — Windows NTFS

The local Windows x64 Release CLI completed all 32 cases of `lab/ntfs/encrypted_archives.py` using generated fixtures from 7-Zip and WinRAR in temporary directories. No personal archives were used. The Release executable SHA-256 is `f83a922e9c7277f42d563e5b342199161844e676578d758caaea0e94f6827fb3`.

| Profile | Safe | Max-Space process interruption |
| --- | --- | --- |
| ZIP AES, single and numbered split | PASS (2) | PASS (22 across the three layouts below) |
| ZIP ZipCrypto, single and numbered split | PASS (2) | Refused before source modification |
| 7z AES, visible headers, encrypted headers, and split encrypted headers | PASS (3) | Refused before source modification |
| RAR5 encrypted data, encrypted headers, and split encrypted headers with parts in different directories | PASS (3) | Refused before source modification |

Safe cases checked listing, integrity verification, correct extraction or resume, selective extraction, missing/wrong passwords, corrupt copies, unchanged complete source SHA-256, and absence of the password in the final journal. The workspace suite also passed generated AES PKWARE ZIP/ZIP64 and encrypted RAR4/RAR5 `.rar`/`.r00` and `.partN.rar` volume tests from a middle part. A separate generated ZIP64 AES test rejected an altered authentication tag before the first cut, and resumed a cut job with the correct password.

| AES Max-Space layout | Cases | Source allocation before | Released at first recorded cut | Released at completion |
| --- | ---: | ---: | ---: | ---: |
| Stored single ZIP | 7/7 | 5,345,280 | 3,211,264 | 5,345,280 |
| Deflate single ZIP | 7/7 | 5,345,280 | 3,211,264 | 5,345,280 |
| Deflate numbered split ZIP | 8/8 | 5,345,280 | 3,211,264 | 5,345,280 |

Values are bytes from Windows `GetFileInformationByHandleEx(FileStandardInfo).AllocationSize`, summed across extant source files. They measure physical filesystem source allocation reclaimed, independently of the simultaneous growth of output and journal files. The first cut published `beta.bin` (3,211,264 uncompressed bytes). The interruption points cover staged writing, a torn journal update, publication, truncation, cut synchronization/recording, and split-part synchronization/deletion. Verified retained bytes, published SHA-256, the cold/final journals, refusals for an incorrect resume password, and restored retained payloads are recorded per case. All final output SHA-256 values matched the generated reference and every final journal reached Done.

The interactive Windows GUI (SHA-256 `442bdf1fb75e24f1224078e0ecd97b0a789967263cfe88655667e44b67cc5da1`) opened in Safe and displayed a masked password. The encrypted-header 7z preflight accepted the archive, both extracted files matched the independent CLI outputs, the original SHA-256 was unchanged, and the verified journal reached Done. `gui-safe.json` and its copied journal record the results. The same Release CLI passed the real Windows Credential Manager save, retrieve, verify, forget and post-removal rejection sequence with a synthetic password; `credential-manager.json` records the results. No test credential remains in the store.

The final locked workspace test suite passed all 77 tests. The locked workspace debug and Windows x64 static Release builds, Clippy with warnings denied, and rustfmt check passed. The portable ZIP passed its CRC check and both embedded executable hashes matched the tested Release files. The CLI process-kill cases do not simulate an abrupt guest or physical storage power loss. Guest hard-power-off, actual disk-full injection for this new encrypted profile, encrypted GUI Max-Space interruption and non-Windows runtime testing were not run. The encrypted ZIP release profile remains experimental, opt-in, and subject to explicit Max-Space confirmation. Safe is the default.

See summary.json (local evidence: `summary.json`), the individual case JSON files and journals, and [SHA256SUMS.txt](SHA256SUMS.txt) for the evidence manifest.


The public evidence includes the reviewed summary, published hash/allocation tables where available, and the original SHA-256 manifest for the locally retained raw case reports and journals. Individual raw files are retained on the test machine.
