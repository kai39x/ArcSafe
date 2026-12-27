# Security

## Report a security issue

[Open a private security report](https://github.com/kai39x/ArcSafe/security/advisories/new). Include your version, operating system, filesystem, archive format, selected mode and a minimal reproduction with synthetic data. Remove private paths, passwords, archive contents and personal information from reports. Keep sensitive details out of public issues.

## Windows releases and updates

Check the [release provenance](docs/WINDOWS-RELEASE.md#build-provenance) before running a downloaded file. Version 1.0.0 has signed GitHub build provenance and no Authenticode signature. A provenance check identifies the build workflow and source. It cannot establish that all code is free of security defects.

Automatic update checks are off by default. Enabling them permits the Windows desktop to contact GitHub at startup for stable release metadata. The installer button downloads an MSI and checks its SHA-256 against the GitHub release API before launching it. This assumes the release account and GitHub are trusted. The in-app check does not verify the separate build attestation. Use the manual verification instructions if you require provenance.

Safe preserves the archive. The Windows desktop can permanently delete the remaining archive after a verified Max-Space job. Confirm each archive and resume separately. Keep a backup before using a destructive mode. Read the [test results and limitations](docs/RESULTS-1.0.md). No independent audit has been completed.

## Single compressed files

Stage 30 single compressed payloads use the selected file's basename minus its compression suffix. An embedded gzip filename has no authority over the destination. The preflight hashes the full decoded payload. Max-Space requires complete checksummed units and verifies independently decoded interval fingerprints before authorizing interior source ranges. Journal version 18 keeps the verified staged prefix essential to recovery until final publication. The Safe default and explicit Max-Space confirmation remain required.

The single-file Max-Space follow-up passed 64 forced Hyper-V guest power-off and resume cases on the exact portable Release CLI. The host checked the authorized prefix or published file, source bytes and journal before each resume, then verified final SHA-256 and actual allocated release. Physical host/storage power loss remains outside the guest matrix. [Evidence](lab/ntfs/results/stage30-powerloss-d2c40ed42b8b45f28bec67a0ab72f0d8/README.md)

## Threat model

Input archives may be malformed or hostile. Choose a local parent directory controlled by your account. Run with ordinary privileges. ArcSafe rejects absolute or traversing archive paths, special entries, links, reparse points, nonportable names, duplicate destinations and common case-equivalent names. It does not restore executable permissions, device entries, owners, extended attributes or archive ACLs. Safe refuses existing files by default and allows replacement of reviewed regular files when explicitly selected. Max-Space requires a new output tree.

The journal's chained checksums detect corruption and torn writes. They do not authenticate a journal from another person. Only resume journals produced by your own jobs. Concurrent programs or admins that ignore advisory locks, edit an output tree, replace directory paths or mutate the source are outside the guarantee. ArcSafe checks the named inode on Linux and the NTFS volume GUID and file ID for Windows destructive jobs, as well as file metadata, retained archive ranges and published outputs and stops when checks disagree. These checks cannot close every race against another process with the same privileges.

The source and output volume must honor synchronization requests. Device firmware that acknowledges unwritten data, physical failure, filesystem corruption, snapshots and external edits are outside the guarantee. ArcSafe verifies transfer fidelity. TAR payloads can already be corrupted before their first fingerprint. CRC32 detects accidental corruption and is unsuitable as adversarial authentication. A valid checksum does not make extracted content safe to execute.

An optional external SHA-256 digest or SHA-256/SFV manifest verifies the original archive bytes, including each physical volume. Obtain expected SHA-256 values from a trusted source. The reviewed checksums are retained for reverification before the engine creates a journal. Manifest paths are matched against the actual source basenames. Resume validates the journal's existing fingerprints.

## Failures

A decode, checksum, I/O, free-space or synchronization failure stops the job. The original is read-only in Safe mode. Max-Space never cuts a range until its output and journal publication are durable. The original archive can no longer be opened by conventional readers after the first cut. The journal and already published outputs are necessary to finish the job. If a published file is altered or lost after a cut, restore that exact file from a backup before resuming.

Immediately before a cut, core reopens the final published files for the releasable range, checks their sizes and BLAKE3 digests and verifies the source identity and checkpoint. On Windows it keeps read handles that deny write and delete sharing open through the release. This also applies to all members of a shared 7z block and split source cuts.

For an interrupted end-of-file cut of an unencrypted, single-part ZIP or ZIP64 on NTFS, a durable `Published` frame authorizes recovery at either the recorded prior length or the exact cut target. Core verifies every recorded BLAKE3 range up to that target and the size and BLAKE3 digest of the published output. At the prior length it also checks whether the full checkpoint still matches. If the prior checkpoint differs only outside the verified prefix or its timestamp changed, core uses the verified cut target as the retained boundary. A missing or changed published output, a changed retained range, or an unexpected length blocks recovery.

The experimental NTFS sparse strategy follows the same publication barriers and requires explicit Max-Space confirmation. A synchronized version 10 journal records the authorized payload boundaries. Resume verifies all untouched ranges and published files before replaying any pending hole. Committed holes must read as zeros. Guest power-loss validation of this strategy remains pending.

Version 11 streaming verifies the complete original member during preflight, then synchronizes and rereads each durable staged batch before authorizing a sparse range. Resume validates the staged prefix, source fingerprints and recorded ranges. A missing or damaged staged prefix blocks further release. Keep the private stage directory and journal until final publication. The pinned `arcsafe-deflate` adapter wraps zlib-rs block-boundary operations in a small unsafe boundary; its public restart parameters and buffers are checked. Decoder pointers and native internal state are never written to disk.

Version 12 Solid 7z streaming verifies eligible LZMA2 segments against the existing whole-block decoder and records exact sparse ranges per physical volume. A synchronized `SolidReady` record follows durable, verified publication of every member in the interval. Recovery rejects changed volume identities, missing parts, changed retained ranges and damaged published files before replaying an incomplete interval. Guest power-loss validation remains pending.

For a stopped job, retain the source, output and journal. Use `status` to see the recorded checkpoint, `resume` to validate and continue, or `clean` to remove private staged data when it can be regenerated. Never delete a journal for a partly truncated archive.

On Windows, Safe keeps the source read-only even during recovery. After a power failure, a missing final name or journal can require a fresh extraction from the original. Windows Max-Space requires a verified archive layout on local NTFS, uses writable directory handles for namespace barriers and stops if synchronization or identity checks fail. [NTFS durability decision](ARCHITECTURE.md#windows-and-local-ntfs)

Stage 32 exposes filesystem features separately from qualified destructive protocols. FAT32 and exFAT on Windows and APFS on macOS remain Safe-only. Fixed local ReFS has a qualified EOF release profile for ordinary single-volume unencrypted Stored/Deflate ZIP and ZIP64, with source, journal and output on the same volume. An advertised sparse-file or rename capability cannot bypass identity, namespace synchronization, journal and retained-source verification. [Filesystem limits](LIMITATIONS.md#filesystem-capabilities-stage-32)

Pack opens sources read-only and publishes verified output under a new name. Use a destination parent controlled by your account. ZIP AES-256 protects payloads while its directory remains visible. Encrypted 7z also protects the headers. The interfaces do not persist the Pack password.

Archive Manager never launches a previewed file or follows a link from an archive. Managed extraction uses a new staged tree, rejects path collisions and applies output and nesting limits. ZIP editing publishes only a new verified archive. Extraction metadata is limited to supported timestamps and ordinary permissions, with ownership and ACLs inherited from the destination.

The separate Max-Space Pack profile requires explicit deletion confirmation. It only unlinks via a checked original handle after synchronizing the verified ZIP name and authorization on fixed local NTFS. Journal checksums detect damaged records. Accept only your own jobs and keep their archives and journals in a directory controlled by your account. The profile uses plaintext ZIP output and restore inherits the destination's filesystem permissions.

Core, the archive adapters and both interfaces forbid `unsafe`. The small Windows-only `arcsafe-ntfs` crate wraps Win32 calls on borrowed handles and documents each unsafe call. The `arcsafe-deflate` adapter documents the lifetime and initialization conditions for its low-level decoder calls. Native dependencies and codecs may also use unsafe code. The application makes no network requests. Archive paths, passwords and contents are processed locally. Journals store paths, sizes and digests, and 7z Max-Space journals store the archive's metadata tail.

Report security issues privately to the repository maintainer with the affected version, format, platform and filesystem. Use a synthetic archive with no private data.

For encrypted archives the Safe engine performs a complete integrity pass before publication and checks the unchanged source fingerprint. Passwords supplied to the interfaces are held in memory for the operation. Optional Windows Credential Manager storage requires an explicit user action. Journal metadata can contain decrypted filenames and content digests. Restored ZIP files and extracted files are plaintext. Credential restoration after relocating an archive requires selecting or saving the password again.

The experimental NTFS ZIP AES profile requires an authenticated AES Stored/Deflate member for every regular file, validates all members before the first cut, and reauthenticates retained members on resume. ZIP AES authentication is verified before publication and the existing synchronized cut barriers still apply. Legacy ZipCrypto and the currently supported 7z/RAR encryption layouts use format-specific password and integrity checks; their destructive profiles are refused because independent authenticated cut recovery has not been established. [WinZip AES specification](https://www.winzip.com/en/support/aes-encryption/) · [RAR 5 format note](https://www.rarlab.com/technote.htm) · [Stage 28 lab evidence](lab/ntfs/results/stage28-encrypted-ntfs/README.md)

The stage 28 guest power-off follow-up passed 40/40 cases with AES-256 ZIP and explicit ZIP64 layouts, single and numbered split, using an ordinary Windows account. All 80 copied journals and retained source/published/final output hashes were checked. Wrong passwords were refused in all 36 cold resumes with remaining encrypted members, with source and published files unchanged. Safe remains the default. [Guest evidence](lab/ntfs/results/stage28-powerloss-34b356f252064dad901427833efcebe1/README.md)

Experimental compressed TAR sparse release requires verified compression-unit checksums and a contiguous simple TAR layout. Before publication, each member is checked against the original BLAKE3 baseline; a group's decoder must also finish its compression trailers before `SolidReady` can authorize any range. A subsequent reread of every published member, synchronized names and the journal precede sparse release. Version 17 validates the retained source and completed output before replaying a group. Compression checksums detect format corruption; the BLAKE3 baseline is local to the original inspected source. Safe remains the default, and explicit hole-punch selection and Max-Space confirmation are required.

In the stage 29 guest follow-up all 44 forced power-off and resume cases passed as an ordinary user. The host independently verified the retained source against the original byte ranges and the authorized holes, checked 88 cold/final journal copies and verified every final file SHA-256. The tests exercise guest power-off on a powered host. [Evidence](lab/ntfs/results/stage29-powerloss-5f96d01184ef46bea9be350c07557595/README.md)

## Dependency audit

The 1.0.0 workflow checks the locked dependency graph against the [project policy](deny.toml). The only maintenance exception is RUSTSEC-2026-0543 for chrono, used for archive timestamps and by rars. Review replacement options at every release.

The v0.2.5 source lockfile includes ZIP 9.9.0, sevenz-rust2 0.21.6 and serde_json 1.0.157, addressing the corresponding RustSec advisories. The local locked cargo-deny check passed for advisories, licenses and sources. The release workflow audits the locked dependencies again before producing build provenance. [ZIP advisory](https://rustsec.org/advisories/RUSTSEC-2026-0545.html) · [7z advisory](https://rustsec.org/advisories/RUSTSEC-2026-0624.html) · [serde_json advisory](https://rustsec.org/advisories/RUSTSEC-2026-0650.html)
