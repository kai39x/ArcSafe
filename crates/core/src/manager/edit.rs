use super::{
    Catalogue, Data, Member, WINDOWS_EPOCH_TICKS, normalize_members, stamp, transfer, zip_members,
    zip_times,
};
use crate::{Format, fsops, plan};
use anyhow::{Context, Result, ensure};
use arcsafe_formats::{Check, hash_reader};
use chrono::{DateTime, Datelike, Local, Timelike};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs::Metadata,
    io::{self, BufReader, Read, Seek, SeekFrom, Write},
    path::PathBuf,
    time::{SystemTime, UNIX_EPOCH},
};
use zip::{CompressionMethod, ZipArchive, ZipWriter, write::FullFileOptions};

pub struct EditRequest {
    pub output: PathBuf,
    pub add: Vec<PathBuf>,
    pub remove: Vec<String>,
}

#[derive(PartialEq, Eq)]
struct Expected {
    name: Vec<u8>,
    comment: Vec<u8>,
    attributes: u32,
    system: zip::System,
    dos: Option<zip::DateTime>,
    times: super::Times,
    digest: String,
    packed: String,
    extras: [blake3::Hash; 2],
}

impl Expected {
    fn from_zip<R: Read>(
        item: &zip::read::ZipFile<'_, R>,
        digest: String,
        packed: String,
        bytes: &mut (impl Read + Seek),
    ) -> Result<Self> {
        Ok(Self {
            name: item.name_raw().to_vec(),
            comment: item.comment_raw().to_vec(),
            attributes: item.external_attributes(),
            system: item.system(),
            dos: item.last_modified(),
            times: zip_times(item),
            digest,
            packed,
            extras: [
                extras(bytes, item.header_start(), false)?.0,
                extras(bytes, item.central_header_start(), true)?.0,
            ],
        })
    }
}

