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

![ArcSafe in English showing a successful ZIP preflight in Safe mode](docs/screenshots/preflight-en.jpg)

The Obsidian desktop app has English and Arabic controls. The desktop and CLI use the same Rust engine. Archive contents stay on your machine and ArcSafe has no telemetry. [Arabic screenshot](docs/screenshots/preflight-ar.jpg)

## Download and run

Download **ArcSafe-Windows-x64.zip** from the [latest release](https://github.com/kai39x/ArcSafe/releases/latest). Unzip it and open **arcsafe-gui.exe**, or use **arcsafe.exe** from PowerShell. Both executables are also available individually. No installer is needed. The GUI needs an OpenGL-capable display driver. The binaries are unsigned.

In the GUI, drop an archive onto the window or enter its path, choose a new output folder and run **Check archive and disk space**. If the check passes, select **Extract**. To continue a stopped job, open the **Resume** tab and select its journal. The language button is at the top of the window. [Windows guide in Arabic](docs/WINDOWS-ar.md)

## Safe and Max-Space

- **Safe** is the default in both interfaces. ArcSafe opens the original read-only and checks files before publishing them without replacing existing files.
- **Max-Space** extracts, verifies and publishes one entry at a time, then permanently truncates the part of the original it no longer needs. It requires explicit confirmation. Keep a backup if you need the complete original, and keep the source path, output and journal together for recovery.
- On Windows, Max-Space supports single-volume, unencrypted ZIP and ZIP64 with verified Stored or Deflate ranges. The archive, output and journal must share a fixed local NTFS volume. The account must be able to write and synchronize the required directories.
- Linux Max-Space supports selected local filesystems. macOS provides Safe. [Full limitations](LIMITATIONS.md)

## CLI quick start

```powershell
.\arcsafe.exe plan .\sample.zip -o .\unpacked
.\arcsafe.exe extract .\sample.zip -o .\unpacked
.\arcsafe.exe status .\unpacked.arcsafe-journal --verify-json
.\arcsafe.exe resume .\unpacked.arcsafe-journal
```

For Max-Space, add `--mode max-space` to preflight and extraction. Add `--yes` to extraction and resume to confirm truncation. Use `arcsafe --help` for the remaining commands. For an encrypted ZIP, use Safe and provide the password again on resume. The CLI accepts the exact bytes of a password file via `--password-file`.

## Supported formats

| Format | Safe | Max-Space |
| --- | --- | --- |
| ZIP and ZIP64, unencrypted | Yes, for enabled codecs | Stored and Deflate with a verified index and independent ranges |
| Encrypted ZIP | Supported AES and legacy ZIP encryption | — |
| Plain TAR | Regular files and directories | Linux only, contiguous layouts with payload fingerprints |
| tar.gz, tar.xz, tar.zst, tar.bz2 | Yes | — |
| Non-solid, unencrypted 7z | Yes | Linux only, independently decodable and checksummed streams |
| Solid, unencrypted 7z | Yes | — |
| Unencrypted RAR | Supported single-volume members | — |
| Split archives | Common forms detected, extraction unavailable | — |

## Build and verification

Rust 1.92 or later and a native toolchain are required. For Windows x64, use the MSVC toolchain, C++ Build Tools and Windows SDK.

```powershell
cargo test --locked --workspace
$env:RUSTFLAGS = '-C target-feature=+crt-static'
cargo build --locked --release --workspace --target x86_64-pc-windows-msvc
```

The binaries are in `target\x86_64-pc-windows-msvc\release`. The Linux desktop uses X11 or Wayland and OpenGL.

Windows validation covered the default Safe workflow and Max-Space on generated ZIP and ZIP64. The NTFS lab recorded 20 Release CLI guest power-off and resume cases, plus a first-cut power-off and GUI resume for each format. The Obsidian GUI also passed first-cut space and resume checks on local NTFS. [Lab results](lab/ntfs/README.md) · [Architecture](ARCHITECTURE.md) · [Security](SECURITY.md)

Licensed under [MIT](LICENSE-MIT) or [Apache-2.0](LICENSE-APACHE), at your option.
