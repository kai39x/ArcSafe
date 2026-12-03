use super::*;

fn open(file: &mut File) -> Result<rars::Archive> {
    file.rewind()?;
    let options = options()
        .with_max_header_count((MAX_ENTRIES + 64) as u64)
        .with_max_header_bytes(32 * 1024 * 1024);
    Ok(rars::ArchiveReader::read_reader_with_options(
        file.try_clone()?,
        options,
    )?)
}

fn options() -> rars::ArchiveReadOptions<'static> {
    rars::ArchiveReadOptions::default()
        .with_rar50_dictionary_size_limit(256 * 1024 * 1024)
        .with_rar50_decode_workers(1)
}

pub fn index(file: &mut File, info: &mut Inspection) -> Result<()> {
    info.max_refusal = Some("No verified independent RAR cut boundaries; use Safe mode".into());
    let archive = open(file)
        .context("Cannot index RAR headers; encrypted header directories are unsupported")?;
    info.split = archive.is_volume();
    info.solid = Some(false);
    info.encrypted = Some(false);
    for (ordinal, entry) in archive.members().enumerate() {
        ensure!(ordinal < MAX_ENTRIES, "RAR exceeds the entry limit");
        let meta = &entry.meta;
        info.encrypted = Some(info.encrypted == Some(true) || meta.is_encrypted);
        info.solid = Some(info.solid == Some(true) || entry.is_solid());
        info.split |= meta.is_split_before || meta.is_split_after;
        let kind = meta.file_attr & 0o170000;
        ensure!(
            !meta.is_redirection
                && (!matches!(meta.attr_source(), rars::AttrSource::Unix)
                    || matches!(kind, 0 | 0o040000 | 0o100000)),
            "Unsupported RAR entry type at index {ordinal}"
        );
        let name = entry.decoded_name(None)?;
        let path = std::str::from_utf8(&name)?.replace('\\', "/");
        ensure!(path.len() <= MAX_NAME, "RAR path exceeds the name limit");
        let directory = meta.is_directory;
        ensure!(
            !directory || meta.unpacked_size == 0,
            "RAR directory contains data"
        );
        info.entries.push(Entry {
            ordinal,
            path,
            directory,
            size: meta.unpacked_size,
            check: if directory {
                Check::Directory
            } else {
                Check::Decoder
            },
            extent: None,
        });
    }
    if info.split {
        info.safe_refusal = Some("Multi-volume RAR reading is unavailable in this build".into());
    }
    if info.encrypted == Some(true) {
        info.safe_refusal = Some("Encrypted RAR archives are unsupported in this build".into());
    }
    Ok(())
}

pub fn stream(
    file: &mut File,
    mut visit: impl FnMut(usize, &mut dyn Read) -> Result<()>,
) -> Result<()> {
    let archive = open(file)?;
    for (ordinal, entry) in archive.members().enumerate() {
        if entry.meta.is_directory {
            visit(ordinal, &mut io::empty())?;
        } else {
            visit(ordinal, &mut archive.open_member(ordinal, options())?)?;
        }
    }
    Ok(())
}