pub fn edit_zip(archive: &Catalogue, request: &EditRequest) -> Result<usize> {
    ensure!(
        archive.edit_supported(),
        "Edits require a standalone ZIP or ZIP64 archive"
    );
    ensure!(
        !request.add.is_empty() || !request.remove.is_empty(),
        "Select files to add or remove"
    );
    let output = fsops::target(&request.output)?;
    ensure!(output.extension().and_then(|v| v.to_str()).is_some_and(|ext| ext.eq_ignore_ascii_case("zip") || ext.eq_ignore_ascii_case("zip64")),
        "Edited archive must end in .zip or .zip64");
    ensure!(
        fsops::metadata(&output)?.is_none(),
        "Edited archive destination already exists"
    );
    let parent = output.parent().context("Edited archive has no parent")?;
    let mut source = archive.open()?;
    ensure!(
        arcsafe_formats::detect(&mut source)? == (Format::Zip, false),
        "Unsupported ZIP framing"
    );
    source.rewind()?;
    let mut signature = [0; 4];
    source.read_exact(&mut signature)?;
    ensure!(
        matches!(&signature, b"PK\x03\x04" | b"PK\x05\x06" | b"PK\x06\x06"),
        "ZIP with an executable prefix cannot be edited"
    );
    source.rewind()?;
    let mut zip = ZipArchive::new(BufReader::new(&mut source))?;
    ensure!(zip.offset() == 0, "ZIP with a prefix cannot be edited");
    let members = zip_members(&mut zip)?;
    let mut raw_headers = archive.open()?;
    let mut central = zip.central_directory_start();
    for index in 0..zip.len() {
        let raw = zip.by_index_raw(index)?;
        ensure!(!raw.encrypted(), "Encrypted ZIP editing is unsupported");
        ensure!(
            central == raw.central_header_start(),
            "ZIP has hidden, duplicate or reordered central records"
        );
        central = extras(&mut raw_headers, central, true)?.1;
    }
    raw_headers.seek(SeekFrom::Start(central))?;
    raw_headers.read_exact(&mut signature)?;
    ensure!(
        matches!(&signature, b"PK\x05\x06" | b"PK\x06\x06"),
        "ZIP has central-directory metadata that cannot be safely rewritten"
    );
    ensure!(
        members == archive.members,
        "Archive inventory changed since it was opened"
    );
    let mut removed = BTreeSet::new();
    for name in &request.remove {
        let name = plan::normalized_name(name, name.ends_with('/'))?;
        ensure!(
            members.iter().any(|m| m.name == name),
            "No exact archive member {name:?}"
        );
        removed.insert(name);
    }
    let mut pending: Vec<_> = members
        .iter()
        .filter(|m| !removed.contains(&m.name))
        .cloned()
        .collect();
    let mut additions = Vec::new();
    for path in &request.add {
        let path = fsops::target(path)?;
        let name = path
            .file_name()
            .and_then(|n| n.to_str())
            .context("Invalid addition name")?
            .to_owned();
        let meta = fsops::metadata(&path)?.context("Addition is missing")?;
        ensure!(
            meta.is_file(),
            "Only regular files can be added: {}",
            path.display()
        );
        pending.push(Member {
            name: name.clone(),
            kind: super::Kind::File,
            size: meta.len(),
            modified_unix: None,
            mode: None,
            comment: None,
            link_target: None,
            data: Data::Zip(0, None),
            times: Default::default(),
            read_only: false,
        });
        additions.push((name, path));
    }
    normalize_members(&mut pending)?;
    let comment = zip.comment().to_vec();
    let mut expected = BTreeMap::new();
    let mut added = BTreeMap::new();
    let mut stage = tempfile::Builder::new()
        .prefix(".arcsafe-edit-")
        .tempfile_in(parent)?;
    {
        let mut writer = ZipWriter::new(stage.as_file_mut());
        writer.set_raw_comment(comment.clone().into_boxed_slice())?;
        for (index, member) in members.iter().enumerate() {
            if removed.contains(&member.name) {
                continue;
            }
            let (packed, _) = hash_reader(&mut zip.by_index_raw(index)?)?;
            let mut entry = zip.by_index(index)?;
            let check = Check::Crc32(entry.crc32());
            let digest = transfer(&mut entry, &mut io::sink(), member.size, Some(&check))?;
            let retained = Expected::from_zip(&entry, digest, packed, &mut raw_headers)?;
            drop(entry);
            writer.raw_copy_file(zip.by_index_raw(index)?)?;
            expected.insert(member.name.clone(), retained);
        }
        for (name, path) in additions {
            let mut file = fsops::volume(&path)?;
            let before = stamp(&file)?;
            let options = file_options(&file.metadata()?)?.large_file(before.0 >= 0xff00_0000);
            writer.start_file(&name, options)?;
            let digest = transfer(&mut BufReader::new(&mut file), &mut writer, before.0, None)?;
            ensure!(
                stamp(&file)? == before,
                "Added file changed: {}",
                path.display()
            );
            fsops::identity_matches(&file, &path)?;
            added.insert(name, digest);
        }
        writer.finish()?.flush()?;
    }
    stage.as_file().sync_all()?;
    {
        let mut file = stage.reopen()?;
        file.rewind()?;
        let mut check_zip = ZipArchive::new(BufReader::new(file))?;
        let mut raw_headers = stage.reopen()?;
        ensure!(
            check_zip.comment() == comment,
            "Edited ZIP lost its archive comment"
        );
        let staged_members = zip_members(&mut check_zip)?;
        ensure!(
            staged_members.len() == pending.len(),
            "Edited archive has unexpected members"
        );
        for (index, member) in staged_members.iter().enumerate() {
            let (packed, _) = hash_reader(&mut check_zip.by_index_raw(index)?)?;
            let mut item = check_zip.by_index(index)?;
            let crc = Check::Crc32(item.crc32());
            let digest = transfer(&mut item, &mut io::sink(), member.size, Some(&crc))?;
            if let Some(previous) = expected.remove(&member.name) {
                let actual = Expected::from_zip(&item, digest, packed, &mut raw_headers)?;
                ensure!(
                    actual == previous,
                    "This ZIP entry cannot be rewritten without changing verified data or metadata: {}",
                    member.name
                );
            } else {
                ensure!(
                    added.remove(&member.name).as_ref() == Some(&digest),
                    "Added member did not verify: {}",
                    member.name
                );
            }
        }
        ensure!(
            expected.is_empty() && added.is_empty(),
            "Edited archive is missing members"
        );
    }
    drop(zip);
    ensure!(
        stamp(&source)? == archive.stamp,
        "Source archive changed during editing"
    );
    fsops::identity_matches(&source, &archive.path)?;
    stage
        .persist_noclobber(&output)
        .map_err(|error| error.error)?;
    fsops::sync_dir(parent)?;
    Ok(pending.len())
}

