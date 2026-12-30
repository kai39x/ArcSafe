<p align="center">
  <img src="crates/gui/assets/arc-obsidian.png" width="100" alt="ArcSafe">
</p>

<h1 align="center">ArcSafe</h1>

<p align="center"><strong>Extract large archives when disk space is tight.</strong><br>
Check how much room you need, choose what to keep and resume interrupted jobs.</p>

<p align="center">
  <a href="https://github.com/kai39x/ArcSafe/releases/latest/download/ArcSafe-Windows-x64.msi"><strong>Install for Windows x64</strong></a> ·
  <a href="https://github.com/kai39x/ArcSafe/releases/latest/download/ArcSafe-Windows-x64.zip"><strong>Download portable ZIP</strong></a> ·
  <a href="https://github.com/kai39x/ArcSafe/releases/latest">Release files and checksums</a>
</p>

<p align="center">English · <a href="README.ar.md">العربية</a> · <a href="docs/WINDOWS-es.md">Español</a> · <a href="docs/WINDOWS-fr.md">Français</a></p>

![ArcSafe 1.0.0 on Windows with Studio.zip loaded, a destination folder and three extraction modes](docs/screenshots/v1/extract-en.png)

## Can you extract 152 MiB with 45 MiB free?

In our [ten-part ZIP test](docs/RESULTS-1.0.md), **Safe** needed an estimated 160.8 MiB and stopped before writing. **Max-Space** needed an estimated 12.8 MiB at its peak. It removed parts 10 through 2 as extraction progressed, then removed part 1 after verification. **All 38 extracted files matched their original SHA-256 hashes.**

The test used an uncompressed ZIP on NTFS. Different compression methods, file sizes and volume layouts change when space can be reclaimed. Check the estimate for your own archive.

[Deletion timeline](docs/results/part-deletions.csv) · [File hashes](docs/results/file-verification.csv) · [Performance and recovery tests](docs/RESULTS-1.0.md)

## ArcSafe vs. HatchZip, 7-Zip and WinRAR

**ArcSafe used the least extra disk space. 7-Zip finished fastest.** We extracted the same 5.13 GiB ZIP64 archive to 7.50 GiB of verified files. Each tool ran separately on the same Windows NTFS SSD with a fresh copy of the archive.

| Tool | Elapsed time (seconds) | Peak extra disk space observed (GiB) |
| --- | ---: | ---: |
| **ArcSafe** | 62.94 | **2.38** |
| HatchZip 0.2.0 | 33.55 | 5.00 |
| 7-Zip 26.06 | **27.05** | 7.50 |
| WinRAR 7.22 | 27.44 | 7.50 |

ArcSafe and HatchZip reclaimed space during extraction. ArcSafe used **2.62 GiB less** than HatchZip at peak and took **29.39 seconds longer**. 7-Zip and WinRAR kept the original archive.

