# Stage 26 adaptive space engine

Local Windows Release CLI verification on 18 December 2026. All inputs and pressure files were generated in temporary NTFS directories. The harness verifies output SHA-256 and the durable journal with `status --verify-json`, and the interrupted cases verify retained source bytes before resuming.

| Fixture and scenario | Result |
| --- | --- |
| 96 MiB Stored ZIP, automatic strategy | Truncation estimate 109,080,576 bytes; selected sparse streaming estimate 31,492,096 bytes |
| Stored ZIP, process terminated after the first hole of a five-checkpoint authorization | 83,886,080 bytes of verified staged data remained; 15,667,200 bytes of physical source allocation had been released. Verified remaining archive and stage, then resumed successfully. |
| Six-part numbered ZIP, selected from part 002 | Safe peak 50,388,348 bytes; selected truncation peak 29,404,540 bytes; first cut released 20,983,808 bytes of source allocation. Process killed before recording the cut, remaining archive and published output verified, then resumed. |
| Stored ZIP, disk pressure changed during extraction | Batches of 16, 64 and 16 MiB. First group released 15,667,200 bytes of volume free space in the observed run, and total source allocation decreased by 99,553,280 bytes. |
| Safe, initially below required reserve-adjusted space | A generated pressure file was removed while waiting; observed free space increased by 100,663,296 bytes. Extraction continued automatically, holding the source SHA-256 unchanged. |
| Max-Space, pressure introduced after the first committed cut | 196,661,248 bytes of temporary physical allocation removed while waiting. The CLI reopened the same journal and completed both files. |

All cases completed with matching final SHA-256 values and a verified journal marked `done`. The JSON report contains exact measurements, hashes, preflight output, verified checkpoint states and event logs.

Release CLI SHA-256:

```text
aeb26827047fc7cb293a37ead36691222333e4c7bb5c25c7296f5bc584d497ad
```

The Release GUI SHA-256 is `6765d15374ca4ac3d9f302dbe3ef991723f2fc7c6f3edd6c304f500784864736`. The portable ZIP SHA-256 is `c04f498979c9fbd2affb3730f901737bf2d35c6686e2647dcc5e9ec8be5fc184`. Packaging verified CRCs and the SHA-256 of both embedded executables. The packaged CLI matches the tested Release CLI.

The workspace passed 68 tests, locked Clippy with warnings denied, formatting, and the static-CRT Release build. The existing Windows smoke suite also passed for single-volume ZIP/ZIP64, numbered ZIP/ZIP64, disk-style ZIP/ZIP64, plain TAR, low-space refusal, keep-free and SHA-256/SFV preflight.

These are process termination and reserve-adjusted disk pressure tests on a running NTFS volume. Actual storage allocation and free bytes were measured, with other activity on the system volume possible. Guest power-off, physical disk exhaustion, and GUI interaction were outside this run. The new adaptive sparse strategy remains an explicit experimental option.

Reproduce with:

```powershell
python lab/ntfs/adaptive.py target/x86_64-pc-windows-msvc/release/arcsafe.exe --report target/adaptive-report.json
```

Use `--quick` to run the deterministic grouped recovery and split truncation cases without drive-pressure experiments.

Full report (local evidence: `report.json`)


The public evidence includes the reviewed summary, published hash/allocation tables where available, and the original SHA-256 manifest for the locally retained raw case reports and journals. Individual raw files are retained on the test machine.
