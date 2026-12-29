//! Grouped sparse release protocol for complete independently restartable member
//! intervals. Each interval is authorized only after its final member is durable.
use super::*;

#[cfg(not(windows))]
pub(super) fn run(
    _: &mut File,
    _: Option<&mut Volumes>,
    _: &mut Journal,
    _: Observer<'_>,
    _: Hook<'_>,
) -> Result<()> {
    bail!("Solid sparse release requires Windows NTFS")
}

#[cfg(windows)]
pub(super) fn run(
    source: &mut File,
    mut volumes: Option<&mut Volumes>,
    journal: &mut Journal,
    observer: Observer<'_>,
    hook: Hook<'_>,
) -> Result<()> {
    let compressed_tar = journal.plan.compressed_tar_sparse();
    let format = journal.plan.format;
    let decoder = if compressed_tar {
        None
    } else {
        Some(seven_decoder(
            source,
            volumes.as_deref_mut(),
            journal
                .plan
                .seven_tail
                .as_ref()
                .context("Missing 7z metadata tail")?,
        )?)
    };
    while !compressed_tar
        && journal
            .plan
            .entries
            .get(journal.state.count)
            .is_some_and(|entry| entry.extent.is_none())
    {
        let index = journal.state.count;
        publish_input(
            journal,
            index,
            &mut io::empty(),
            Some(source),
            observer,
            hook,
        )?;
    }
    while journal.state.solid_count < journal.plan.solid_segments.len() {
        let segment = journal.plan.solid_segments[journal.state.solid_count].clone();
        let recovering = journal.state.solid_pending;
        if !recovering {
            let entries = journal.plan.entries[segment.first..segment.last].to_vec();
            let expected = stamp(source)?;
            check_space_for(
                &journal.plan,
                entries
                    .iter()
                    .enumerate()
                    .filter(|(i, _)| segment.first + i >= journal.state.count)
                    .map(|(_, entry)| entry),
                "the next solid restart interval",
            )?;
            let final_group = segment.last == journal.plan.entries.len();
            let visit = |offset: usize, input: &mut dyn Read| {
                let index = segment.first + offset;
                let entry = &entries[offset];
                if let Some(hash) = &journal.state.completed[index] {
                    let (actual, size) = arcsafe_formats::hash_reader(input)?;
                    ensure!(
                        &actual == hash && size == entry.size,
                        "Solid replay differs from published output"
                    );
                    return Ok(());
                }
                check_space(&journal.plan, entry)?;
                observe_file(journal, entry, observer)?;
                let hash = stage(&journal.plan, entry, input, observer, hook)?;
                ensure!(
                    segment
                        .hashes
                        .get(offset)
                        .is_none_or(|expected| expected == &hash),
                    Damage("Restart output differs from its verified baseline")
                );
                ensure!(
                    stamp(source)? == expected,
                    "Source changed during solid extraction"
                );
                hook(Boundary::StageSynced)?;
                record_staged(journal, index, hash, hook)?;
                publish_staged(journal, Some(source), observer, hook)
            };
            let decode = |file: &mut dyn_source::Reader<'_>, visit| -> Result<()> {
                if compressed_tar {
                    arcsafe_formats::compressed_tar::decode(
                        file,
                        format,
                        segment.start,
                        segment.end,
                        &entries,
                        final_group,
                        visit,
                    )
                } else if segment.hashes.is_empty() {
                    decoder
                        .as_ref()
                        .context("Missing 7z decoder")?
                        .decode_block(file, &entries, visit)
                } else {
                    decoder
                        .as_ref()
                        .context("Missing 7z decoder")?
                        .decode_lzma2_segment(file, &entries, segment.start, segment.end, visit)
                }
            };
            if let Some(parts) = volumes.as_deref_mut() {
                decode(&mut dyn_source::Reader(&mut parts.reader()?), visit)?;
            } else {
                decode(&mut dyn_source::Reader(&mut source.try_clone()?), visit)?;
            }
            ensure!(
                journal.state.count == segment.last,
                "Incomplete solid restart interval"
            );
            journal.append_with_checkpoint(
                Record::SolidReady {
                    segment: journal.state.solid_count,
                },
                hook,
            )?;
            hook(Boundary::SolidReady)?;
        }
        release(
            source,
            volumes.as_deref_mut(),
            journal,
            &segment,
            recovering,
            observer,
            hook,
        )?;
    }
    ensure!(
        journal.state.count == journal.plan.entries.len(),
        "Incomplete solid extraction"
    );
    Ok(())
}

