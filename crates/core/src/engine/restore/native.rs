use super::copy_payload;
use crate::{Refusal, RefusalKind, journal::Journal, plan::Plan, split::Volumes};
use anyhow::{Context, Result, bail, ensure};
use arcsafe_formats::{Entry, Format};
use std::{
    fs::File,
    io::{self, Read, Seek, SeekFrom, Write},
    path::Path,
};

mod zip_index;

#[derive(Clone, Copy)]
pub(super) enum Native {
    Zip { force_zip64: bool },
    Prefix(Format),
    CompressedTar,
}

/// A .zip destination remains compatible with older callers restoring other
/// formats. An original-format destination must actually be supported.
pub(super) fn select(plan: &Plan, destination: &Path) -> Result<Option<Native>> {
    let name = destination
        .file_name()
        .and_then(|n| n.to_str())
        .context("Restore destination must have a valid filename")?
        .to_ascii_lowercase();
    if name.ends_with(".zip") || name.ends_with(".zip64") || destination.extension().is_none() {
        if plan.format == Format::Zip && !plan.encrypted {
            return Ok(Some(Native::Zip {
                force_zip64: name.ends_with(".zip64"),
            }));
        }
        ensure!(
            !name.ends_with(".zip64"),
            "ZIP64 index restore requires unencrypted ZIP data; use .zip for conversion"
        );
        return Ok(None);
    }
    let suffix = match plan.format {
        Format::Tar => ".tar",
        Format::Ar => ".ar",
        Format::Rar => ".rar",
        Format::TarGzip => ".tar.gz",
        Format::TarBzip2 => ".tar.bz2",
        Format::TarXz => ".tar.xz",
        Format::TarZstd => ".tar.zst",
        _ => bail!(
            "Native restore is unavailable for this archive layout. Choose a .zip destination"
        ),
    };
    let matches = name.ends_with(suffix)
        || matches!(
            (plan.format, name.rsplit_once('.').map(|(_, ext)| ext)),
            (Format::Ar, Some("a"))
                | (Format::TarGzip, Some("tgz"))
                | (Format::TarBzip2, Some("tbz2"))
                | (Format::TarXz, Some("txz"))
                | (Format::TarZstd, Some("tzst"))
        );
    ensure!(matches, "Restore destination must use {suffix} or .zip");
    ensure!(
        !plan.encrypted && plan.volumes.is_none(),
        "Native restore of this multipart or encrypted layout is unavailable. Choose .zip"
    );
    if plan.format.compressed_tar() {
        ensure!(
            plan.compressed_tar_sparse(),
            "No independent compressed TAR groups available"
        );
        return Ok(Some(Native::CompressedTar));
    }
    if plan.format == Format::Rar {
        ensure!(
            plan.rar_cut
                .as_ref()
                .and_then(|cut| cut.native_footer(plan.original))
                .is_some(),
            "Native RAR restore requires independent single-volume framing without auxiliary records. Choose .zip"
        );
    }
    Ok(Some(Native::Prefix(plan.format)))
}

#[allow(clippy::too_many_arguments)]
pub(super) fn rebuild(
    kind: Native,
    journal: &Journal,
    source: &mut File,
    volumes: Option<&mut Volumes>,
    retained: u64,
    tar_first: usize,
    selected: &[&Entry],
    parent: &Path,
    output: &mut File,
) -> Result<()> {
    let plan = &journal.plan;
    let compressed_start = if matches!(kind, Native::CompressedTar) {
        plan.solid_segments
            .iter()
            .find(|segment| segment.first == tar_first)
            .context("Missing retained compression group")?
            .start
    } else {
        0
    };
    let required = match kind {
        Native::Zip { .. } => selected
            .iter()
            .try_fold(crate::plan::MARGIN, |total, entry| {
                let packed = entry.extent.as_ref().context("Missing ZIP extent")?.packed;
                total
                    .checked_add(packed)
                    .and_then(|n| n.checked_add(512 + 2 * entry.path.len() as u64))
                    .context("Restore size overflow")
            })?,
        Native::Prefix(_) => retained
            .checked_add(crate::plan::MARGIN)
            .context("Restore size overflow")?,
        Native::CompressedTar => plan
            .original
            .checked_sub(compressed_start)
            .and_then(|n| n.checked_add(crate::plan::MARGIN))
            .context("Restore size overflow")?,
    };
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
    let mut expected = selected.to_vec();
    expected.sort_by_key(|entry| entry.ordinal);
    match kind {
        Native::Zip { force_zip64 } => {
            if let Some(parts) = volumes {
                zip_index::write(&mut parts.reader()?, output, &expected, force_zip64)?;
            } else {
                zip_index::write(source, output, &expected, force_zip64)?;
            }
        }
        Native::Prefix(format) => {
            copy_range(source, output, 0, retained)?;
            match format {
                Format::Tar => output.write_all(&[0; 1024])?,
                Format::Ar => {}
                Format::Rar => output.write_all(
                    plan.rar_cut
                        .as_ref()
                        .and_then(|cut| cut.native_footer(plan.original))
                        .context("Missing independent RAR footer")?,
                )?,
                _ => unreachable!(),
            }
        }
        Native::CompressedTar => copy_range(
            source,
            output,
            compressed_start,
            plan.original - compressed_start,
        )?,
    }
    output.flush()?;
    verify(output, plan.format, &expected)?;
    Ok(())
}

pub(super) fn copy_range(
    source: &mut (impl Read + Seek),
    output: &mut impl Write,
    start: u64,
    length: u64,
) -> Result<()> {
    source.seek(SeekFrom::Start(start))?;
    ensure!(
        io::copy(&mut source.take(length), output)? == length,
        "Truncated retained archive range"
    );
    Ok(())
}

fn verify(output: &mut File, format: Format, expected: &[&Entry]) -> Result<()> {
    let mut inspection = arcsafe_formats::inspect(output, false)?;
    ensure!(
        inspection.format == format && !inspection.split && inspection.safe_refusal.is_none(),
        "Restored archive format or layout is invalid"
    );
    crate::plan::normalize_entries(&mut inspection.entries)?;
    ensure!(
        inspection.entries.len() == expected.len(),
        "Restored member count differs"
    );
    for (entry, original) in inspection.entries.iter().zip(expected) {
        ensure!(
            entry.path == original.path
                && entry.directory == original.directory
                && entry.size == original.size,
            "Restored archive directory differs from journal"
        );
        if format == Format::Zip {
            ensure!(
                entry.check == original.check
                    && entry.extent.as_ref().map(|e| e.method)
                        == original.extent.as_ref().map(|e| e.method),
                "Restored ZIP index differs from journal"
            );
        }
    }
    let mut seen = 0;
    arcsafe_formats::stream(output, format, None, |ordinal, input| {
        ensure!(ordinal == seen, "Restored archive member order differs");
        copy_payload(
            expected
                .get(ordinal)
                .context("Unexpected restored member")?,
            input,
            |_| Ok(()),
        )?;
        seen += 1;
        Ok(())
    })?;
    ensure!(
        seen == expected.len(),
        "Restored archive data is incomplete"
    );
    Ok(())
}
