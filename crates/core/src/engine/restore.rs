use super::{
    copy_payload, decode_member, open_recorded_source, seven_decoder, validate_retained_source,
};
use crate::{Mode, Refusal, RefusalKind, fsops, journal::Journal};
use anyhow::{Context, Result, ensure};
use arcsafe_formats::Entry;
mod native;
use std::{
    io::{self, Read, Write},
    path::Path,
};
use zip::{CompressionMethod, ZipWriter, write::SimpleFileOptions};

/// Rebuild a standalone archive from verified ranges still present in a shortened archive.
/// The output extension selects the format; ZIP also supports the legacy conversion.
pub fn restore(journal: &Path, destination: &Path) -> Result<usize> {
    restore_with_password(journal, destination, None)
}

pub fn restore_with_password(
    journal: &Path,
    destination: &Path,
    password: Option<&[u8]>,
) -> Result<usize> {
    let journal = Journal::open(&fsops::target(journal)?, false)?;
    let plan = &journal.plan;
    ensure!(
        plan.mode == Mode::MaxSpace,
        "Restore requires a Max-Space journal"
    );
    let destination = fsops::target(destination)?;
    ensure!(
        fsops::metadata(&destination)?.is_none(),
        Refusal::new(
            RefusalKind::OutputExists,
            format!("Restore destination exists: {}", destination.display())
        )
    );
    let (mut source, mut volumes) = open_recorded_source(&journal, false)?;
    #[cfg(windows)]
    fsops::verify_windows_source(plan, &source)?;
    let retained = validate_retained_source(&journal, &mut source, volumes.as_mut())?;
    let tar_first = retained_start(&journal, retained)?;
    let stays = |index: usize| retained_member(&journal, index, retained, tar_first);
    let selected: Vec<&Entry> = plan
        .entries
        .iter()
        .enumerate()
        .filter(|(index, _)| stays(*index))
        .map(|(_, entry)| entry)
        .collect();
    ensure!(
        !selected.is_empty(),
        "No complete archive members remain to restore"
    );
    if let Some(kind) = native::select(plan, &destination)? {
        let parent = destination
            .parent()
            .context("Missing restore destination folder")?;
        let mut temporary = tempfile::NamedTempFile::new_in(parent)?;
        native::rebuild(
            kind,
            &journal,
            &mut source,
            volumes.as_mut(),
            retained,
            tar_first,
            &selected,
            parent,
            temporary.as_file_mut(),
        )?;
        temporary.as_file_mut().sync_all()?;
        ensure!(
            validate_retained_source(&journal, &mut source, volumes.as_mut())? == retained,
            "The retained archive changed during restore"
        );
        temporary
            .persist_noclobber(&destination)
            .map_err(|err| err.error)?;
        fsops::sync_dir(parent)?;
        return Ok(selected.len());
    }
    let mut members = 0;
    let mut required = crate::plan::MARGIN;
    for (_, member) in plan.entries.iter().enumerate().filter(|(i, _)| stays(*i)) {
        members += 1;
        required = required
            .checked_add(member.size)
            .and_then(|n| n.checked_add(512 + 2 * member.path.len() as u64))
            .context("Restored archive size overflow")?;
    }
    ensure!(
        members != 0,
        "No complete archive members remain to restore"
    );
    let parent = destination
        .parent()
        .context("Missing restore destination folder")?;
    let available = fs2::available_space(parent)?;
    ensure!(
        available >= required,
        Refusal::new(
            RefusalKind::OutputSpace {
                available,
                required
            },
            format!(
                "Insufficient free space to restore: {available} bytes available, {required} needed"
            )
        )
    );
    let mut temporary = tempfile::NamedTempFile::new_in(parent)?;
    let mut zip = ZipWriter::new(temporary.as_file_mut());
    if plan.compressed_tar_sparse() {
        for segment in plan
            .solid_segments
            .iter()
            .filter(|segment| segment.first >= tar_first)
        {
            let entries = &plan.entries[segment.first..segment.last];
            arcsafe_formats::compressed_tar::decode(
                &mut source,
                plan.format,
                segment.start,
                segment.end,
                entries,
                segment.last == plan.entries.len(),
                |offset, input| {
                    if stays(segment.first + offset) {
                        add_member(&mut zip, &entries[offset], input)
                    } else {
                        copy_payload(&entries[offset], input, |_| Ok(())).map(|_| ())
                    }
                },
            )?;
        }
    } else {
        let seven = plan
            .seven_tail
            .as_ref()
            .map(|tail| seven_decoder(&mut source, volumes.as_mut(), tail))
            .transpose()?;
        let mut index = 0;
        while index < plan.entries.len() {
            let entry = &plan.entries[index];
            if !stays(index) {
                index += 1;
                continue;
            }
            if let Some(extent) = &entry.extent {
                if extent.method == 7 {
                    let group = plan.seven_group(index);
                    let entries = &plan.entries[group.clone()];
                    let decoder = seven.as_ref().context("Missing 7z directory")?;
                    let visit = |offset: usize, input: &mut dyn Read| {
                        add_member(&mut zip, &entries[offset], input)
                    };
                    if let Some(parts) = volumes.as_mut() {
                        decoder.decode_block(&mut parts.reader()?, entries, visit)?;
                    } else {
                        decoder.decode_block(&mut source, entries, visit)?;
                    }
                    index = group.end;
                    continue;
                }
                decode_member(
                    &mut source,
                    volumes.as_mut(),
                    plan,
                    entry,
                    password,
                    |input| add_member(&mut zip, entry, input),
                )?;
            } else {
                add_member(&mut zip, entry, &mut io::empty())?;
            }
            index += 1;
        }
    }
    zip.finish()?.sync_all()?;
    ensure!(
        validate_retained_source(&journal, &mut source, volumes.as_mut())? == retained,
        "The retained archive changed during restore"
    );
    temporary
        .persist_noclobber(&destination)
        .map_err(|err| err.error)?;
    fsops::sync_dir(parent)?;
    Ok(members)
}

