# ArcSafe 1.0.0

ArcSafe extracts archives on a local disk, checks peak space before writing, and keeps a journal for interrupted jobs. The Windows desktop and Rust CLI use the same engine.

[Windows installer](https://github.com/kai39x/ArcSafe/releases/download/v1.0.0/ArcSafe-Windows-x64.msi) · [Portable ZIP](https://github.com/kai39x/ArcSafe/releases/download/v1.0.0/ArcSafe-Windows-x64.zip) · [Checksums](https://github.com/kai39x/ArcSafe/releases/download/v1.0.0/SHA256SUMS.txt)

## First extraction

1. Open ArcSafe and drop an archive or a complete set of parts into **Extract**. Keep sibling parts together. Use **Browse** to select several independent archives.
2. Choose a destination. For multiple archives, review the individual folder names before adding jobs to the queue.
3. Start with **Safe** to preserve the original. Choose **Smart** to compare plans. Open **Check archive and disk space** to review the peak requirement and the lowest projected free space.
4. On Windows, accepting **Max-Space** permanently removes source data during extraction. Eligible split jobs remove consumed parts as they progress. After final verification, the desktop deletes the remaining archive, including the first part. Confirm each archive and each resume separately. Keep a backup whenever you need the original.
5. If interrupted, leave the remaining parts, output folder, staging data and journal in place. Open **Recovery** and select the journal. A missing published file can prevent recovery. The CLI retains its own source cleanup policy.

## Changes since v0.2.6

| Feature | What changed |
| --- | --- |
| Archive restoration | Reconstruct an index and restore eligible remaining archive data from a journal. |
| File salvage | Scan damaged archives, extract verified files to a fresh folder and review a JSON report of skipped items. |
| Archive creation | Create verified ZIP and 7z archives, including encryption and numbered parts. |
| Max-Space packing | Pack eligible local NTFS files in recoverable batches with explicit permission to delete verified originals. |
| Archive manager | Search, sort and preview entries, expand nested ZIP and TAR files, and save edits to a separate ZIP copy. |
| Smart mode | Smart compares the Safe and Max-Space plans and explains its recommendation. |
| Space simulator | The space simulator plots estimated writes and releases, minimum free space and any shortfall. |
| Extraction queue | Queue independent Safe jobs, pause and resume work, set resource limits and choose a completion action. |
| Large archives | Improve planning for large archives, adaptive streaming, split RAR and ZIP64 recovery. Retain legacy Game reports. |
| Recovery | Find unfinished jobs, diagnose missing files, export reports and back up a damaged journal before repairing its incomplete tail. |
| Performance | Adjust parallel decoding, reduce journal replay overhead and handle up to 250,000 entries within other size limits. |
| Windows interface | Introduce the Obsidian sidebar, updated icon, Arabic rendering fixes, multi-archive selection and verified desktop cleanup. |
| Languages and updates | Add Spanish and French controls, optional Windows update checks, release documentation and published reliability results. |

## Updates and trust

In **Settings**, select **Automatically check GitHub for updates at startup** and save preferences. This is off by default. When enabled, Windows PowerShell requests the latest stable release metadata from GitHub. A newer release offers a link to its notes and an installer button. The button downloads the MSI, checks the SHA-256 digest provided by GitHub and launches Windows Installer. Portable users who prefer a ZIP can use the release notes link instead. Archive contents and paths stay local.

The Windows files are unsigned by Authenticode. The release workflow produces signed GitHub build attestations for the executable files, MSI, portable ZIP and checksums. Verify the exact downloaded bytes with [GitHub CLI](WINDOWS-RELEASE.md#build-provenance).

[Performance and reliability](RESULTS-1.0.md) · [Security policy](../SECURITY.md) · [Format limits](../LIMITATIONS.md) · [العربية](../README.ar.md)
