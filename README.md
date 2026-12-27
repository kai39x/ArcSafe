<p align="center">
  <img src="crates/gui/assets/arc-obsidian.png" width="112" alt="ArcSafe">
</p>

<h1 align="center">ArcSafe</h1>

<p align="center">Extract large archives on a tight disk budget. Check peak space first, then resume interrupted jobs from a verified checkpoint.</p>

<p align="center">
  <a href="https://github.com/kai39x/ArcSafe/releases/download/v1.0.0/ArcSafe-Windows-x64.msi"><b>Install for Windows x64</b></a> ·
  <a href="https://github.com/kai39x/ArcSafe/releases/download/v1.0.0/ArcSafe-Windows-x64.zip">Portable ZIP</a> ·
  <a href="README.ar.md">العربية</a> ·
  <a href="docs/WINDOWS-es.md">Español</a> ·
  <a href="docs/WINDOWS-fr.md">Français</a> ·
  <a href="docs/RELEASE-1.0.md">Release notes</a> ·
  <a href="docs/RESULTS-1.0.md">Benchmarks and security checks</a>
</p>

![ArcSafe 1.0 on Windows showing the Obsidian sidebar, destination and extraction modes](docs/screenshots/obsidian-en.png)

## What fits on your disk?

In a ten-part ZIP test on NTFS, ArcSafe extracted **152 MiB with 45 MiB free**. Safe estimated a 160.8 MiB requirement. Max-Space removed nine parts during extraction and the first after verification. All 38 SHA-256 digests matched. The result depends on archive layout and file size. [Measured deletion timeline](docs/results/part-deletions.csv) · [Test setup and limitations](docs/RESULTS-1.0.md)

| Choose | When you want to |
| --- | --- |
| **Safe** (default) | Keep the original, preview contents and extract selected files. |
| **Smart** | Compare space requirements and review a recommended mode. |
| **Max-Space** | Permanently remove eligible source data as verified output is saved. The Windows app deletes the remaining archive after final verification. |

## New in 1.0

- **Plan and resume.** Inspect the space simulator, queue multiple archives, set resource limits and diagnose interrupted jobs in Recovery.
- **Create and manage.** Build encrypted or split ZIP and 7z archives, browse entries, edit a ZIP copy and salvage verified files from damaged archives.
- **Handle large jobs.** Adaptive decoding, faster journal replay and support for up to 250,000 entries within the [documented limits](LIMITATIONS.md).
- **Choose your language.** English, [العربية](docs/screenshots/obsidian-ar.png), [Español](docs/screenshots/obsidian-es.png) and [Français](docs/screenshots/obsidian-fr.png). Some advanced messages use English.
- **Control updates.** Enable startup checks in Windows settings to see new stable GitHub releases. Choose when to download the MSI. ArcSafe verifies its published SHA-256 before launching setup.

