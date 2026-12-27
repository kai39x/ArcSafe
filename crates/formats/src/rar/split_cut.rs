//! Independent RAR4/5 volume members. A decoder receives a synthetic set of
//! the member's original fragments, with the original volume framing retained.
use super::*;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct Part {
    length: u64,
    prefix: u64,
    member_end: u64,
    footer: Vec<u8>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct Fragment {
    part: usize,
    header: u64,
    data: u64,
    end: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct SplitCut {
    parts: Vec<Part>,
    members: Vec<Vec<Fragment>>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    stored: Vec<usize>,
}

impl SplitCut {
    pub(super) fn journal_bytes(&self) -> u64 {
        self.parts
            .iter()
            .map(|part| part.footer.len() as u64 * 4 + 256)
            .sum::<u64>()
            + self
                .members
                .iter()
                .map(|member| member.len() as u64 * 160 + 64)
                .sum::<u64>()
    }

    fn offsets(&self) -> Result<Vec<u64>> {
        let mut offsets = vec![0u64];
        for part in &self.parts {
            offsets.push(
                offsets
                    .last()
                    .unwrap()
                    .checked_add(part.length)
                    .context("RAR volume length overflow")?,
            );
        }
        Ok(offsets)
    }

    fn extent(&self, fragments: &[Fragment], offsets: &[u64]) -> Result<Extent> {
        let first = fragments.first().context("Empty RAR member")?;
        let last = fragments.last().context("Empty RAR member")?;
        let base = *offsets.get(first.part).context("Unknown RAR part")?;
        let end = offsets
            .get(last.part)
            .context("Unknown RAR part")?
            .checked_add(last.end)
            .context("RAR extent overflow")?;
        let data = base
            .checked_add(first.data)
            .context("RAR extent overflow")?;
        Ok(Extent {
            header: base
                .checked_add(first.header)
                .context("RAR extent overflow")?,
            data,
            packed: end.checked_sub(data).context("Invalid RAR member extent")?,
            method: RAR_MEMBER_METHOD,
        })
    }

    pub(super) fn validate(&self, entries: &[Entry], lengths: &[u64], cut: &RarCut) -> Result<()> {
        ensure!(
            self.parts.len() == lengths.len()
                && (2..=256).contains(&lengths.len())
                && entries.len() == self.members.len()
                && !entries.is_empty(),
            "Invalid RAR split plan"
        );
        ensure!(
            self.stored.iter().all(|&ordinal| ordinal < entries.len())
                && self.stored.windows(2).all(|pair| pair[0] < pair[1]),
            "Invalid Stored RAR member index"
        );
        let offsets = self.offsets()?;
        for (part, length) in self.parts.iter().zip(lengths) {
            ensure!(
                part.length == *length
                    && (8..=MAX_RAR_CUT_HEADER).contains(&part.prefix)
                    && part.prefix < part.member_end
                    && (1..=MAX_RAR_CUT_FOOTER).contains(&part.footer.len())
                    && part.member_end <= part.length.saturating_sub(part.footer.len() as u64),
                "Invalid RAR volume framing"
            );
        }
        let last = self.parts.last().unwrap();
        ensure!(
            cut.prefix_len == self.parts[0].prefix
                && cut.footer == last.footer
                && cut.member_end == offsets[self.parts.len() - 1] + last.member_end,
            "Invalid RAR set framing"
        );
        let mut ordered: Vec<_> = entries.iter().collect();
        ordered.sort_unstable_by_key(|entry| entry.ordinal);
        let mut part_index = 0;
        let mut cursor = self.parts[0].prefix;
        for (ordinal, entry) in ordered.into_iter().enumerate() {
            let fragments = &self.members[ordinal];
            ensure!(
                entry.ordinal == ordinal
                    && entry.extent.as_ref() == Some(&self.extent(fragments, &offsets)?),
                "RAR entry differs from its fragment index"
            );
            if self.stored.binary_search(&ordinal).is_ok() {
                ensure!(
                    !entry.directory
                        && fragments.iter().try_fold(0u64, |size, f| {
                            size.checked_add(f.end.checked_sub(f.data)?)
                        }) == Some(entry.size),
                    "Invalid Stored RAR fragment lengths"
                );
            }
            for (index, fragment) in fragments.iter().enumerate() {
                if cursor == self.parts[part_index].member_end && part_index + 1 < self.parts.len()
                {
                    part_index += 1;
                    cursor = self.parts[part_index].prefix;
                }
                ensure!(
                    fragment.part == part_index
                        && fragment.header == cursor
                        && fragment.header < fragment.data
                        && fragment.data <= fragment.end
                        && fragment.data - fragment.header <= MAX_RAR_CUT_HEADER
                        && fragment.end <= self.parts[part_index].member_end,
                    "RAR fragment does not cover the validated member area"
                );
                if index + 1 < fragments.len() {
                    ensure!(
                        fragment.end == self.parts[part_index].member_end
                            && part_index + 1 < self.parts.len(),
                        "RAR continuation must cross a volume boundary"
                    );
                }
                cursor = fragment.end;
            }
            ensure!(
                if entry.directory {
                    fragments.len() == 1
                        && fragments[0].data == fragments[0].end
                        && entry.check == Check::Directory
                } else {
                    matches!(entry.check, Check::Crc32(_))
                },
                "RAR member checksum is missing"
            );
        }
        ensure!(
            part_index + 1 == self.parts.len() && cursor == last.member_end,
            "Incomplete RAR volume index"
        );
        Ok(())
    }
}

struct RawFragment {
    header: u64,
    data: u64,
    end: u64,
    size: u64,
    crc: Option<u32>,
    before: bool,
    after: bool,
    stored: bool,
}

fn producer_marker(file: &mut File, range: Range<usize>, crc: u32) -> Result<bool> {
    if range.len() > 128 {
        return Ok(false);
    }
    file.seek(SeekFrom::Start(range.start as u64))?;
    let mut bytes = vec![0; range.len()];
    file.read_exact(&mut bytes)?;
    Ok(crc32fast::hash(&bytes) == crc
        && bytes
            .strip_prefix(b"rars/")
            .and_then(|bytes| bytes.strip_suffix(b"\nmarker-schema=1\n"))
            .is_some_and(|version| {
                !version.is_empty()
                    && version
                        .iter()
                        .all(|b| b.is_ascii_alphanumeric() || b".-+".contains(b))
            }))
}

fn raw_volume(archive: &rars::Archive, file: &mut File) -> Result<(Part, Vec<RawFragment>)> {
    ensure!(
        !archive.is_solid()
            && archive.truncation().is_none()
            && archive.header_damage().is_empty()
            && archive.skipped_blocks().is_empty(),
        "Split Max-Space requires undamaged non-solid RAR volumes"
    );
    let length = file.metadata()?.len();
    let mut records = Vec::new();
    let (prefix, end, footer_start) = match archive {
        rars::Archive::Rar15To40(a) => {
            use rars::rar15_40::Block;
            let Some((Block::End(end), blocks)) = a.blocks.split_last() else {
                bail!("Missing RAR4 volume end")
            };
            ensure!(
                a.sfx_offset == 0
                    && !a.main.has_encrypted_headers()
                    && !a.main.has_recovery_record()
                    && end.block.offset as u64 + u64::from(end.block.head_size) == length,
                "RAR4 volume framing requires Safe"
            );
            if let Some(crc) = end.data_crc {
                file.rewind()?;
                let mut hash = crc32fast::Hasher::new();
                let mut reader = file.take(end.block.offset as u64);
                let mut buf = [0; 64 * 1024];
                loop {
                    let n = reader.read(&mut buf)?;
                    if n == 0 {
                        break;
                    }
                    hash.update(&buf[..n]);
                }
                ensure!(
                    reader.limit() == 0 && hash.finalize() == crc,
                    "RAR4 volume CRC mismatch"
                );
            }
            let mut prefix = 7 + u64::from(a.main.head_size);
            let mut member_end = end.block.offset as u64;
            for (index, block) in blocks.iter().enumerate() {
                let member = match block {
                    Block::File(member) => member,
                    Block::NewSub(service)
                        if service.file.name == b"RARS"
                            && service.file.block.flags == 0xc000
                            && service.file.method == 0x30
                            && service.file.pack_size == service.file.unp_size
                            && producer_marker(
                                file,
                                service.file.packed_range.clone(),
                                service.file.file_crc,
                            )? =>
                    {
                        if index == 0 && service.file.block.offset as u64 == prefix {
                            prefix = service.file.packed_range.end as u64;
                        } else if index + 1 == blocks.len()
                            && service.file.packed_range.end == end.block.offset
                        {
                            member_end = service.file.block.offset as u64;
                        } else {
                            bail!("Unexpected RAR4 producer placement");
                        }
                        continue;
                    }
                    _ => bail!("RAR4 volume auxiliary block requires Safe"),
                };
                ensure!(
                    !member.is_solid()
                        && !member.is_encrypted()
                        && (0x30..=0x35).contains(&member.method)
                        && (member.is_stored() || matches!(member.unp_ver, 29 | 36))
                        && member
                            .block
                            .offset
                            .checked_add(usize::from(member.block.head_size))
                            == Some(member.packed_range.start)
                        && member.packed_range.len() as u64 == member.pack_size,
                    "RAR4 volume member requires Safe"
                );
                records.push(RawFragment {
                    header: member.block.offset as u64,
                    data: member.packed_range.start as u64,
                    end: member.packed_range.end as u64,
                    size: member.unp_size,
                    crc: Some(member.file_crc),
                    before: member.is_split_before(),
                    after: member.is_split_after(),
                    stored: member.is_stored(),
                });
            }
            (prefix, member_end, end.block.offset as u64)
        }
        rars::Archive::Rar50Plus(a) => {
            use rars::rar50::Block;
            let Some((Block::End(end), blocks)) = a.blocks.split_last() else {
                bail!("Missing RAR5 volume end")
            };
            ensure!(
                a.sfx_offset == 0
                    && !a.main.encrypted_headers
                    && !a.main.has_recovery_record()
                    && a.main.block.data_range.is_empty()
                    && end.block.data_range.is_empty()
                    && end.block.data_range.end as u64 <= length
                    && length - end.block.data_range.end as u64 <= 16,
                "RAR5 volume framing requires Safe"
            );
            file.seek(SeekFrom::Start(end.block.data_range.end as u64))?;
            let mut padding = [0u8; 16];
            let remaining = (length - end.block.data_range.end as u64) as usize;
            file.read_exact(&mut padding[..remaining])?;
            ensure!(
                padding[..remaining].iter().all(|&b| b == 0),
                "Nonzero RAR volume padding requires Safe"
            );
            let mut prefix = a.main.block.data_range.end as u64;
            let mut member_end = end.block.offset as u64;
            for (index, block) in blocks.iter().enumerate() {
                let member = match block {
                    Block::File(member) => member,
                    Block::Service(service)
                        if index + 1 == blocks.len()
                            && service.name == b"QO"
                            && !service.encrypted
                            && !service.is_split_before()
                            && !service.is_split_after()
                            && service.block.data_range.end == end.block.offset =>
                    {
                        member_end = service.block.offset as u64;
                        continue;
                    }
                    Block::Service(service)
                        if service.name == b"RARS"
                            && service.block.flags == 6
                            && service.file_flags == 4
                            && !service.encrypted
                            && service.compression_info == 0
                            && service.block.data_range.len() as u64 == service.unpacked_size
                            && producer_marker(
                                file,
                                service.block.data_range.clone(),
                                service.data_crc32.context("Missing producer CRC")?,
                            )? =>
                    {
                        if index == 0 && service.block.offset as u64 == prefix {
                            prefix = service.block.data_range.end as u64;
                        } else if index + 1 == blocks.len()
                            && service.block.data_range.end == end.block.offset
                        {
                            member_end = service.block.offset as u64;
                        } else {
                            bail!("Unexpected RAR5 producer placement");
                        }
                        continue;
                    }
                    _ => bail!("RAR5 volume auxiliary block requires Safe"),
                };
                let compression = member.decoded_compression_info()?;
                ensure!(
                    !member.encrypted
                        && !member.is_redirection()
                        && member.compression_info & 0x40 == 0
                        && member.file_flags & 8 == 0
                        && compression.method <= 5
                        && (member.is_stored()
                            || compression.dictionary_size <= RAR_DICTIONARY_LIMIT)
                        && member.block.data_range.len() as u64 == member.packed_size(),
                    "RAR5 volume member requires Safe"
                );
                records.push(RawFragment {
                    header: member.block.offset as u64,
                    data: member.block.data_range.start as u64,
                    end: member.block.data_range.end as u64,
                    size: member.unpacked_size,
                    crc: member.data_crc32,
                    before: member.is_split_before(),
                    after: member.is_split_after(),
                    stored: member.is_stored(),
                });
            }
            (prefix, member_end, end.block.offset as u64)
        }
        _ => bail!("This split RAR version requires Safe"),
    };
    ensure!(
        !records.is_empty()
            && (8..=MAX_RAR_CUT_HEADER).contains(&prefix)
            && (1..=MAX_RAR_CUT_FOOTER as u64).contains(&length.saturating_sub(footer_start)),
        "Unsupported empty RAR volume or framing"
    );
    file.seek(SeekFrom::Start(footer_start))?;
    let mut footer = vec![0; (length - footer_start) as usize];
    file.read_exact(&mut footer)?;
    Ok((
        Part {
            length,
            prefix,
            member_end: end,
            footer,
        },
        records,
    ))
}

fn prove(
    files: &mut [File],
    archives: &[rars::Archive],
    entries: &[Entry],
) -> Result<(RarCut, Vec<Entry>)> {
    let mut cut = SplitCut {
        parts: Vec::new(),
        members: Vec::new(),
        stored: Vec::new(),
    };
    let mut checks = Vec::new();
    let mut stored = false;
    let mut pending = false;
    let mut packed = 0u64;
    for (index, (file, archive)) in files.iter_mut().zip(archives).enumerate() {
        let (part, records) = raw_volume(archive, file)?;
        cut.parts.push(part);
        for raw in records {
            ensure!(raw.before == pending, "Invalid RAR continuation sequence");
            if !raw.before {
                cut.members.push(Vec::new());
                stored = raw.stored;
                packed = 0;
            }
            let entry = entries
                .get(cut.members.len() - 1)
                .context("Unexpected RAR logical member")?;
            ensure!(
                raw.size == entry.size && raw.stored == stored && raw.data <= raw.end,
                "RAR fragment size or compression changed"
            );
            packed = packed
                .checked_add(raw.end - raw.data)
                .context("RAR packed size overflow")?;
            let group = cut.members.last_mut().unwrap();
            if let Some(previous) = group.last() {
                ensure!(
                    previous.part + 1 == index,
                    "RAR continuation is not on the next volume"
                );
            }
            group.push(Fragment {
                part: index,
                header: raw.header,
                data: raw.data,
                end: raw.end,
            });
            pending = raw.after;
            if !pending {
                ensure!(
                    !stored || packed == entry.size,
                    "Stored RAR member length differs"
                );
                if stored && !entry.directory && group.len() > 1 {
                    cut.stored.push(entry.ordinal);
                }
                checks.push(if entry.directory {
                    Check::Directory
                } else {
                    Check::Crc32(raw.crc.context("RAR Max-Space requires final file CRC32")?)
                });
            }
        }
    }
    ensure!(
        !pending && checks.len() == entries.len() && !entries.is_empty(),
        "Incomplete RAR member set"
    );
    let offsets = cut.offsets()?;
    let last = cut.parts.last().context("Missing RAR volume")?;
    let mut indexed = entries.to_vec();
    for (entry, check) in indexed.iter_mut().zip(checks) {
        entry.extent = Some(cut.extent(&cut.members[entry.ordinal], &offsets)?);
        entry.check = check;
    }
    let framing = RarCut {
        prefix_len: cut.parts[0].prefix,
        member_end: offsets[cut.parts.len() - 1] + last.member_end,
        footer: last.footer.clone(),
        split: Some(cut),
    };
    framing.validate_split(
        &indexed,
        &files
            .iter()
            .map(|file| Ok(file.metadata()?.len()))
            .collect::<Result<Vec<_>>>()?,
    )?;
    // Check all original fragments with the format decoder before permitting a cut.
    let total = entries.iter().try_fold(0u64, |sum, entry| {
        sum.checked_add(entry.size)
            .context("RAR output size overflow")
    })?;
    rars::test_volumes_with_options(archives, options().with_max_total_output_bytes(total))?;
    // Prove that every independent synthetic member can be decoded before
    // any of the original volume framing is destroyed.
    for entry in &indexed {
        decode_split_rar_range(files, entry, &framing, |input| {
            ensure!(
                io::copy(input, &mut io::sink())? == entry.size,
                "Independent RAR member size mismatch"
            );
            Ok(())
        })
        .with_context(|| {
            format!(
                "Independent RAR member failed verification: {:?}",
                entry.path
            )
        })?;
    }
    Ok((framing, indexed))
}

impl RarCut {
    /// Volume base and joined payload range for each fragment of a split Stored member.
    pub fn split_stored_ranges(&self, ordinal: usize) -> Result<Vec<(u64, Range<u64>)>> {
        let Some(split) = &self.split else {
            return Ok(Vec::new());
        };
        if split.stored.binary_search(&ordinal).is_err() {
            return Ok(Vec::new());
        }
        let offsets = split.offsets()?;
        let fragments = split
            .members
            .get(ordinal)
            .context("Missing Stored RAR member")?;
        Ok(fragments
            .iter()
            .map(|fragment| {
                let base = offsets[fragment.part];
                (base, base + fragment.data..base + fragment.end)
            })
            .collect())
    }
}

pub(super) fn index(files: &mut [File], info: &mut Inspection) -> Result<()> {
    let archives = open_volumes(files)?;
    let members = rars::volume_members(&archives)?;
    index_members(members, info)?;
    if info.safe_refusal.is_none() {
        match prove(files, &archives, &info.entries) {
            Ok((cut, entries)) => {
                info.entries = entries;
                info.rar_cut = Some(cut);
            }
            Err(error) => info.max_refusal = Some(format!("{error:#}")),
        }
    } else {
        info.max_refusal = info.safe_refusal.clone();
    }
    Ok(())
}

pub fn decode_split_rar_range(
    files: &[File],
    entry: &Entry,
    cut: &RarCut,
    visit: impl FnOnce(&mut dyn Read) -> Result<()>,
) -> Result<()> {
    let split = cut.split.as_ref().context("Missing RAR volume framing")?;
    let fragments = split
        .members
        .get(entry.ordinal)
        .context("Missing RAR fragment index")?;
    let mut volumes = Vec::with_capacity(fragments.len());
    for (index, fragment) in fragments.iter().enumerate() {
        let part = &split.parts[fragment.part];
        let file = files
            .get(fragment.part)
            .context("Retained RAR volume missing")?;
        ensure!(
            fragment.end <= file.metadata()?.len(),
            "RAR fragment extends beyond retained volume"
        );
        let mut volume = rars::ArchiveReader::read_reader_with_options(
            MemberSource {
                file: file.try_clone()?,
                prefix: part.prefix,
                member: fragment.header..fragment.end,
                footer: part.footer.clone(),
                pos: 0,
            },
            options()
                .with_max_header_count(5)
                .with_max_header_bytes(2 * MAX_RAR_CUT_HEADER),
        )?;
        let member = volume.members().next().context("Missing RAR fragment")?;
        ensure!(
            volume.members().count() == 1
                && !volume.is_solid()
                && volume.truncation().is_none()
                && member.meta.is_split_before == (index != 0)
                && member.meta.is_split_after == (index + 1 < fragments.len())
                && !member.meta.is_encrypted
                && member.meta.unpacked_size == entry.size
                && member.meta.is_directory == entry.directory
                && member.meta.packed_size == fragment.end - fragment.data,
            "RAR fragment differs from journal"
        );
        // The synthetic set ends after this logical member. Keep the original
        // consecutive volume numbers and replace only the parsed end flag.
        let last = index + 1 == fragments.len();
        match &mut volume {
            rars::Archive::Rar15To40(a) => {
                if let Some(rars::rar15_40::Block::End(end)) = a.blocks.last_mut() {
                    end.block.flags = (end.block.flags & !3) | u16::from(!last);
                    end.data_crc = None;
                } else {
                    bail!("Missing RAR4 member end")
                }
            }
            rars::Archive::Rar50Plus(a) => {
                if let Some(rars::rar50::Block::End(end)) = a.blocks.last_mut() {
                    end.flags = (end.flags & !1) | u64::from(!last);
                } else {
                    bail!("Missing RAR5 member end")
                }
            }
            _ => bail!("Unexpected RAR fragment family"),
        }
        volumes.push(volume);
    }
    if entry.directory {
        return visit(&mut io::empty());
    }
    std::thread::scope(|scope| {
        let (send, recv) = sync_channel(1);
        let worker = scope.spawn(move || -> Result<()> {
            let mut count = 0;
            rars::extract_volumes_to_with_options(
                &volumes,
                options()
                    .with_max_member_output_bytes(entry.size)
                    .with_max_total_output_bytes(entry.size),
                |_| {
                    count += 1;
                    if count != 1 {
                        return Err(rars::Error::InvalidArgument("Unexpected RAR member"));
                    }
                    Ok(Box::new(MemberWriter(send.clone())))
                },
            )?;
            ensure!(count == 1, "Missing decoded RAR member");
            finish_member(Some(send))?;
            Ok(())
        });
        let result = visit(&mut MemberReader {
            channel: recv,
            chunk: io::Cursor::new(Vec::new()),
            eof: false,
        });
        let decoded = worker
            .join()
            .map_err(|_| anyhow::anyhow!("RAR decoder worker panicked"))?;
        match (result, decoded) {
            (Err(error), _) => Err(error),
            (Ok(()), decoded) => decoded,
        }
    })
}