fn extras(
    file: &mut (impl Read + Seek),
    offset: u64,
    central: bool,
) -> Result<(blake3::Hash, u64)> {
    file.seek(SeekFrom::Start(offset))?;
    let mut header = [0; 46];
    let (size, lengths) = if central { (46, 28) } else { (30, 26) };
    file.read_exact(&mut header[..size])?;
    ensure!(
        &header[..4]
            == if central {
                b"PK\x01\x02"
            } else {
                b"PK\x03\x04"
            },
        "Invalid ZIP header"
    );
    let word = |index| u16::from_le_bytes([header[index], header[index + 1]]) as usize;
    let name = word(lengths);
    let extra = word(lengths + 2);
    let comment = if central { word(32) } else { 0 };
    file.seek(SeekFrom::Current(name as i64))?;
    let mut data = vec![0; extra];
    file.read_exact(&mut data)?;
    let mut remaining = data.as_slice();
    let mut fields = Vec::new();
    while !remaining.is_empty() {
        ensure!(remaining.len() >= 4, "Truncated ZIP extra field header");
        let id = u16::from_le_bytes([remaining[0], remaining[1]]);
        let length = u16::from_le_bytes([remaining[2], remaining[3]]) as usize + 4;
        ensure!(length <= remaining.len(), "Truncated ZIP extra field");
        let (field, next) = remaining.split_at(length);
        if id != 0x0001 {
            fields.push(field);
        } // ZIP64 offsets are regenerated.
        remaining = next;
    }
    fields.sort_unstable();
    let mut digest = blake3::Hasher::new();
    for field in fields {
        digest.update(field);
    }
    let end = offset
        .checked_add((size + name + extra + comment) as u64)
        .context("ZIP directory offset overflow")?;
    Ok((digest.finalize(), end))
}

fn file_options(meta: &Metadata) -> Result<FullFileOptions<'static, 'static>> {
    let modified = meta.modified()?;
    let dt: DateTime<Local> = modified.into();
    let dos = u16::try_from(dt.year()).ok().and_then(|year| {
        zip::DateTime::from_date_and_time(
            year,
            dt.month() as u8,
            dt.day() as u8,
            dt.hour() as u8,
            dt.minute() as u8,
            dt.second() as u8,
        )
        .ok()
    });
    let mut options = FullFileOptions::default()
        .compression_method(CompressionMethod::Deflated)
        .compression_level(Some(5));
    if let Some(time) = dos {
        options = options.last_modified_time(time);
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        options = options
            .system(zip::System::Unix)
            .unix_permissions(meta.permissions().mode() & 0o777);
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        options = options
            .system(zip::System::Dos)
            .external_attributes(meta.file_attributes() & 0x27);
    }
    let mut ntfs = Vec::with_capacity(32);
    ntfs.extend_from_slice(&[0, 0, 0, 0, 1, 0, 24, 0]);
    for time in [Some(modified), meta.accessed().ok(), meta.created().ok()] {
        ntfs.extend_from_slice(&time.and_then(windows_ticks).unwrap_or(0).to_le_bytes());
    }
    if windows_ticks(modified).is_some() {
        options.add_extra_field(0x000a, ntfs.into_boxed_slice(), false)?;
    }
    Ok(options)
}

fn windows_ticks(time: SystemTime) -> Option<u64> {
    match time.duration_since(UNIX_EPOCH) {
        Ok(delta) => WINDOWS_EPOCH_TICKS.checked_add(u64::try_from(delta.as_nanos() / 100).ok()?),
        Err(error) => {
            WINDOWS_EPOCH_TICKS.checked_sub(u64::try_from(error.duration().as_nanos() / 100).ok()?)
        }
    }
}
