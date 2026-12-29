//! Generate small, non-solid split RAR sets for lab/ntfs/p14_rar.py.
use anyhow::{Context, Result, ensure};
use rars::{ArchiveVersion, Builder};
use std::{fs, path::PathBuf};

fn main() -> Result<()> {
    let root = PathBuf::from(
        std::env::args_os()
            .nth(1)
            .context("Expected a new directory")?,
    );
    fs::create_dir(&root)?;
    fs::create_dir(root.join("input"))?;
    let mut random = blake3::Hasher::new().update(b"ArcSafe P14").finalize_xof();
    let mut files = Vec::new();
    for (name, blocks) in [("a.bin", 3), ("b.bin", 42), ("c.bin", 23)] {
        let mut data = Vec::new();
        for _ in 0..blocks {
            let mut block = [0; 4096];
            random.fill(&mut block);
            data.extend(block);
            data.extend(block);
        }
        fs::write(root.join("input").join(name), &data)?;
        files.push((name, data));
    }
    for (family, version) in [
        ("rar4", ArchiveVersion::Rar40),
        ("rar5", ArchiveVersion::Rar50),
    ] {
        for (method, store) in [("stored", true), ("compressed", false)] {
            let folder = root.join(format!("{family}-{method}"));
            fs::create_dir(&folder)?;
            let mut builder = Builder::new(version).store(store).volume_size(Some(65536));
            for (name, data) in &files {
                builder.add_bytes(name.as_bytes().to_vec(), data.clone(), None, None)?;
            }
            let volumes = builder.build_volumes(None)?;
            ensure!(volumes.len() >= 4, "Expected a multi-volume member");
            for (i, data) in volumes.iter().enumerate() {
                let name = match (version, i) {
                    (ArchiveVersion::Rar40, 0) => "sample.rar".into(),
                    (ArchiveVersion::Rar40, _) => format!("sample.r{:02}", i - 1),
                    _ => format!("sample.part{}.rar", i + 1),
                };
                fs::write(folder.join(name), data)?;
            }
        }
    }
    Ok(())
}
