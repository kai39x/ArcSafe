use crate::{Mode, fsops, plan, split::MAX_VOLUMES};
use anyhow::{Context, Result, ensure};
use arcsafe_formats::{Check, Entry, Joined, MAX_ENTRIES, hash_reader};
use sevenz_rust2::{
    ArchiveEntry, ArchiveReader, ArchiveWriter, EncoderConfiguration, EncoderMethod, Password,
    encoder_options::{AesEncoderOptions, Lzma2Options},
};
use std::{
    collections::BTreeMap,
    fs::{self, File, Metadata},
    io::{self, BufReader, BufWriter, Read, Seek, Write},
    path::{Path, PathBuf},
};
use zip::{CompressionMethod, ZipArchive, ZipWriter, write::SimpleFileOptions};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum PackFormat {
    #[default]
    Zip,
    SevenZip,
}

impl PackFormat {
    pub const fn extension(self) -> &'static str {
        match self {
            Self::Zip => "zip",
            Self::SevenZip => "7z",
        }
    }
}

pub struct PackRequest {
    pub sources: Vec<PathBuf>,
    pub output: PathBuf,
    pub format: PackFormat,
    pub level: u8,
    pub part_bytes: Option<u64>,
}

pub enum PackProgress {
    Compressing { completed: usize, total: usize },
    Splitting,
    Verifying,
}

pub struct PackReport {
    pub first_volume: PathBuf,
    pub volumes: usize,
    pub members: usize,
    pub archive_bytes: u64,
}

struct Member {
    source: PathBuf,
    entry: Entry,
    metadata: Metadata,
    digest: String,
}