These measurements used a pre-release build of ArcSafe. Timings varied between runs. [Test method, baseline and repeat runs](docs/RESULTS-1.0.md#performance-engine-20)

In a separate Windows NTFS test with a 64 MiB Stored ZIP and a 256 MiB reserve, the post-P10 candidate's median Max-Space extraction time fell from 0.663 to 0.513 seconds against the P01 baseline. HatchZip 0.2.0 took 0.142 seconds in-place. The candidate's median sampled peak extra file allocation was 17.88 MiB, compared with 64.00 MiB for HatchZip. Each result comes from five runs with verified outputs. [Candidate results and reproduction commands](docs/RESULTS-P11.md)

[Windows 1.0.1 candidate results and release decision](docs/arcsafe-progress/P32.md#english-summary) · Local tests on NTFS. These results apply only to the unsigned candidate identified in the report.

## Your first extraction

1. **Open ArcSafe.** The MSI adds a Start menu shortcut and Explorer commands for your account. For the portable version, unzip the download and open `arcsafe-gui.exe`.
2. **Select your archives.** Drag them into **Extract** or choose **Browse**. Keep all parts of a split archive together. ArcSafe groups recognized parts and lets you name the output folder for each archive.
3. **Choose a mode** and select **Check archive and disk space**. Review the destination, peak space estimate and lowest projected free space before you start.

| Mode | When to use it | What happens to the original |
| --- | --- | --- |
| **Safe** · default | You want to keep the archive or extract selected files. | The archive stays intact. |
| **Smart** | You want ArcSafe to compare the available plans. | Prefers Safe when it fits. Asks for confirmation if it recommends Max-Space. |
| **Max-Space** | The full output will not fit alongside the archive and the space check approves the job. | Permanently removes eligible data as verified files are saved. |

> [!WARNING]
> In Max-Space, the Windows app deletes the remaining archive after final verification, including the first part. Keep a backup if you need the original. You must confirm each archive and each resume separately. The CLI retains the shortened first part.

## Inside the Windows app

| Choose individual files | Create an archive |
| :--- | :--- |
| [![Search and select entries in Studio.zip](docs/screenshots/v1/preview-en.png)](docs/screenshots/v1/preview-en.png) | [![Choose ZIP or 7z and set the compression level](docs/screenshots/v1/pack-en.png)](docs/screenshots/v1/pack-en.png) |
| Use **Preview contents** in Safe mode to search folders and extract only what you need. | **Pack** creates ZIP or 7z archives with optional encryption and splitting. Safe keeps the source files. |

| Check archive integrity | Resume an interrupted job |
| :--- | :--- |
| [![Integrity check confirming 48 healthy entries](docs/screenshots/v1/integrity-en.png)](docs/screenshots/v1/integrity-en.png) | [![Recovery screen with journal selection and unfinished job search](docs/screenshots/v1/recovery-en.png)](docs/screenshots/v1/recovery-en.png) |
| **Integrity check** reads the archive without extracting it. For damaged archives, **Salvage** copies recoverable files to a new folder and reports skipped entries. | Keep the remaining parts, output, temporary files and journal together. Open **Recovery** to diagnose the interruption and resume from a verified checkpoint. |

**Manage archives** lets you inspect text and binary data and save ZIP edits to a separate copy. On Windows, **Queue** defaults to Safe. In this working build you can also [queue Max-Space jobs](docs/REFERENCE.md#extraction-queue). Each archive and each resume requires separate approval for permanent removal.

## Formats and systems

Safe reads supported ZIP, ZIP64, 7z, RAR and TAR archives, including selected encrypted and split layouts. It also supports compressed streams, ISO and UDF images and several package formats. Max-Space depends on the format and filesystem. On Windows, NTFS has the widest support. FAT32 and exFAT use Safe only.

Max-Space for split RAR remains experimental. In the current source build, resuming an automatically discovered set stops if another file claims the same part number or an unexpected part appears. Keep the journal and original parts together and check the conflicting filenames before retrying. See [RAR recovery tests](docs/arcsafe-progress/P14.md).

The downloads above are for Windows x64. Linux and macOS users can build from source. macOS supports Safe extraction. See the [format matrix](docs/REFERENCE.md#supported-formats) and [limits by filesystem](LIMITATIONS.md).

## Updates and verification

To check for stable releases at startup, enable **Automatically check GitHub for updates at startup** in **Settings** and save your preferences. This is off by default. You choose when to download the MSI. ArcSafe checks its SHA-256 before opening the installer. Portable users can download the new ZIP instead.

Version 1.0.0 includes signed GitHub build provenance. Its Windows binaries have no Authenticode signature. [Verify a download](docs/WINDOWS-RELEASE.md#build-provenance) · [Report a security issue privately](https://github.com/kai39x/ArcSafe/security/advisories/new)

## Command line

Open PowerShell in the portable folder. The first command checks space. The second extracts in Safe mode while reserving 512 MiB.

```powershell
.\arcsafe.exe plan .\Studio.zip -o .\Studio --keep-free 512MiB
.\arcsafe.exe extract .\Studio.zip -o .\Studio --keep-free 512MiB
```

[CLI and desktop reference](docs/REFERENCE.md) · [Build from source](docs/REFERENCE.md#build-and-verification) · [Features in 1.0](docs/RELEASE-1.0.md#changes-since-v026) · [Security](SECURITY.md)

Licensed under [MIT](LICENSE-MIT) or [Apache-2.0](LICENSE-APACHE), at your option.
