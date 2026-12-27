use super::{
    Catalogue, Data, Format, Kind, Member, Times, catalogue, read_zip_member, stamp, transfer,
};
use crate::{fsops, pack, plan};
use anyhow::{Context, Result, ensure};
use arcsafe_formats::Check;
use serde::Serialize;
use std::{
    collections::BTreeMap,
    fs::{self, File, FileTimes},
    io::{BufReader, Read, Seek, SeekFrom},
    path::{Path, PathBuf},
};
use zip::ZipArchive;

const MAX_DEPTH: usize = 4;
const MAX_ARCHIVES: usize = 32;
const MAX_ITEMS: usize = 20_000;
const MAX_OUTPUT: u64 = 512 * 1024 * 1024;

#[derive(Debug, Serialize)]
pub struct UnpackReport {
    pub nested_archives: usize,
    pub files: usize,
    pub hard_links_copied: usize,
    pub skipped_links: Vec<String>,
}

struct Expansion {
    report: UnpackReport,
    bytes: u64,
    items: usize,
    metadata: Vec<(PathBuf, Times, Option<u32>, bool, bool)>,
    skip_links: bool,
    nested: bool,
}

pub fn unpack(
    archive: &Catalogue,
    output: &Path,
    password: Option<&[u8]>,
    nested: bool,
    skip_links: bool,
) -> Result<UnpackReport> {
    ensure!(
        archive.unpack_supported(),
        "Managed extraction supports standalone ZIP/ZIP64 and plain TAR"
    );
    let output = fsops::target(output)?;
    ensure!(
        fsops::metadata(&output)?.is_none(),
        "Managed extraction needs a new output directory"
    );
    let parent = output.parent().context("Output has no parent")?;
    let work = tempfile::Builder::new()
        .prefix(".arcsafe-manager-")
        .tempdir_in(parent)?;
    let staged = work.path().join("files");
    fsops::create_dir(&staged)?;
    let mut state = Expansion {
        report: UnpackReport {
            nested_archives: 0,
            files: 0,
            hard_links_copied: 0,
            skipped_links: Vec::new(),
        },
        bytes: 0,
        items: 0,
        metadata: Vec::new(),
        skip_links,
        nested,
    };
    state.expand(archive, &staged, &staged, password, 0)?;
    // Directory headers can occur after their descendants.
    state.metadata.sort_by_key(|(path, _, _, _, directory)| {
        (*directory, std::cmp::Reverse(path.components().count()))
    });
    for (path, times, mode, read_only, directory) in state.metadata {
        apply_metadata(&path, times, mode, read_only, directory)?;
    }
    fsops::sync_dir(&staged)?;
    pack::publish_directory(&staged, &output)?;
    fsops::sync_dir(parent)?;
    Ok(state.report)
}

impl Expansion {
    fn reserve(&mut self, bytes: u64) -> Result<()> {
        self.bytes = self
            .bytes
            .checked_add(bytes)
            .context("Expansion size overflow")?;
        ensure!(
            self.bytes <= MAX_OUTPUT,
            "Managed extraction exceeds the 512 MiB expanded-output limit"
        );
        Ok(())
    }