// One concrete borrowed reader type lets the same closure decode a single file
// or a joined split source without duplicating the member publication path.
#[cfg(windows)]
mod dyn_source {
    use std::io::{self, Read, Seek, SeekFrom};
    pub(super) trait ReadSeek: Read + Seek {}
    impl<T: Read + Seek> ReadSeek for T {}
    pub(super) struct Reader<'a>(pub &'a mut dyn ReadSeek);
    impl Read for Reader<'_> {
        fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
            self.0.read(buffer)
        }
    }
    impl Seek for Reader<'_> {
        fn seek(&mut self, position: SeekFrom) -> io::Result<u64> {
            self.0.seek(position)
        }
    }
}

#[cfg(windows)]
fn release(
    source: &mut File,
    mut volumes: Option<&mut Volumes>,
    journal: &mut Journal,
    segment: &crate::solid::Segment,
    recovering: bool,
    observer: Observer<'_>,
    hook: Hook<'_>,
) -> Result<()> {
    let _timing = profile::span(Stage::ReleaseProtocol);
    let plan = &journal.plan;
    let index = journal.state.solid_count;
    ensure!(
        journal.state.solid_pending,
        "Missing solid release authorization"
    );
    journal.check_record_space(&Record::SolidReleased {
        segment: index,
        allocated: u64::MAX,
    })?;
    let verify = |reader: &mut dyn_source::Reader<'_>| -> Result<()> {
        for &(start, end) in &segment.holes {
            plan.verify_sparse_range(reader, start, end)?;
        }
        Ok(())
    };
    if let Some(parts) = volumes.as_deref_mut() {
        parts.verify_sparse_layout(
            plan.volumes.as_ref().context("Missing split manifest")?,
            plan.split_cut_ids
                .as_deref()
                .context("Missing split identities")?,
        )?;
        if !recovering {
            verify(&mut dyn_source::Reader(&mut parts.reader()?))?;
        }
    } else if !recovering {
        verify(&mut dyn_source::Reader(source))?;
    }
    let mut held = Vec::new();
    for member in segment.first..segment.last {
        let entry = &plan.entries[member];
        let hash = journal.state.completed[member]
            .as_ref()
            .context("Missing solid published output")?;
        let path = output_path(plan, entry)?;
        fsops::same_device(source, &path)?;
        sync_publication(source, plan, &path, entry.directory)?;
        if entry.directory {
            verify_final(plan, entry, hash)?;
        } else {
            held.push(verified_file(&path, entry.size, hash)?);
        }
    }
    fsops::identity_matches(source, &plan.archive)?;
    fsops::single_link(source)?;
    ensure!(
        plan.ntfs_source.as_ref() == Some(&fsops::ntfs_id(source)?),
        "Solid source identity changed"
    );
    let mut punch = |file: &File, path: &Path, start: u64, end: u64| -> Result<()> {
        fsops::identity_matches(file, path)?;
        fsops::single_link(file)?;
        let length = file.metadata()?.len();
        profile::measure(Stage::SourceMutation, || arcsafe_ntfs::mark_sparse(file))?;
        profile::measure(Stage::SourceSync, || file.sync_all())?;
        hook(Boundary::SolidSparseMarked)?;
        profile::measure(Stage::SourceMutation, || {
            arcsafe_ntfs::punch(file, start, end)
        })?;
        hook(Boundary::SolidPartZeroed)?;
        profile::measure(Stage::SourceSync, || file.sync_all())?;
        ensure!(
            file.metadata()?.len() == length,
            "Solid sparse release changed a physical volume length"
        );
        Ok(())
    };
    let zeroed = |reader: &mut dyn_source::Reader<'_>| -> Result<()> {
        for &(start, end) in &segment.holes {
            plan::verify_zero_range(reader, start, end)?;
        }
        Ok(())
    };
    let allocated = if let Some(parts) = volumes {
        let manifest = plan.volumes.as_ref().context("Missing split manifest")?;
        for &(start, end) in &segment.holes {
            parts.sparse_range(manifest, start, end, &mut punch)?;
        }
        parts.verify_sparse_layout(
            manifest,
            plan.split_cut_ids
                .as_deref()
                .context("Missing split identities")?,
        )?;
        zeroed(&mut dyn_source::Reader(&mut parts.reader()?))?;
        parts.allocation()?
    } else {
        for &(start, end) in &segment.holes {
            punch(source, &plan.archive, start, end)?;
        }
        ensure!(
            source.metadata()?.len() == plan.original,
            "Solid source EOF changed"
        );
        zeroed(&mut dyn_source::Reader(source))?;
        fs2::FileExt::allocated_size(source)?
    };
    hook(Boundary::SolidSynced)?;
    let step = segment.holes.iter().map(|&(start, end)| end - start).sum();
    journal.append_with_checkpoint(
        Record::SolidReleased {
            segment: index,
            allocated,
        },
        hook,
    )?;
    hook(Boundary::SolidRecorded)?;
    observer(Event::Released {
        step,
        total: journal.state.hole_bytes,
        allocated: released_allocation(journal),
    })
}