[All changes since v0.2.6](docs/RELEASE-1.0.md) · [Security policy](SECURITY.md) · [Build provenance](docs/WINDOWS-RELEASE.md#build-provenance)

## Download and run

Choose a Windows x64 download from the [latest release](https://github.com/kai39x/ArcSafe/releases/latest).

- **ArcSafe-Windows-x64.msi** installs for your account without administrator permissions and adds ArcSafe to Start and the archive context menu.
- **ArcSafe-Windows-x64.zip** is the portable bundle. Unzip it and open **arcsafe-gui.exe**, or run **arcsafe.exe** from PowerShell.
- Both executables are also available separately. Verify the four downloads with **SHA256SUMS.txt**. The GUI needs an OpenGL-capable display driver. [Windows release process](docs/WINDOWS-RELEASE.md)

From a checkout of this repository, use one of these commands. The PowerShell installer checks the SHA-256 published by GitHub before installing for your account. WinGet uses the MSI and requires local manifests to be enabled. Scoop uses the portable ZIP. The WinGet and Scoop manifests currently reference the published `v1.0.0` release. The format table below describes the current source tree. [Windows package maintenance and provenance](docs/WINDOWS-RELEASE.md)

```powershell
.\install.ps1
winget install --manifest .\packaging\winget\k\Kai39x\ArcSafe\1.0.0 --scope user
scoop install .\bucket\arcsafe.json
```

On Windows, use **Browse** in **Extract** or drop one or more archives onto the window. Add files together or in several selections. Recognized volumes in the same folder share one output folder, such as `Holiday` for `Holiday.part1.rar` and `Holiday.part2.rar`. Choose a parent and rename individual folders as needed. **Safe** uses the queue. **Max-Space** and **Smart** review each archive in order and require separate confirmation for each source release.

For one archive, you can also enter its path. Choose a new output folder and run **Check archive and disk space**. If the check passes, select **Extract**. To continue a stopped job, open **Recovery** in the sidebar and select its journal. Use the sidebar to change the language. Expand the password, checksum and journal section in **Extract** to enter optional details. After the check, use **Edit options** to revise the plan. [Windows guide in Arabic](docs/WINDOWS-ar.md)

### New in v0.2.6

- Single compressed GZ, XZ, ZST and BZ2 files, with qualified NTFS release profiles.
- Extended format readers and eligible AR and ZIP/ZIP64 XZ Max-Space on NTFS.
- Filesystem capability detection and qualified ReFS EOF release for unencrypted Stored/Deflate ZIP/ZIP64. FAT32 and exFAT remain Safe-only.
- ReFS passed 40 guest hard-off recovery cases. See the [verification report](VERIFICATION_REPORT.md) for scope and measured space. Safe remains the factory default.

### New in v0.2.5

- Security and reliability: updated vulnerable dependencies, reread verified output before releasing source data, check trusted SHA-256 and SFV manifests, and reject damaged journals.
- Experimental NTFS hole punching and large-file streaming release verified interior ranges of eligible ZIP/ZIP64 and plain TAR, with durable restart checkpoints and 64/128/256 MiB targets. Solid 7z streaming supports verified LZMA2 resets and numbered split sets, with whole-block fallback.
- Adaptive Max-Space estimates peak space, chooses an eligible release strategy, adjusts batch targets and optionally waits for free space.
- Advanced RAR supports eligible split RAR Max-Space and Stored sparse/streaming profiles. Safe accepts complete explicitly located volume sets.
- Safe supports ZIP AES, ZipCrypto, 7z AES and encrypted RAR for supported layouts. Experimental ZIP AES Max-Space supports eligible single and numbered split ZIP/ZIP64 with authenticated members.
- Experimental compressed TAR Max-Space supports eligible gzip, bzip2, XZ and Zstandard units on local NTFS.

Safe remains the factory default. Experimental destructive profiles require explicit selection and Max-Space confirmation. The Windows NTFS lab completed 28 guest power-off cases for stages 23–26 and four actual disk-full cases, 29 RAR5 power-off cases, 40 ZIP AES cases and 44 compressed TAR cases. The recorded SHA-256, journal and allocation checks are linked in the [verification report](VERIFICATION_REPORT.md). Physical host/storage power loss remains untested.

### New in v0.2.3

- Max-Space now supports eligible unencrypted PKWARE split ZIP and ZIP64 (`.z01` + `.zip`) on fixed local Windows NTFS. Safe detects a complete set from any part and preserves every volume. [Split archive support](#supported-formats)
- Eligible unencrypted single-volume 7z, including Solid, can release NTFS allocation after every fully verified block. The lab checked resume and SHA-256 after Hyper-V guest power cuts. [NTFS lab](lab/ntfs/README.md)
- Independent Deflate ZIP/ZIP64 entries and eligible 7z blocks can decode in parallel. Set **Parallel decode workers** in the GUI or pass `--workers N` to `extract`. Safe and one worker are the defaults. Max-Space requires explicit confirmation. [Benchmarks and recovery checks](lab/performance/README.md)

### New in v0.2.2

- Persistent desktop preferences for disk reserve, conflicts, progress, language, appearance and Safe 7z decoding.
- **Extract here (keep archive)** in the app and an **ArcSafe** submenu in Windows Explorer.
- A per-user Windows installer, a portable ZIP, standalone executables and SHA-256 checksums.

### Desktop preferences

Open **Settings** and select **Save settings** to retain the extraction mode, language, progress, appearance and other preferences between launches. The factory default is Safe. You can choose Max-Space as your startup preference, with explicit confirmation still required before it can change the source. **Close progress details when extraction succeeds** hides the details and leaves the result and output button available. On Windows, preferences are stored in `%LOCALAPPDATA%\ArcSafe\settings.json`.

**Parallel decode workers** controls independent Deflate ZIP/ZIP64 entries and eligible 7z blocks in Safe and Max-Space. The CLI uses `--workers N` on `extract`. One worker is the default. Resume takes the count from the journal. [Performance results](lab/performance/README.md)

Select **Extract here (keep archive)** to extract beside the source in Safe mode. Existing directories can be reused. A conflict stops extraction by default. With **Use a new folder**, ArcSafe can use a fresh sibling folder. Incomplete journals can be opened in **Recovery**.

For Safe extraction into an existing folder, choose the conflict policy for the current job in **Extract** or set the default in **Settings**. Options include **Replace**, **Skip** and **Keep both**. Keep both selects a free name such as `name (2).ext`, and the app asks for confirmation before replacing existing files. Max-Space has a **Verify all checksums before cutting** option.

### New in v0.2.0

- Browse for the archive, output folder and journal from the app. Open the output folder after extraction, or resume a stopped job from the local recent list.
- Check archive integrity without extracting. Preview and select members, list them from the CLI, or copy the selection into Explorer by dragging.
- Review Max-Space requirements and measured space recovered. Safe can read supported split ZIP, ZIP64, 7z and RAR sets. Max-Space can reclaim ZIP and ZIP64 parts on local NTFS after confirmation, including numbered and PKWARE sets.
- Enable Explorer commands from Settings and optionally sign Windows release builds with SignTool. The release downloads include the portable ZIP, both executables and a SHA-256 manifest.

### Windows Explorer context menu

The installer enables the submenu for your account. In the portable app, open **Settings** and select **Enable Explorer commands**. In Windows 11, right-click an archive and select **Show more options**, then open the **ArcSafe** submenu.

1. **Check archive and disk space** opens the preflight report in Safe mode.
2. **Extract (Max-Space)** opens the space report in Max-Space mode. Starting extraction requires explicit confirmation before the archive can be cut.
3. **Extract (Safe)** checks the archive and starts eligible unencrypted jobs in a new sibling folder named `<archive-name>.extracted`.
4. **Extract here** opens Safe preflight for the archive's folder. Review the result and select **Extract** to start.
5. **Extract to folder…** opens a folder picker. Select the parent for `<archive-name>.extracted`, then review the preflight in your preferred mode.
6. **Extract here (keep archive)** checks the archive and starts eligible unencrypted jobs beside the source in Safe mode.

Select **Enable Explorer commands** again after upgrading from the standalone menu entries or moving the portable executable. Use **Remove Explorer commands** in Settings to remove the submenu.

### Selective extraction

Preview and select members in Safe mode for any archive supported by Safe, including supported split sets. On Windows, choose **Prepare selection to drag** and drag **Drag to Explorer** into the target folder. The staged copy keeps the selected files' archive-relative paths.

```powershell
.\arcsafe.exe list .\sample.zip --json
.\arcsafe.exe plan .\sample.zip -o .\out --select 'docs/' --select 'readme.txt'
.\arcsafe.exe extract .\sample.zip -o .\out --select 'docs/' --select 'readme.txt'
```

`--select` accepts exact archive paths and includes all descendants of each selected folder. Use `/` between components. ArcSafe records the selection in the journal for resume.

The Windows 11 Explorer drag-out test matched the CLI output and preserved the source ZIP. [Test report and SHA-256 digests](lab/selective/results/2026-12-04/README.md)

## Safe, Max-Space and Smart

- **Safe** is the factory default in both interfaces. ArcSafe opens the original read-only and checks files before publishing them without replacing existing files.
- **Max-Space** extracts, verifies and publishes one entry at a time, then permanently truncates the part of the original it no longer needs. It requires explicit confirmation. Keep a backup if you need the complete original, and keep the source path, output and journal together for recovery.
- **Smart** checks the format, layout, filesystems and free space. It chooses Safe whenever Safe can finish and proposes standard Max-Space only when Safe is short of space and the existing Max-Space checks approve a plan that can reclaim space. Review the reason and space estimate in preflight. Confirm source changes separately when Max-Space is proposed. For eligible Deflate ZIP files, a short source read sample tunes the number of decode workers. [Smart limits](LIMITATIONS.md#smart-extraction-stage-38)
- On Windows, Max-Space accepts verified, unencrypted ZIP and ZIP64 ranges using Stored, Deflate, Deflate64, Bzip2, LZMA or Zstandard. This includes eligible numbered and PKWARE sets. It also supports plain contiguous TAR, eligible Solid and non-solid 7z including numbered sets, and eligible non-solid RAR. RAR volume release and Stored RAR interior release are experimental opt-in profiles. The source, output and journal must share a fixed local NTFS volume. The account must be able to write and synchronize the required directories.
- For Solid 7z, preflight shows the peak required for the job and the estimated free space needed by its most space-demanding block before it can release space. [Format limits](LIMITATIONS.md)
- Linux Max-Space supports selected local filesystems. macOS provides Safe. [Full limitations](LIMITATIONS.md)

For a split archive, select any part in the same folder. Safe preserves the parts. New Max-Space jobs remove fully consumed trailing volumes after recording the cut, and retain the shortened first volume for recovery during extraction. The Windows GUI deletes it after verification. The CLI keeps it. Resume with the journal, even after the part originally selected has been removed. Older split ZIP journals keep their original zero-length part names.

## Legacy Game reports

The `--mode game` CLI option remains available for existing Game workflows. Use the regular Max-Space option in the GUI for automatic release planning. The CLI continues to accept `arcsafe extract game.zip.001 -o Game --mode game` and existing Game journals.

For a Game journal, ArcSafe rereads the outputs and compares their sizes and BLAKE3 fingerprints to the journal. The report lists Windows executables recognized by their PE signatures and the likely game folder. Regenerate it with `arcsafe game-report Game.arcsafe-journal -o game-report.json`.

To sample a large archive, preview and select complete files or repeat `--select MEMBER` on the CLI. Selection uses Safe. Some codecs, including the split RAR stream, may decode skipped entries without writing them to disk.

## Recovery Center

Open **Recovery** to review unfinished local jobs and find additional journals in a chosen folder. ArcSafe checks the retained archive, verifies each previously published output and lists files needed to resume. You can save a JSON diagnostic report, back up and repair an incomplete journal tail, or restore complete retained members into a new archive. The CLI exposes `recovery diagnose`, `recovery repair`, and `restore`.

After an interrupted Max-Space truncation of an unencrypted, single-part ZIP or ZIP64 on NTFS, Windows can show the previous archive length with changes in the tail already authorized for removal. ArcSafe checks the fingerprints of the entire retained prefix and verifies the size and fingerprint of the published output against the journal. Resuming the cut still requires Max-Space confirmation.

## Extraction Queue

On Windows, open **Queue** to add Safe extraction jobs. The queue saves paths locally. Pause a worker at an extraction checkpoint, then requeue the job to resume from its journal. You can set CPU, memory, archive-read and output-write limits for each worker. Parallel jobs require disjoint disk numbers for the archive parts, output and journal. After every job succeeds you can close ArcSafe or explicitly arm a cancellable Windows shutdown.

## Space Simulator

Run **Check archive and disk space** on the Extract screen. **Space Simulator** shows the estimated free space at the start, at its lowest point, and at completion. Move across the chart to inspect the modeled writes and any source release that preflight can credit. Smart displays the timeline for its recommended engine.

Use `arcsafe plan sample.zip -o unpacked --mode smart --simulate` for the timeline as a table. The output-space shortfall includes the 8 MiB planning margin and any requested keep-free amount. [Simulation limits](LIMITATIONS.md#space-simulator-stage-39)

## CLI quick start

```powershell
.\arcsafe.exe plan .\sample.zip -o .\unpacked --keep-free 512MiB
.\arcsafe.exe extract .\sample.zip -o .\unpacked --keep-free 512MiB
.\arcsafe.exe status .\unpacked.arcsafe-journal --verify-json
.\arcsafe.exe resume .\unpacked.arcsafe-journal
```

Set **Keep free space** in the GUI or pass `--keep-free` to CLI preflight and extraction. ArcSafe budgets its output and journal writes above this floor and adds the usual 8 MiB output margin during preflight. Resume uses the value stored in its journal. Other processes can still consume free space on the same volume.

For Max-Space, add `--mode max-space` to preflight and extraction. Add `--yes` to extraction and resume to confirm truncation. Use `arcsafe --help` for the remaining commands.

Pass `--mode smart` to `plan` and `extract` to review and use the recommended engine. If the reviewed plan calls for Max-Space, pass `--yes` after deciding to allow source changes. Resume uses the concrete engine recorded in the journal.

### Encrypted archives

Safe supports ZIP AES and ZipCrypto, 7z AES, and encrypted RAR4/RAR5, including supported complete multi-volume sets and encrypted 7z/RAR headers. Enter the password before preflight, preview, integrity checking or resume. The CLI reads the exact bytes of `--password-file`. On Windows, explicitly saving a verified password in the GUI or with `remember-password` stores it in the current user's Windows Credential Manager. Use `--use-saved-password` to retrieve it, or `forget-password` to remove it. Passwords are excluded from journals and settings.

Experimental `--encrypted-zip` (the ZIP AES option in the GUI) enables Max-Space for eligible AES Stored/Deflate ZIP and ZIP64, including numbered `.zip.001` sets, on fixed local NTFS. Every member is authenticated before the first cut and retained members are authenticated again on resume. ZipCrypto, encrypted PKWARE `.z01` sets, 7z AES and encrypted RAR remain Safe-only. The portable Release CLI passed 40 Hyper-V power-off and resume cases across all four tested AES ZIP layouts using an ordinary account. The first recorded cut returned 3,100,672 bytes of source allocation in each layout. [Per-boot evidence](lab/ntfs/results/stage28-powerloss-34b356f252064dad901427833efcebe1/README.md) · [Limits](LIMITATIONS.md)

```powershell
.\arcsafe.exe verify .\secret.7z --password-file .\password.txt
.\arcsafe.exe extract .\secret.7z -o .\unpacked --password-file .\password.txt
.\arcsafe.exe remember-password .\secret.zip --password-file .\password.txt
.\arcsafe.exe verify .\secret.zip --use-saved-password
.\arcsafe.exe forget-password .\secret.zip
```

```powershell
.\arcsafe.exe extract .\sample.zip -o .\existing --skip-existing
.\arcsafe.exe extract .\sample.zip -o .\existing --replace --journal .\second-run.journal
.\arcsafe.exe extract .\first.zip .\second.7z -o .\batch
.\arcsafe.exe extract .\fixture.zip -o .\unpacked --mode max-space --verify-first --yes
.\arcsafe.exe restore .\unpacked.arcsafe-journal -o .\retained.zip
```

For several archives, `-o` is an existing parent folder. ArcSafe checks space immediately before each job, creates `<archive-name>.extracted`, and stops at the first error. `--verify-first` decodes and verifies the full archive before a new Max-Space job writes its journal or cuts the source. It refuses archives without checksums for all payload data. `restore` reads a Max-Space journal and its verified remaining source bytes to produce a separate archive. The destination suffix selects the output format. Native ZIP/ZIP64 restoration rebuilds the local and central headers from the journal, preserving compressed payloads byte-for-byte. Native TAR, AR, independent RAR4/5 and eligible compressed TAR groups preserve their retained bytes and restore framing where required. Use `.zip` for the legacy Stored ZIP conversion of other eligible layouts. [Restore limits](LIMITATIONS.md#advanced-restore-stage-33).

### Source checksums

Supply a trusted SHA-256 digest with `--sha256` (64 hexadecimal digits), or a checksum file with `--checksum-file`. The GUI's **SHA-256 or checksum file (optional)** field accepts either input, including when extracting a selection. Both Safe and Max-Space check the original archive bytes during preflight and again before starting extraction. A mismatch stops the operation before any output, journal or cut.

```powershell
.\arcsafe.exe plan .\sample.zip -o .\unpacked --checksum-file .\SHA256SUMS.txt
.\arcsafe.exe extract .\sample.zip -o .\unpacked --checksum-file .\sample.sfv
```

Checksum files use UTF-8 and are limited to 1 MiB. SHA-256 files use the usual hash followed by filename (with an optional `*`), and `.sfv` files use the filename followed by eight hexadecimal CRC32 digits. Names must match the actual archive basenames. Every physical part of a split archive needs its own checksum, even when starting from the middle. Use a manifest for split sets or batch extraction. Missing, duplicate or malformed entries stop verification. SFV detects accidental corruption. Obtain SHA-256 values from a trusted source. Resume uses the journal's existing source and output fingerprints.

### Automatic Max-Space (stage 41)

Safe remains the default. On Windows, choosing Max-Space compares applicable EOF and streaming profiles and uses the qualified plan with the lower modeled peak. The plan lists the concrete release strategy, source allocation, output allocation, largest indivisible write, journal budget and expected release. Use `--eof-only` to review ordinary truncation explicitly. `--stream` accepts 16, 32, 64, 128, or 256 MiB, or `auto`. A compressed stream can restart only at a verified format boundary. A supplied password enables review of the qualified ZIP AES profile, which authenticates the retained members before allowing any release.

```powershell
.\arcsafe.exe plan .\sample.zip -o .\out --mode max-space --simulate
.\arcsafe.exe extract .\sample.zip -o .\out --mode max-space --yes
```

Reviewed profiles use the existing journal and resume command. Source allocation is released only after the corresponding verified output or staging bytes are durable. Keep the staging file and journal until completion. See the [qualification matrix](VERIFICATION_REPORT.md#phase-41--extreme-max-space).

### Experimental advanced RAR (stage 27)

Select any part of a complete `.part1.rar` or `.rar` + `.r00` set. Safe keeps every part intact. If parts are in different folders, use **Add RAR volumes** in the Windows GUI, or repeat `--rar-part` for every other part in the CLI. The complete explicit set is required. `list`, `verify`, `plan`, `extract` and selective Safe extraction accept these paths. Resume uses the recorded paths from the journal. Explicitly located sets use a separate output folder.

Automatic Max-Space checks independently decodable, unencrypted, non-solid RAR4 and RAR5/7 volume sets on local NTFS. `--rar-split` explicitly selects the experimental split RAR profile. It verifies original and independent member decoding before the first cut, then removes fully consumed trailing parts after each durable cut record. All parts, output and journal must share one fixed NTFS volume. Max-Space still requires confirmation. Solid RAR remains Safe-only.

Numbered sets such as `Game (1).rar`, `Game (2).rar`, and so on also work with this option. For a sufficiently large Stored file that spans volumes, ArcSafe writes and verifies restartable batches and releases the aligned source ranges before the file finishes. Keep both the journal and the staging file to resume. Consumed volumes are deleted after publication and the recorded cut. Compressed RAR members still release only after the whole member is published.

```powershell
.\arcsafe.exe plan '.\Sample (2).rar' -o .\out --mode max-space --details
.\arcsafe.exe extract '.\Sample (2).rar' -o .\out --mode max-space --yes
.\arcsafe.exe resume .\out.arcsafe-journal --yes
# A distributed two-volume set in Safe mode:
.\arcsafe.exe extract "C:\archives\sample.part1.rar" -o "C:\unpacked" --rar-part "D:\parts\sample.part2.rar"
```

For a single-volume Stored RAR, `--hole-punch` releases aligned interior payload ranges after publication, and `--stream=64` can release verified batches of a large file before its extraction completes. The explicitly selected profiles passed 29 Hyper-V guest power-off and resume cases on Windows Server 2025 with generated RAR5 archives and an ordinary account. At the first recorded 64 MiB streaming checkpoint, 65,998,848 bytes of source allocation remained released after cold boot. RAR4-specific guest power-loss tests remain pending. [Design and verification](ARCHITECTURE.md#advanced-rar-stage-27) · [Per-boot results](lab/ntfs/results/stage27-powerloss-bb7abe94a15a47089958f1326a12fed8/README.md) · [Limits](LIMITATIONS.md)

### Experimental NTFS hole punching

The CLI can release aligned interior payload ranges of eligible single-volume Stored ZIP/ZIP64 or plain TAR after each whole member is verified and published. This preserves the archive's logical size and modifies its contents. The option requires explicit Max-Space confirmation. The journal records the ranges and measured physical allocation release. Space estimation budgets the full output. The later guest matrix passed seven Stored ZIP power-off cases and an actual disk-full recovery test.

```powershell
.\arcsafe.exe plan .\generated.zip -o .\unpacked --mode max-space --hole-punch --details
.\arcsafe.exe extract .\generated.zip -o .\unpacked --mode max-space --hole-punch --yes
.\arcsafe.exe resume .\unpacked.arcsafe-journal --yes
```

[Sparse release protocol](ARCHITECTURE.md#experimental-ntfs-sparse-release-stage-23) · [Limitations](LIMITATIONS.md)

### Experimental large-file streaming

On local NTFS, the CLI can stream eligible Stored/Deflate ZIP/ZIP64 and plain TAR members, synchronizing verified partial output before releasing consumed ranges of the same member. `--stream` chooses a 64, 128 or 256 MiB target from the member size and usable preflight free space after reserves. Use `--stream=64`, `--stream=128` or `--stream=256` to choose a target explicitly. Deflate checkpoints occur at actual block boundaries, which can exceed the target. Resume reconstructs the decoder using the saved input position, output position and up to 32 KiB of already verified output. Keep the staging directory and journal for recovery. The later guest matrix passed seven ZIP Deflate power-off cases and actual disk-full recovery.

```powershell
.\arcsafe.exe plan .\generated.zip -o .\unpacked --mode max-space --stream=64 --details
.\arcsafe.exe extract .\generated.zip -o .\unpacked --mode max-space --stream=64 --yes
.\arcsafe.exe resume .\unpacked.arcsafe-journal --yes
```

[Streaming protocol](ARCHITECTURE.md#experimental-large-file-streaming-stage-24)

### Experimental Solid 7z streaming

Use the same `--stream` option for eligible unencrypted 7z and numbered `.7z.001` sets on local NTFS. ArcSafe detects full LZMA2 dictionary resets at member boundaries and verifies independent decoding against the original block decoder before allowing interior release. Each interval is published and synchronized before its aligned compressed ranges are released. Resume starts at a verified reset. Blocks without suitable validated points use the whole-block decoder and release after that block is complete. The physical volume lengths and names are preserved. Seven split Solid 7z guest power-off cases and actual disk-full recovery passed.

```powershell
.\arcsafe.exe plan .\generated.7z -o .\unpacked --mode max-space --stream --details
.\arcsafe.exe extract .\generated.7z -o .\unpacked --mode max-space --stream --yes
.\arcsafe.exe resume .\unpacked.arcsafe-journal --yes
```

[Solid streaming protocol](ARCHITECTURE.md#experimental-solid-7z-streaming-stage-25)

### Adaptive space engine

Enable the experimental **Adaptive Max-Space** option in Settings or use `--adaptive` in the CLI. Preflight compares the conservative peak additional allocation for truncation and eligible NTFS sparse streaming, reports both estimates and selects the lower-cost supported strategy. Split truncation accounts for cluster rounding on each physical volume and credits eligible allocation release when the original parts are fully allocated. ZIP/TAR streaming indexes verified restart points with a 16 MiB target and groups them into batches targeting 16, 64, 128 or 256 MiB using current free space after reserves. Natural compression boundaries can require larger batches. Solid 7z keeps its verified interval boundaries.

Enable **Wait for disk space** or `--wait-for-space` to pause on insufficient space, including a configured `--keep-free` floor, and retry when space is available. The journal retains the selected strategy and waiting policy. The engine reopens and checks the journal, source and verified output when retrying an interrupted job. Safe is the default; destructive extraction requires explicit confirmation. Adaptive sparse release remains experimental. Seven adaptive grouped streaming guest power-off cases and actual full-volume waiting/recovery passed.

```powershell
.\arcsafe.exe plan .\generated.zip -o .\unpacked --mode max-space --adaptive --details
.\arcsafe.exe extract .\generated.zip -o .\unpacked --mode max-space --adaptive --wait-for-space --yes
.\arcsafe.exe resume .\unpacked.arcsafe-journal --yes
```

[Adaptive protocol](ARCHITECTURE.md#adaptive-space-engine-stage-26)

CLI exit codes are `0` success, `1` other error, `2` argument syntax, `3` insufficient space, `4` corruption or checksum mismatch, `5` missing or invalid password, `6` unsupported or insufficient checksum coverage, and `7` destination or journal conflict. `plan` and `--dry-run` print preflight refusals in their reports.

## ArcSafe Pack (stage 35)

Open **Pack**, add or drop files and folders, and choose a new ZIP or 7z destination outside the selected folders. Select compression level 0 (store) through 9. The default is 5. ArcSafe keeps the originals and verifies the archive before publishing it.

```powershell
.\arcsafe.exe pack .\Documents .\notes.txt -o .\backup.zip --level 6
.\arcsafe.exe pack .\Documents -o .\backup.7z --level 7 --password-file .\password.txt --part-size 100MiB
.\arcsafe.exe extract .\backup.7z.parts\backup.7z.001 -o .\unpacked --password-file .\password.txt
```

Enable **Encrypt with AES-256** in Pack or use `--password-file` in the CLI. 7z encrypts the archive headers, including member names. ZIP encrypts file contents while member names remain visible. The CLI reads the exact password file bytes, including trailing spaces or line endings. Use UTF-8 for 7z.

Split output uses numbered byte volumes in a new `<archive>.parts` directory. Keep all parts together and open `.001` in ArcSafe or 7-Zip. Pack needs room to stage the complete archive and its parts on the destination volume. [Pack limitations](LIMITATIONS.md#arcsafe-pack-stage-35)

### Max-Space Pack (stage 36)

Max-Space Pack compresses regular files from one folder on fixed local Windows NTFS into separate ZIP batches. It verifies each batch against the originals and records the authorization before releasing the originals. Safe Pack remains the default. Max-Space Pack requires explicit deletion confirmation at start and resume. Batches whose ZIP uses as much disk allocation as their originals leave the originals in place.

```powershell
.\arcsafe.exe pack-max start .\one.txt .\two.txt --job .\pack-job --batch-size 256MiB --yes
.\arcsafe.exe pack-max status .\pack-job
.\arcsafe.exe pack-max resume .\pack-job --yes
.\arcsafe.exe pack-max restore .\pack-job -o .\recovered
```

The job folder must be new and beside the input files. The GUI can pause at the next checkpoint. Keep the job folder and all its ZIP batches. Restore copies the files from authorized batches into a new sibling folder and keeps the archives. The fixed local Windows NTFS profile passed seven Hyper-V guest hard-off cases. [Max-Space Pack limits](LIMITATIONS.md#max-space-pack-stage-36)

## Archive Manager (stage 37)

Open **Manage** to browse supported archives, search member names, sort by name, size or date, and open text or hexadecimal previews in the app. The ZIP and plain TAR catalogues show available dates, Unix permissions and link types. TAR link targets and ZIP symbolic-link data can be inspected without following them.

```powershell
.\arcsafe.exe manage list .\archive.zip --find docs --sort size --descending
.\arcsafe.exe manage preview .\archive.zip docs/readme.txt
.\arcsafe.exe manage edit .\archive.zip -o .\updated.zip --add .\notes.txt --remove obsolete.txt
.\arcsafe.exe manage unpack .\archive.zip -o .\expanded --nested
```

**Edit ZIP copy** adds regular files at the root and removes exact selected entries from a new unencrypted standalone ZIP or ZIP64. The source is preserved. Managed extraction publishes a new folder and can automatically expand nested ZIP/ZIP64 and plain TAR beside their archived files. A TAR hard link to a regular file in the same archive becomes a verified independent copy. Other links require explicit permission to skip. [Limits and metadata coverage](LIMITATIONS.md#archive-manager-stage-37)

## Archive salvage (stage 34)

Use the Salvage screen or the read-only CLI scan to identify verified, corrupt, missing, unsafe and unsupported members of a single-volume ZIP/ZIP64.

```powershell
.\arcsafe.exe salvage .\download.zip
.\arcsafe.exe salvage .\download.zip -o .\rescued --skip-damaged
```

A complete central directory allows checking later members even if an earlier payload or local header is damaged. When the directory is missing, ArcSafe follows consecutive local records and verifies known-size members or complete Deflate streams with matching data descriptors. Review the JSON report and explicitly approve skipping damaged or unknown members before recovering files. Recovery creates a new destination and writes `.arcsafe-salvage.json` with individual outcomes, a source SHA-256, and verified member BLAKE3 hashes. It preserves the damaged source. Unknown later members are reported as an incomplete inventory. [Salvage limitations](LIMITATIONS.md#archive-salvage-stage-34)

## Filesystem support (stage 32)

Run `arcsafe doctor <directory>` or review the preflight report to see the detected filesystem, per-file size limits, and qualified truncation and sparse-release capabilities. Safe extraction and resume were tested on exFAT, FAT32 and ReFS (Dev Drive) on Windows. FAT32 rejects selected files exceeding 4,294,967,295 bytes before extraction. The existing NTFS and Linux release protocols remain eligible for their supported archive layouts. ReFS on a fixed local volume also supports the EOF release profile for ordinary single-volume, unencrypted ZIP/ZIP64 with Stored/Deflate regular-file entries. Forty Hyper-V guest hard-off and resume cases passed on Windows Server 2025. ReFS space reclamation can be deferred, so planning requires enough space for the outputs without crediting future release. FAT32 and exFAT use Safe in the normal build. APFS and Linux capability detection are implemented; the new paths were not runtime-tested on those platforms in this phase. [Filesystem limits](LIMITATIONS.md#filesystem-capabilities-stage-32)

## Supported formats

| Format | Safe | Max-Space |
| --- | --- | --- |
| ZIP and ZIP64, unencrypted | Yes, including PPMd and XZ | Verified independent ranges. Windows supports Stored, Deflate, Deflate64, Bzip2, LZMA, Zstandard and single-volume XZ. Linux supports Stored and Deflate. |
| Self-extracting ZIP (`.exe`) | Yes, as archive data; the executable is never run | Safe only for executable prefixes |
| ISO 9660 / Joliet and UDF | Supported read-only directory and file layouts | Safe only |
| AR | Short names, GNU and BSD long names | Contiguous short-name regular members on local fixed Windows NTFS |
| DEB / RPM | DEB container members; RPM v4 CPIO payloads with supported compression | Safe only |
| Standalone LZ4 / Brotli (`.lz4`, `.br`) | Single standard LZ4 frame or Brotli stream | Safe only |
| 7z PPMd, LZ4 and Brotli | Supported decoder profiles | Safe only |
| Encrypted ZIP and ZIP64 | AES and ZipCrypto, including numbered and PKWARE sets | Experimental opt-in AES Stored/Deflate on fixed local Windows NTFS, single or numbered set. |
| Encrypted 7z and RAR | AES, supported encrypted headers and complete multi-volume sets | Safe only. |
| Plain TAR | Regular files and directories | Linux and fixed local Windows NTFS, for contiguous layouts with payload fingerprints |
| tar.gz, tar.xz, tar.zst, tar.bz2 | Yes | Experimental `--hole-punch` on fixed local Windows NTFS; complete checksummed compression streams/frames at TAR entry boundaries. |
| Standalone .gz, .xz, .zst, .bz2 (stage 30 source) | Yes, one decoded file | Experimental `--hole-punch` on fixed local Windows NTFS; independent checksummed units, with a whole-file fallback for a single unit. |
| Non-solid, unencrypted 7z | Yes | Linux or fixed local Windows NTFS, independently decodable and checksummed streams |
| Solid, unencrypted 7z | Yes | Fixed local Windows NTFS, eligible single-volume archives, one cut per verified block |
| Unencrypted RAR | Supported single-volume members | Fixed local Windows NTFS, eligible non-solid single-volume RAR4 and RAR5/7 with CRC32 per file. One cut per file; experimental Stored sparse/streaming release. |
| Numbered ZIP / ZIP64 (`.zip.001`) | Supported. Select any part in the same folder. | Fixed local Windows NTFS, with the qualified codec and range checks; XZ remains Safe |
| PKWARE ZIP / ZIP64 (`.z01` + `.zip`) | Supported. Select any part in the same folder. | Fixed local Windows NTFS, with the qualified codec and range checks and with the central directory and end records on the final `.zip`; XZ remains Safe |
| Split 7z (`.7z.001`, `.7z.002`, …) | Supported for complete sets, including AES. | Fixed local Windows NTFS, for eligible unencrypted Solid and non-solid blocks |
| RAR volumes (`.part1.rar`, `.rar` + `.r00`) | Complete RAR4/RAR5 sets with volume end records, including encrypted sets and explicitly located parts. | Experimental `--rar-split`, unencrypted non-solid independent members on one local NTFS volume. |

**RAR licensing.** ArcSafe decodes RAR with the independent Rust `rars` library (Apache-2.0). ArcSafe does not bundle or link RARLAB's UnRAR code or binaries. RARLAB's terms restrict using or reverse-engineering UnRAR to recreate the proprietary RAR compressor. [rars source and license](https://github.com/bitplane/rars) · [RARLAB license](https://www.rarlab.com/license.htm)

### Extended formats (stage 31)

ISO 9660/Joliet and physical-partition UDF images expose their regular files and directories without mounting the image. AR exposes ordinary members including GNU/BSD names; DEB exposes its package members, such as `control.tar.*` and `data.tar.*`. RPM exposes supported regular CPIO payload files without installing the package or running scripts. LZ4 and Brotli expose one decoded file. Self-extracting ZIP files are read as ZIP data. Unicode filenames use the declared encoding and Windows component limits are measured in UTF-16 code units.

Safe remains the default. Stage 31 adds tail truncation for simple AR layouts and single-volume ZIP/XZ on fixed local Windows NTFS. Other new layouts remain Safe. Container checks without a payload checksum report unverified integrity and compare payloads to a BLAKE3 baseline from preflight. [Detailed limits](LIMITATIONS.md#extended-formats-stage-31) · [Verification](VERIFICATION_REPORT.md)

The stage 31 portable Release CLI passed 60 Hyper-V hard-power-off and resume cases, 20 each for AR, ZIP/XZ and ZIP64/XZ. At the first recorded cut, 2,097,152 bytes of source allocation remained released after reboot for every profile. All output, retained source and journal SHA-256 checks passed. [Guest evidence](lab/ntfs/results/stage31-powerloss-cd6486ca6f03434c8d2bc9094e2f02cb/README.md)

Safe streams compressed TAR directly to the output without an intermediate TAR file. Experimental Max-Space `--hole-punch` supports gzip members, bzip2 streams, checksummed XZ streams and checksummed Zstandard frames. ArcSafe groups units that cross TAR entries, verifies the original stream and independently verifies each restart group before punching aligned ranges from the beginning of the archive. A single compression stream may require the whole output before release. Keep the journal and output to resume; the archive retains its logical length. The Windows NTFS Release CLI passed 52 generated local cases, including 40 process interruptions and resumes, followed by 44 Hyper-V guest hard-power-off and resume cases using an ordinary account. The first recorded multi-unit release survived reboot with 2,035,712 bytes for gzip, XZ and Zstandard, and 2,064,384 bytes for bzip2. [Guest evidence](lab/ntfs/results/stage29-powerloss-5f96d01184ef46bea9be350c07557595/README.md) · [Local results](lab/ntfs/results/stage29-compressed-tar-ntfs-release/README.md) · [Limits](LIMITATIONS.md#space-reclamation-in-compressed-tar)

```powershell
.\arcsafe.exe plan .\sample.tar.gz -o .\unpacked --mode max-space --hole-punch --details
.\arcsafe.exe extract .\sample.tar.gz -o .\unpacked --mode max-space --hole-punch --yes
```

### Single compressed files (stage 30)

Extract standalone gzip, XZ, Zstandard and bzip2 files directly, including compressed ISO/IMG images and backups. ArcSafe removes the compression suffix from the selected filename and exposes one regular payload in preview. Safe preserves the source. Explicit TAR names retain TAR extraction, and recognizable USTAR headers preserve earlier TAR aliases.

For Max-Space, select **Compressed file / TAR hole punching (experimental)** in the GUI or use the CLI commands below. The engine indexes verified independent compression units, synchronizes and rereads the staged decoded prefix, records its authorization in the journal, and releases only consumed aligned source ranges. A single compression unit requires its full decoded output before release. Keep the private staging file and journal until completion. Unsupported or checksumless layouts remain Safe-only.

```powershell
.\arcsafe.exe extract .\disk.img.gz -o .\unpacked
.\arcsafe.exe plan .\disk.img.gz -o .\unpacked --mode max-space --hole-punch --details
.\arcsafe.exe extract .\disk.img.gz -o .\unpacked --mode max-space --hole-punch --yes
.\arcsafe.exe resume .\unpacked.arcsafe-journal --yes
```

The portable Release CLI passed 64 Hyper-V guest hard-power-off and resume cases, 16 per codec, as an ordinary Windows NTFS guest user. After the first recorded release, 2,035,712 bytes of source allocation remained released for GZ/XZ/ZST and 2,064,384 for BZ2. The host verified the staged prefix or published output, retained source and journal after each cold boot, then matched the final output SHA-256. [Per-boot evidence](lab/ntfs/results/stage30-powerloss-d2c40ed42b8b45f28bec67a0ab72f0d8/README.md)

Read the [limitations](LIMITATIONS.md#single-compressed-files-stage-30) and [verification report](VERIFICATION_REPORT.md).

## Build and verification

Rust 1.93 or later and a native toolchain are required. For Windows x64, use the MSVC toolchain, C++ Build Tools and Windows SDK.

```powershell
cargo test --locked --workspace
cargo clippy --locked --workspace --all-targets -- -D warnings
cargo fmt --all --check
cargo deny --locked check advisories licenses sources
$env:RUSTFLAGS = '-C target-feature=+crt-static'
cargo build --locked --release --workspace --target x86_64-pc-windows-msvc
```

The binaries are in `target\x86_64-pc-windows-msvc\release`. The Linux desktop uses X11 or Wayland and OpenGL. [Windows packaging and optional signing](docs/WINDOWS-RELEASE.md)

CI runs the workspace tests, Clippy and formatting checks on Ubuntu, Windows and macOS for pushes and pull requests. The dependency job checks the locked graph against RustSec and the project license and source policy. A matching `v*` tag adds GitHub build provenance for the checked Windows release files after CI passes. [CI configuration](.github/workflows/ci.yml) · [Verify provenance](docs/WINDOWS-RELEASE.md#build-provenance)

Use `cargo deny --locked list` for the dependency license inventory and `cargo update --dry-run` to see available updates within the declared constraints.

Windows validation covered Safe and Max-Space on generated ZIP and ZIP64. The NTFS lab recorded 20 single-volume Release CLI guest power-off and resume cases and a first-cut GUI case per format. For both numbered and PKWARE sets it recorded 24 Release CLI guest power-off and resume cases per layout across two cuts, and measured the space returned at each cut. [Lab results](lab/ntfs/README.md) · [Architecture](ARCHITECTURE.md) · [Security](SECURITY.md)

## Performance on Windows

The revised Phase 43 engine verifies staged chunks and reconstructs the whole-member digest on resume. [Serial comparisons and checkpoint results](docs/RESULTS-1.0.md#performance-engine-20)

The Phase 43 engine accepts up to 250,000 entries within the existing name and journal size budgets. With multiple workers enabled, eligible ZIP Deflate and independent 7z decode batches adjust their width to observed read and decode times. The configured worker count is the ceiling. Journal replay reads ahead in 64 KiB blocks, and each appended record retains its synchronization point. [Phase 43 measurements](docs/RESULTS-1.0.md#performance-engine-20)

Measured on 15 December 2026 with the x64 Release CLI built using Rust 1.100.0. Each archive held 12 generated files totalling 72 MiB. Figures are medians of five runs per worker count with alternating run order. Timing covers preflight, decode, writing and journal synchronization, plus truncation in Max-Space. Source copies and SHA-256 checks were outside the timer. The OS disk cache was left in its normal state. [Raw timings](lab/performance/results/2026-12-15-stage20/timings.csv) · [CLI and fixture hashes](lab/performance/results/2026-12-15-stage20/report.json)

| Dataset and mode | 1 worker | Parallel workers | Test machine |
| --- | ---: | ---: | --- |
| ZIP64 Deflate, Safe | 0.426 s | 0.390 s (4) | Intel Core i5-12400F (6 cores, 12 threads), 31.8 GiB visible RAM, Lexar NM620 NVMe on NTFS, Windows 11 Pro build 26200 |
| ZIP64 Deflate, Max-Space | 0.741 s | 0.717 s (4) | Intel Core i5-12400F (6 cores, 12 threads), 31.8 GiB visible RAM, Lexar NM620 NVMe on NTFS, Windows 11 Pro build 26200 |
| 7z Solid LZMA2, Safe | 0.981 s | 0.689 s (2) | Intel Core i5-12400F (6 cores, 12 threads), 31.8 GiB visible RAM, Lexar NM620 NVMe on NTFS, Windows 11 Pro build 26200 |
| 7z Solid LZMA2, Max-Space | 1.247 s | 0.921 s (2) | Intel Core i5-12400F (6 cores, 12 threads), 31.8 GiB visible RAM, Lexar NM620 NVMe on NTFS, Windows 11 Pro build 26200 |

Licensed under [MIT](LICENSE-MIT) or [Apache-2.0](LICENSE-APACHE), at your option.