pub fn pack(
    request: &PackRequest,
    password: Option<&[u8]>,
    mut progress: impl FnMut(PackProgress),
) -> Result<PackReport> {
    ensure!(!request.sources.is_empty(), "Select at least one source");
    ensure!(request.level <= 9, "Compression level must be 0–9");
    if let Some(password) = password {
        ensure!(
            !password.is_empty() && password.len() <= 4096 && !password.contains(&0),
            "Password must contain 1–4096 bytes with no NUL"
        );
    }
    let seven_password = match (request.format, password) {
        (PackFormat::SevenZip, Some(value)) => {
            Some(std::str::from_utf8(value).context("7z requires a UTF-8 password")?)
        }
        _ => None,
    };
    if let Some(size) = request.part_bytes {
        ensure!(size >= 64 * 1024, "Part size must be at least 64 KiB");
    }
    let output = fsops::target(&request.output)?;
    let parent = output.parent().context("Archive output has no parent")?;
    ensure!(
        output
            .extension()
            .and_then(|ext| ext.to_str())
            .is_some_and(|ext| ext.eq_ignore_ascii_case(request.format.extension())),
        "Archive output must end in .{}",
        request.format.extension()
    );
    let filename = output
        .file_name()
        .and_then(|name| name.to_str())
        .context("Archive filename must be UTF-8")?;
    plan::normalized_name(filename, false)?;
    let destination = if request.part_bytes.is_some() {
        let name = format!("{filename}.parts");
        plan::normalized_name(&name, true)?;
        parent.join(name)
    } else {
        output.clone()
    };
    ensure!(
        fsops::metadata(&destination)?.is_none(),
        "Archive destination already exists: {}",
        destination.display()
    );

    let mut members = Vec::new();
    let mut name_bytes = 0;
    for source in &request.sources {
        if source.file_name().is_some() {
            fsops::metadata(source)?.context("Source is missing")?;
        }
        let source = source
            .canonicalize()
            .context("Cannot resolve pack source")?;
        let meta = fsops::metadata(&source)?.context("Source is missing")?;
        let name = source
            .file_name()
            .and_then(|name| name.to_str())
            .context(
                "Source must have a portable name; select files or folders below the volume root",
            )?
            .to_owned();
        ensure!(
            !meta.is_dir() || !parent.starts_with(&source),
            "Choose an archive output outside the selected source folder"
        );
        collect(&mut members, &mut name_bytes, source, name, meta)?;
    }
    members.sort_by(|a, b| a.entry.path.cmp(&b.entry.path));
    plan::normalize_entries(&mut members.iter().map(|m| m.entry.clone()).collect::<Vec<_>>())?;

    let staging = tempfile::Builder::new()
        .prefix(".arcsafe-pack-")
        .tempdir_in(parent)?;
    let packed_path = staging.path().join("archive");
    let mut packed = File::create_new(&packed_path)?;
    let total = members.len();
    progress(PackProgress::Compressing {
        completed: 0,
        total,
    });
    let mut member_written = |index| {
        progress(PackProgress::Compressing {
            completed: index + 1,
            total,
        })
    };
    match request.format {
        PackFormat::Zip => write_zip(
            &mut packed,
            &mut members,
            request.level,
            password,
            &mut member_written,
        )?,
        PackFormat::SevenZip => write_seven(
            &mut packed,
            &mut members,
            request.level,
            seven_password,
            &mut member_written,
        )?,
    }
    packed
        .sync_all()
        .context("Cannot synchronize staged archive")?;
    let archive_bytes = packed.metadata()?.len();
    drop(packed);
    let (first_volume, volumes) = if let Some(limit) = request.part_bytes {
        progress(PackProgress::Splitting);
        let parts = staging.path().join("parts");
        fsops::create_dir(&parts)?;
        let names = split_archive(&packed_path, archive_bytes, limit, &parts, filename)?;
        progress(PackProgress::Verifying);
        {
            let mut files = names
                .iter()
                .map(|name| File::open(parts.join(name)))
                .collect::<io::Result<Vec<_>>>()?;
            verify_archive(
                BufReader::new(Joined::retained(&mut files)?),
                request.format,
                &members,
                password,
                seven_password,
            )?;
        }
        fsops::sync_dir(&parts)?;
        publish_directory(&parts, &destination)?;
        (destination.join(&names[0]), names.len())
    } else {
        progress(PackProgress::Verifying);
        verify_archive(
            BufReader::new(File::open(&packed_path)?),
            request.format,
            &members,
            password,
            seven_password,
        )?;
        fsops::publish(&packed_path, &destination, Mode::Safe)?;
        (destination, 1)
    };
    fsops::sync_dir(parent)?;
    Ok(PackReport {
        first_volume,
        volumes,
        members: total,
        archive_bytes,
    })
}

fn collect(
    members: &mut Vec<Member>,
    name_bytes: &mut usize,
    source: PathBuf,
    name: String,
    metadata: Metadata,
) -> Result<()> {
    let directory = metadata.is_dir();
    ensure!(
        directory || metadata.is_file(),
        "Unsupported source type: {}",
        source.display()
    );
    plan::normalized_name(&name, directory)?;
    *name_bytes += name.len();
    ensure!(
        members.len() < MAX_ENTRIES && *name_bytes <= 16 * 1024 * 1024,
        "Archive exceeds the inventory budget"
    );
    members.push(Member {
        source: source.clone(),
        entry: Entry {
            path: name.clone(),
            ordinal: members.len(),
            size: if directory { 0 } else { metadata.len() },
            directory,
            check: Check::Directory,
            extent: None,
        },
        metadata,
        digest: String::new(),
    });
    if directory {
        for child in fs::read_dir(&source)? {
            let child = child?;
            let leaf = child.file_name();
            let leaf = leaf.to_str().context("Source filename must be UTF-8")?;
            let path = child.path();
            let meta = fsops::metadata(&path)?.context("Source disappeared during inventory")?;
            collect(members, name_bytes, path, format!("{name}/{leaf}"), meta)?;
        }
    }
    Ok(())
}