    fn expand(
        &mut self,
        archive: &Catalogue,
        root: &Path,
        output: &Path,
        password: Option<&[u8]>,
        depth: usize,
    ) -> Result<()> {
        ensure!(depth <= MAX_DEPTH, "Archive nesting exceeds four levels");
        ensure!(
            archive.unpack_supported(),
            "Unsupported nested archive layout"
        );
        self.items = self
            .items
            .checked_add(archive.members.len())
            .context("Too many archive entries")?;
        ensure!(self.items <= MAX_ITEMS, "Expansion exceeds the entry limit");
        let mut source = archive.open()?;
        let mut zip = if archive.format == Format::Zip {
            Some(ZipArchive::new(BufReader::new(source.try_clone()?))?)
        } else {
            None
        };
        let mut verified = BTreeMap::<&str, (&Member, String)>::new();
        let mut nested_paths = Vec::new();
        for member in &archive.members {
            let path = output.join(&member.name);
            match member.kind {
                Kind::Directory => {
                    ensure!(member.size == 0, "Directory contains archive data");
                    fs::create_dir_all(&path)?;
                    self.metadata
                        .push((path, member.times, member.mode, false, true));
                }
                Kind::File => {
                    self.reserve(member.size)?;
                    fs::create_dir_all(path.parent().context("File has no parent")?)?;
                    let mut file = File::create_new(&path)?;
                    let digest = match member.data {
                        Data::Zip(index, crc) => read_zip_member(
                            zip.as_mut().context("Missing ZIP reader")?,
                            index,
                            crc,
                            member,
                            password,
                            &mut file,
                        )?,
                        Data::Tar(offset) => {
                            source.seek(SeekFrom::Start(offset))?;
                            let mut input = (&mut source).take(member.size);
                            transfer(&mut input, &mut file, member.size, None)?
                        }
                        Data::Shared(..) => anyhow::bail!("Unsupported managed extraction reader"),
                    };
                    file.sync_all()?;
                    self.report.files += 1;
                    if self.nested
                        && path
                            .extension()
                            .and_then(|ext| ext.to_str())
                            .is_some_and(|ext| {
                                ["zip", "zip64", "tar"]
                                    .iter()
                                    .any(|v| ext.eq_ignore_ascii_case(v))
                            })
                    {
                        nested_paths.push(path.clone());
                    }
                    verified.insert(&member.name, (member, digest));
                    self.metadata
                        .push((path, member.times, member.mode, member.read_only, false));
                }
                Kind::HardLink => {}
                Kind::Symlink => self.refuse_or_skip(root, &path)?,
                Kind::Special => anyhow::bail!("Unsupported special member {:?}", member.name),
            }
        }
        for link in archive
            .members
            .iter()
            .filter(|member| member.kind == Kind::HardLink)
        {
            let path = output.join(&link.name);
            let target = link
                .link_target
                .as_deref()
                .and_then(|name| plan::normalized_name(name, false).ok());
            let Some((member, digest)) = target.as_deref().and_then(|name| verified.get(name))
            else {
                self.refuse_or_skip(root, &path)?;
                continue;
            };
            ensure!(link.size == 0, "Hard link contains payload data");
            self.reserve(member.size)?;
            fs::create_dir_all(path.parent().context("Hard link has no parent")?)?;
            let mut file = File::create_new(&path)?;
            transfer(
                &mut BufReader::new(fsops::volume(&output.join(&member.name))?),
                &mut file,
                member.size,
                Some(&Check::Blake3(digest.clone())),
            )?;
            file.sync_all()?;
            self.metadata
                .push((path, member.times, member.mode, member.read_only, false));
            self.report.files += 1;
            self.report.hard_links_copied += 1;
        }
        ensure!(
            stamp(&source)? == archive.stamp,
            "Source changed while extracting"
        );
        fsops::identity_matches(&source, &archive.path)?;
        for path in nested_paths {
            ensure!(depth < MAX_DEPTH, "Archive nesting exceeds four levels");
            ensure!(
                self.report.nested_archives < MAX_ARCHIVES,
                "Too many nested archives"
            );
            let name = path
                .file_name()
                .context("Nested archive has no name")?
                .to_string_lossy();
            let directory = path.with_file_name(format!("{name}.unpacked"));
            let mut probe = fsops::volume(&path)?;
            let (format, split) = arcsafe_formats::detect(&mut probe)?;
            let is_tar = path
                .extension()
                .and_then(|ext| ext.to_str())
                .is_some_and(|ext| ext.eq_ignore_ascii_case("tar"));
            ensure!(
                !split && format == if is_tar { Format::Tar } else { Format::Zip },
                "Nested archive signature does not match its supported suffix: {name}"
            );
            drop(probe);
            fsops::create_dir(&directory)?;
            let child = catalogue(&path, None)?;
            self.report.nested_archives += 1;
            self.expand(&child, root, &directory, None, depth + 1)?;
        }
        Ok(())
    }

    fn refuse_or_skip(&mut self, root: &Path, path: &Path) -> Result<()> {
        let relative = path.strip_prefix(root)?.display().to_string();
        ensure!(
            self.skip_links,
            "Link {relative:?} cannot be safely materialized; explicitly enable skipping links"
        );
        self.report.skipped_links.push(relative);
        Ok(())
    }
}

fn apply_metadata(
    path: &Path,
    times: Times,
    mode: Option<u32>,
    read_only: bool,
    directory: bool,
) -> Result<()> {
    let mut values = FileTimes::new();
    if let Some(modified) = times.modified {
        values = values.set_modified(modified);
    }
    if let Some(accessed) = times.accessed {
        values = values.set_accessed(accessed);
    }
    #[cfg(windows)]
    if let Some(created) = times.created {
        use std::os::windows::fs::FileTimesExt;
        values = values.set_created(created);
    }
    #[cfg(windows)]
    let file = if directory {
        fsops::open_named(path, true)?
    } else {
        File::options().write(true).open(path)?
    };
    #[cfg(not(windows))]
    let file = File::open(path)?;
    file.set_times(values)?;
    if !directory {
        file.sync_all()?;
    }
    drop(file);
    #[cfg(unix)]
    if let Some(mode) = mode {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(path, fs::Permissions::from_mode(mode & 0o777))?;
    }
    #[cfg(windows)]
    if read_only {
        let mut permissions = fs::metadata(path)?.permissions();
        permissions.set_readonly(true);
        fs::set_permissions(path, permissions)?;
    }
    let _ = (mode, read_only);
    Ok(())
}
