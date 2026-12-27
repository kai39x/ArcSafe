# ArcSafe performance and reliability

These are project-run tests. The performance and recovery experiments used development builds before 1.0.0. The [CI runs](https://github.com/kai39x/ArcSafe/actions/workflows/ci.yml) record the checks for each release revision.

## Release checks

[Version 1.0.0 workflow and logs](https://github.com/kai39x/ArcSafe/actions/runs/52038773421) · [Report a security issue privately](https://github.com/kai39x/ArcSafe/security/advisories/new)

The tagged build passed on all three GitHub runners. Rust reported 135 passes on Windows, 90 on Linux and 77 on macOS. Two Windows tests require separately provisioned disks and were skipped. The Windows distribution test checked the installed and portable binaries, extracted test data and uninstalled the MSI. The dependency policy exception is described below.

Microsoft Defender reported no threats in a local custom scan of the five GitHub Actions artifacts for v1.0.0 on 27 December 2026. The scan covered the MSI, ZIP, standalone GUI, standalone CLI and checksum file. This is a point-in-time malware scan. It cannot establish that an application is free of vulnerabilities.

The Windows test suite includes [19 format cases](../lab/ntfs/stage31_verify.py) covering 11 supported examples and 8 rejected malformed inputs. The [NTFS recovery matrix](../lab/ntfs/stage31_release.py) ran 54 cases each for AR, ZIP with XZ and ZIP64 with XZ in the local release candidate. The 162 cases include clean runs, process interruption at checkpoints and damaged journal tails. These are software interruption tests. Guest shutdown results are reported separately below.

## Ten parts on a nearly full disk

A pre-release Windows desktop build extracted a generated 152 MiB Stored ZIP on a disposable 256 MiB NTFS virtual disk. The 38 files were 4 MiB each. There were nine full 16 MiB parts and one shorter final part. Safe required an estimated 160.8 MiB and refused to start with 45 MiB free. Max-Space estimated a 12.8 MiB peak requirement and completed.

An external observer sampled the directory every 5 ms plus filesystem and scheduling overhead. It saw part 010 disappear with 3 files published, part 002 with 35 and part 001 with 38. The lowest observed free space was 40.9 MiB. Independent SHA-256 checks matched all 38 original files. Times record first observation after the Extract click. Compression, file size, block layout and filesystem can change the outcome.

[Deletion timeline](results/part-deletions.csv) · [Per-file digests](results/file-verification.csv) · [Summary](results/result.json)

## Performance Engine 2.0

The pre-release benchmark used the same Windows NTFS SSD, fresh source copies, normal OS caching and serial runs. A 5.13 GiB ZIP64 produced 7.50 GiB of verified output. Times include the work each tool performs. ArcSafe and HatchZip reclaimed disk space while extracting. The other tools preserved their source.

| Tool | Wall time (s) | Sampled peak extra allocation (GiB) |
| --- | ---: | ---: |
| ArcSafe, revised build | 62.94 | 2.38 |
| ArcSafe, baseline build | 78.31 | 2.38 |
| HatchZip 0.2.0 | 33.55 | 5.00 |
| 7-Zip 26.06 | 27.05 | 7.50 |
| WinRAR 7.22 | 27.44 | 7.50 |

A second pair in reverse order took 37.16 s for the revised build and 59.73 s for the original. Timing varied with disk conditions. ArcSafe used the least sampled extra allocation here, with higher elapsed time than the three peer tools.

## Recovery and security checks

- **Interrupted extraction.** A Safe job on the pre-release build stopped after 1,000 of 200,000 files. Resume completed in 3,606.13 s. All output digests and the original archive matched.
- **Guest power loss.** The revised build CLI passed 28 of 28 forced Hyper-V guest shutdowns on NTFS across four release profiles. The audit checked 49 output digests and 56 cold and final journal copies. Physical host or storage power loss was outside the experiment.
- **Corruption and path handling.** The [core tests](../crates/core/tests) and [engine regression suite](../crates/core/src/engine/tests.rs) exercise damaged ZIP64 data, unsafe paths, changed source files, journal corruption and modified outputs before deletion.
- **Dependencies.** CI checks advisory, license and source data. The [policy](../deny.toml) records one maintenance exception for [chrono](https://rustsec.org/advisories/RUSTSEC-2026-0543), used for timestamps and by rars. This exception is specific to the maintenance notice. Review it on every release.
- **Independent review.** No external security audit has been completed. See the [security policy](../SECURITY.md) for the threat model and private reporting instructions.

Run the local checks with Rust and Python installed.

```sh
cargo test --workspace --locked -- --test-threads=1
cargo clippy --workspace --locked --all-targets -- -D warnings
python .github/scripts/test_package_windows.py
```