impl Member {
    fn read(&mut self, consume: impl FnOnce(&mut dyn Read) -> Result<()>) -> Result<()> {
        // Reject a redirected directory as well as a linked leaf.
        ensure!(
            self.source.canonicalize()? == self.source,
            "Source path was redirected: {}",
            self.source.display()
        );
        let file = fsops::volume(&self.source)?;
        let before = file.metadata()?;
        ensure!(
            before.len() == self.entry.size && before.modified()? == self.metadata.modified()?,
            "Source changed after inventory: {}",
            self.source.display()
        );
        let mut hasher = blake3::Hasher::new();
        let mut input = BufReader::new(&file).take(self.entry.size.saturating_add(1));
        let mut count = 0u64;
        let reader = |buf: &mut [u8]| {
            let n = input.read(buf)?;
            hasher.update(&buf[..n]);
            count += n as u64;
            Ok(n)
        };
        consume(&mut ReadWith(reader))?;
        fsops::identity_matches(&file, &self.source)?;
        let after = file.metadata()?;
        ensure!(
            count == self.entry.size
                && after.len() == before.len()
                && after.modified()? == before.modified()?,
            "Source changed during compression: {}",
            self.source.display()
        );
        self.digest = hasher.finalize().to_hex().to_string();
        Ok(())
    }
}

struct ReadWith<F>(F);

impl<F: FnMut(&mut [u8]) -> io::Result<usize>> Read for ReadWith<F> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        (self.0)(buf)
    }
}

fn write_zip(
    file: &mut File,
    members: &mut [Member],
    level: u8,
    password: Option<&[u8]>,
    mut written: impl FnMut(usize),
) -> Result<()> {
    let mut zip = ZipWriter::new(BufWriter::new(file));
    let options = if level == 0 {
        SimpleFileOptions::default().compression_method(CompressionMethod::Stored)
    } else {
        SimpleFileOptions::default()
            .compression_method(CompressionMethod::Deflated)
            .compression_level(Some(i64::from(level)))
    };
    for (index, member) in members.iter_mut().enumerate() {
        if member.entry.directory {
            zip.add_directory(&member.entry.path, SimpleFileOptions::default())?;
        } else {
            // Leave enough room for expansion and encryption overhead near the ZIP32 limit.
            let options = options.large_file(member.entry.size >= 0xff00_0000);
            let options = match password {
                Some(bytes) => options.with_aes_encryption_bytes(zip::AesMode::Aes256, bytes),
                None => options,
            };
            zip.start_file(&member.entry.path, options)?;
            member.read(|source| {
                io::copy(source, &mut zip)?;
                Ok(())
            })?;
        }
        written(index);
    }
    zip.finish()?.flush()?;
    Ok(())
}

fn seven_methods(level: u8, password: Option<&str>) -> Vec<EncoderConfiguration> {
    let method = if level == 0 {
        EncoderConfiguration::new(EncoderMethod::COPY)
    } else {
        Lzma2Options::from_level(u32::from(level)).into()
    };
    let mut methods = Vec::with_capacity(2);
    if let Some(password) = password {
        let mut aes = AesEncoderOptions::new(Password::new(password));
        aes.num_cycles_power = 19;
        methods.push(aes.into());
    }
    methods.push(method);
    methods
}

fn write_seven(
    file: &mut File,
    members: &mut [Member],
    level: u8,
    password: Option<&str>,
    mut written: impl FnMut(usize),
) -> Result<()> {
    let mut seven = ArchiveWriter::new(BufWriter::new(file))?;
    seven.set_encrypt_header(password.is_some());
    seven.set_content_methods(seven_methods(level, None));
    for (index, member) in members.iter_mut().enumerate() {
        if member.entry.directory {
            let entry = ArchiveEntry::new_directory(&member.entry.path);
            seven.push_archive_entry(entry, None::<io::Empty>)?;
        } else {
            let entry = ArchiveEntry::new_file(&member.entry.path);
            let empty = member.entry.size == 0;
            if password.is_some() && !empty {
                seven.set_content_methods(seven_methods(level, password));
            }
            member.read(|source| {
                if empty {
                    ensure!(
                        source.read(&mut [0])? == 0,
                        "Empty source grew during compression"
                    );
                    seven.push_archive_entry(entry, None::<io::Empty>)?;
                } else {
                    seven.push_archive_entry(entry, Some(source))?;
                }
                Ok(())
            })?;
        }
        written(index);
    }
    if password.is_some() {
        // The header is its own encrypted stream with fresh parameters.
        seven.set_content_methods(seven_methods(level, password));
    }
    seven.finish()?.flush()?;
    Ok(())
}

