<p align="center">
  <img src="crates/gui/assets/arc-obsidian.png" width="96" alt="ArcSafe archive arc">
</p>

<h1 align="center">ArcSafe</h1>

<p align="center">Extract archives locally. Check disk space first. Resume from a saved checkpoint.</p>
<p align="center">
  <a href="README.ar.md">العربية</a> ·
  <a href="https://github.com/kai39x/ArcSafe/releases/latest">Download for Windows x64</a> ·
  <a href="LIMITATIONS.md">Format and platform limits</a>
</p>

![ArcSafe Obsidian extraction screen in English with Safe selected](docs/screenshots/obsidian-en.png)

The Obsidian desktop app has English and Arabic controls. The desktop and CLI use the same Rust engine. Archive contents stay on your machine and ArcSafe has no telemetry. [Arabic screenshot](docs/screenshots/obsidian-ar.png)

## Download and run

Choose a Windows x64 download from the [latest release](https://github.com/kai39x/ArcSafe/releases/latest).

- **ArcSafe-Windows-x64.msi** installs for your account without administrator permissions and adds ArcSafe to Start and the archive context menu.
- **ArcSafe-Windows-x64.zip** is the portable bundle. Unzip it and open **arcsafe-gui.exe**, or run **arcsafe.exe** from PowerShell.
- Both executables are also available separately. Verify the four downloads with **SHA256SUMS.txt**. The GUI needs an OpenGL-capable display driver. [Windows release process](docs/WINDOWS-RELEASE.md)

From a checkout of this repository, use one of these commands. The PowerShell installer checks the SHA-256 published by GitHub before installing for your account. WinGet uses the MSI and requires local manifests to be enabled. Scoop uses the portable ZIP. The WinGet and Scoop manifests currently reference the published `v0.2.4` release. The format table below describes the current source tree. [Windows package maintenance and provenance](docs/WINDOWS-RELEASE.md)

```powershell
.\install.ps1
winget install --manifest .\packaging\winget\k\Kai39x\ArcSafe\0.2.4 --scope user
scoop install .\bucket\arcsafe.json
```

In the GUI, drop an archive onto the window or enter its path, choose a new output folder and run **Check archive and disk space**. If the check passes, select **Extract**. To continue a stopped job, open the **Resume** tab and select its journal. The language button is at the top of the window. [Windows guide in Arabic](docs/WINDOWS-ar.md)

### New in v0.2.4

- `--keep-free` reserves disk space. Safe offers existing-file policies, and the CLI accepts multiple archives and checks each before extraction.
- `--verify-first` checks payloads ahead of the first Max-Space cut. `restore` rebuilds a ZIP containing intact retained members from a Max-Space journal.
- Windows Max-Space now handles more ZIP codecs, eligible plain TAR, eligible split 7z, and eligible non-solid RAR on fixed local NTFS. Supported RAR volume sets use Safe. [Format limits](LIMITATIONS.md)
- Install from PowerShell, WinGet or Scoop. Tagged builds include GitHub build provenance for the Windows release files. [Windows release process](docs/WINDOWS-RELEASE.md#build-provenance)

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

Select **Extract here (keep archive)** to extract beside the source in Safe mode. Existing directories can be reused. A conflict stops extraction by default. With **Use a new folder**, ArcSafe can use a fresh sibling folder. Incomplete journals can be opened in **Resume**.

For Safe extraction into an existing folder, Settings also offers **Replace**, **Skip** and **Keep both**. Keep both selects a free name such as `name (2).ext`, and the app asks for confirmation before replacing existing files. Max-Space has a **Verify all checksums before cutting** option.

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

## Safe and Max-Space

- **Safe** is the factory default in both interfaces. ArcSafe opens the original read-only and checks files before publishing them without replacing existing files.
- **Max-Space** extracts, verifies and publishes one entry at a time, then permanently truncates the part of the original it no longer needs. It requires explicit confirmation. Keep a backup if you need the complete original, and keep the source path, output and journal together for recovery.
- On Windows, Max-Space accepts verified, unencrypted ZIP and ZIP64 ranges using Stored, Deflate, Deflate64, Bzip2, LZMA or Zstandard. This includes eligible numbered and PKWARE sets. It also supports plain contiguous TAR, eligible Solid and non-solid 7z including numbered sets, and eligible single-volume non-solid RAR. The source, output and journal must share a fixed local NTFS volume. The account must be able to write and synchronize the required directories.
- For Solid 7z, preflight shows the peak required for the job and the estimated free space needed by its most space-demanding block before it can release space. [Format limits](LIMITATIONS.md)
- Linux Max-Space supports selected local filesystems. macOS provides Safe. [Full limitations](LIMITATIONS.md)

For a split archive, select any part in the same folder. Safe preserves the parts. New Max-Space jobs remove fully consumed trailing volumes after recording the cut, and keep the first volume as the shortened source. Resume with the journal, even after the part originally selected has been removed. Older split ZIP journals keep their original zero-length part names.

## CLI quick start

```powershell
.\arcsafe.exe plan .\sample.zip -o .\unpacked --keep-free 512MiB
.\arcsafe.exe extract .\sample.zip -o .\unpacked --keep-free 512MiB
.\arcsafe.exe status .\unpacked.arcsafe-journal --verify-json
.\arcsafe.exe resume .\unpacked.arcsafe-journal
```

Set **Keep free space** in the GUI or pass `--keep-free` to CLI preflight and extraction. ArcSafe budgets its output and journal writes above this floor and adds the usual 8 MiB output margin during preflight. Resume uses the value stored in its journal. Other processes can still consume free space on the same volume.

For Max-Space, add `--mode max-space` to preflight and extraction. Add `--yes` to extraction and resume to confirm truncation. Use `arcsafe --help` for the remaining commands. For an encrypted ZIP, use Safe and provide the password again on resume. The CLI accepts the exact bytes of a password file via `--password-file`.

```powershell
.\arcsafe.exe extract .\sample.zip -o .\existing --skip-existing
.\arcsafe.exe extract .\sample.zip -o .\existing --replace --journal .\second-run.journal
.\arcsafe.exe extract .\first.zip .\second.7z -o .\batch
.\arcsafe.exe extract .\fixture.zip -o .\unpacked --mode max-space --verify-first --yes
.\arcsafe.exe restore .\unpacked.arcsafe-journal -o .\retained.zip
```

For several archives, `-o` is an existing parent folder. ArcSafe checks space immediately before each job, creates `<archive-name>.extracted`, and stops at the first error. `--verify-first` decodes and verifies the full archive before a new Max-Space job writes its journal or cuts the source. It refuses archives without checksums for all payload data. `restore` reads a Max-Space journal and its remaining source bytes to write a separate ZIP. The ZIP contains only intact members still present in those bytes.

CLI exit codes are `0` success, `1` other error, `2` argument syntax, `3` insufficient space, `4` corruption, `5` missing or invalid password, `6` unsupported or insufficient checksum coverage, and `7` destination or journal conflict. `plan` and `--dry-run` print preflight refusals in their reports.

## Supported formats

| Format | Safe | Max-Space |
| --- | --- | --- |
| ZIP and ZIP64, unencrypted | Yes, for enabled codecs | Verified independent ranges. Windows supports Stored, Deflate, Deflate64, Bzip2, LZMA and Zstandard. Linux supports Stored and Deflate. |
| Encrypted ZIP | Supported AES and legacy ZIP encryption | — |
| Plain TAR | Regular files and directories | Linux and fixed local Windows NTFS, for contiguous layouts with payload fingerprints |
| tar.gz, tar.xz, tar.zst, tar.bz2 | Yes | — |
| Non-solid, unencrypted 7z | Yes | Linux or fixed local Windows NTFS, independently decodable and checksummed streams |
| Solid, unencrypted 7z | Yes | Fixed local Windows NTFS, eligible single-volume archives, one cut per verified block |
| Unencrypted RAR | Supported single-volume members | Fixed local Windows NTFS, eligible non-solid single-volume RAR4 and RAR5/7 with CRC32 per file. One cut per file. |
| Numbered ZIP / ZIP64 (`.zip.001`) | Supported. Select any part in the same folder. | Fixed local Windows NTFS, with the same codec and range checks as single-volume ZIP |
| PKWARE ZIP / ZIP64 (`.z01` + `.zip`) | Supported. Select any part in the same folder. | Fixed local Windows NTFS, with the same codec and range checks and with the central directory and end records on the final `.zip` |
| Split 7z (`.7z.001`, `.7z.002`, …) | Supported for complete, unencrypted sets. | Fixed local Windows NTFS, for eligible Solid and non-solid blocks |
| RAR volumes (`.part1.rar`, `.rar` + `.r00`) | Supported for complete, unencrypted RAR4/RAR5 sets with volume end records. | Disabled |

**RAR licensing.** ArcSafe decodes RAR with the independent Rust `rars` library (Apache-2.0). ArcSafe does not bundle or link RARLAB's UnRAR code or binaries. RARLAB's terms restrict using or reverse-engineering UnRAR to recreate the proprietary RAR compressor. [rars source and license](https://github.com/bitplane/rars) · [RARLAB license](https://www.rarlab.com/license.htm)

Safe streams compressed TAR directly to the output without an intermediate TAR file. See the [compressed TAR review](LIMITATIONS.md#space-reclamation-in-compressed-tar) for the layouts that could allow incremental release.

## Build and verification

Rust 1.92 or later and a native toolchain are required. For Windows x64, use the MSVC toolchain, C++ Build Tools and Windows SDK.

```powershell
cargo test --locked --workspace
cargo clippy --locked --workspace --all-targets -- -D warnings
cargo fmt --all --check
$env:RUSTFLAGS = '-C target-feature=+crt-static'
cargo build --locked --release --workspace --target x86_64-pc-windows-msvc
```

The binaries are in `target\x86_64-pc-windows-msvc\release`. The Linux desktop uses X11 or Wayland and OpenGL. [Windows packaging and optional signing](docs/WINDOWS-RELEASE.md)

Windows validation covered Safe and Max-Space on generated ZIP and ZIP64. The NTFS lab recorded 20 single-volume Release CLI guest power-off and resume cases and a first-cut GUI case per format. For both numbered and PKWARE sets it recorded 24 Release CLI guest power-off and resume cases per layout across two cuts, and measured the space returned at each cut. [Lab results](lab/ntfs/README.md) · [Architecture](ARCHITECTURE.md) · [Security](SECURITY.md)

Licensed under [MIT](LICENSE-MIT) or [Apache-2.0](LICENSE-APACHE), at your option.