pub(super) fn has_retained_members(journal: &Journal, retained: u64) -> bool {
    retained_start(journal, retained).is_ok_and(|tar_first| {
        (0..journal.plan.entries.len())
            .any(|index| retained_member(journal, index, retained, tar_first))
    })
}

fn retained_start(journal: &Journal, retained: u64) -> Result<usize> {
    let plan = &journal.plan;
    ensure!(
        !plan.format.single_compressed(),
        "A partly released compressed file has no complete remaining member to restore; resume using its journal and verified staging file"
    );
    if plan.compressed_tar_sparse() {
        ensure!(
            journal.state.solid_count > 0 || journal.state.solid_pending,
            "The archive has no released group"
        );
        Ok(plan
            .solid_segments
            .get(journal.state.solid_count + usize::from(journal.state.solid_pending))
            .map_or(plan.entries.len(), |segment| segment.first))
    } else {
        ensure!(
            retained < plan.original,
            "The archive has not been shortened"
        );
        Ok(0)
    }
}

fn retained_member(journal: &Journal, index: usize, retained: u64, tar_first: usize) -> bool {
    let entry = &journal.plan.entries[index];
    !entry.path.is_empty()
        && if journal.plan.compressed_tar_sparse() {
            index >= tar_first
        } else {
            entry.extent.as_ref().map_or_else(
                || journal.state.completed[index].is_none(),
                |extent| {
                    extent
                        .data
                        .checked_add(extent.packed)
                        .is_some_and(|end| end <= retained)
                },
            )
        }
}

fn add_member(
    zip: &mut ZipWriter<&mut std::fs::File>,
    entry: &Entry,
    input: &mut dyn Read,
) -> Result<()> {
    let options = SimpleFileOptions::default()
        .compression_method(CompressionMethod::Stored)
        .large_file(entry.size >= u64::from(u32::MAX));
    if entry.directory {
        zip.add_directory(&entry.path, options)?;
    } else {
        zip.start_file(&entry.path, options)?;
    }
    copy_payload(entry, input, |bytes| Ok(zip.write_all(bytes)?))
        .with_context(|| format!("Cannot restore {:?}", entry.path))?;
    Ok(())
}