fn verify_archive(
    reader: impl Read + Seek,
    format: PackFormat,
    members: &[Member],
    password: Option<&[u8]>,
    seven_password: Option<&str>,
) -> Result<()> {
    let mut pending: BTreeMap<_, _> = members
        .iter()
        .map(|member| (member.entry.path.as_str(), member))
        .collect();
    let mut verify = |name: &str, directory: bool, input: &mut dyn Read| -> Result<()> {
        let member = pending
            .remove(name)
            .with_context(|| format!("Unexpected archived member {name:?}"))?;
        ensure!(
            directory == member.entry.directory,
            "Archived member type differs for {name:?}"
        );
        if !directory {
            let mut bounded = input.take(member.entry.size.saturating_add(1));
            let (digest, size) = hash_reader(&mut bounded)?;
            ensure!(
                size == member.entry.size && digest == member.digest,
                "Archived content differs for {name:?}"
            );
        }
        Ok(())
    };
    match format {
        PackFormat::Zip => {
            let mut zip = ZipArchive::new(reader)?;
            for index in 0..zip.len() {
                let mut entry = if let Some(password) = password {
                    zip.by_index_decrypt(index, password)?
                } else {
                    zip.by_index(index)?
                };
                let name = entry.name()?.trim_end_matches('/').to_owned();
                verify(&name, entry.is_dir(), &mut entry)?;
            }
        }
        PackFormat::SevenZip => {
            let password = seven_password.map_or_else(Password::empty, Password::new);
            let mut seven = ArchiveReader::new(reader, password)?;
            seven.for_each_entries(|entry, input| {
                verify(entry.name(), entry.is_directory(), input).map_err(io::Error::other)?;
                Ok(true)
            })?;
        }
    }
    ensure!(pending.is_empty(), "Staged archive is missing members");
    Ok(())
}

fn split_archive(
    path: &Path,
    bytes: u64,
    limit: u64,
    parts: &Path,
    name: &str,
) -> Result<Vec<String>> {
    let count = bytes.div_ceil(limit);
    ensure!(
        count > 0 && count <= MAX_VOLUMES as u64,
        "Archive needs more than {MAX_VOLUMES} parts; choose a larger part size"
    );
    ensure!(
        fs2::available_space(parts)? >= bytes,
        "Insufficient space to stage the numbered archive parts"
    );
    let mut input = BufReader::new(File::open(path)?);
    let mut remaining = bytes;
    let mut names = Vec::new();
    for index in 1..=count {
        let name = format!("{name}.{index:03}");
        let output = File::create_new(parts.join(&name))?;
        let mut writer = BufWriter::new(&output);
        let expected = remaining.min(limit);
        let copied = io::copy(&mut input.by_ref().take(expected), &mut writer)?;
        ensure!(copied == expected, "Staged archive ended while splitting");
        writer.flush()?;
        output.sync_all()?;
        remaining -= expected;
        names.push(name);
    }
    Ok(names)
}

pub(crate) fn publish_directory(from: &Path, to: &Path) -> Result<()> {
    #[cfg(windows)]
    fsops::publish(from, to, Mode::Safe)?;
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    rustix::fs::renameat_with(
        rustix::fs::CWD,
        from,
        rustix::fs::CWD,
        to,
        rustix::fs::RenameFlags::NOREPLACE,
    )
    .with_context(|| format!("Cannot publish archive parts to {}", to.display()))?;
    #[cfg(not(any(windows, target_os = "linux", target_os = "macos")))]
    {
        let _ = (from, to);
        anyhow::bail!("Atomic publication of split archives is unavailable on this platform");
    }
    Ok(())
}
