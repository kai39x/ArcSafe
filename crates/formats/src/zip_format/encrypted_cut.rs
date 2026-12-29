//! A bounded single-member ZIP view. The zip crate performs authenticated AES
//! decoding; no password or derived key is included in the cut index.
use super::*;
use std::collections::BTreeMap;

pub const ZIP_AES_METHOD: u16 = 99;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct AesMember {
    name: Vec<u8>,
    flags: u16,
    crc: u32,
    extra: [u8; 7],
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ZipAesCut {
    pub(super) members: BTreeMap<usize, AesMember>,
}

fn aes_extra(mut extra: &[u8]) -> Result<[u8; 7]> {
    let mut found = None;
    while !extra.is_empty() {
        ensure!(extra.len() >= 4, "Truncated ZIP extra field");
        let id = word(extra, 0);
        let len = usize::from(word(extra, 2));
        let data = extra.get(4..4 + len).context("Truncated ZIP extra data")?;
        if id == 0x9901 {
            ensure!(
                found.is_none() && len == 7,
                "Invalid or duplicate ZIP AES extra field"
            );
            found = Some(data.try_into()?);
        }
        extra = &extra[4 + len..];
    }
    found.context("Encrypted ZIP member is not WinZip AES")
}

impl AesMember {
    pub(super) fn new(
        name: &[u8],
        flags: u16,
        crc: u32,
        local: &[u8],
        central: &[u8],
    ) -> Result<Self> {
        let extra = aes_extra(local)?;
        ensure!(
            extra == aes_extra(central)?,
            "ZIP AES local and central fields disagree"
        );
        Ok(Self {
            name: name.to_vec(),
            flags,
            crc,
            extra,
        })
    }

    pub(super) fn check(&self) -> Check {
        if word(&self.extra, 0) == 1 {
            Check::Crc32(self.crc)
        } else {
            Check::Decoder
        }
    }

    fn validate(&self, entry: &Entry) -> Result<()> {
        let extent = entry.extent.as_ref().context("Missing ZIP AES extent")?;
        let version = word(&self.extra, 0);
        let method = word(&self.extra, 5);
        let overhead = match self.extra[4] {
            1 => 20,
            2 => 24,
            3 => 28,
            _ => bail!("Unsupported ZIP AES strength"),
        };
        ensure!(
            matches!(version, 1 | 2)
                && &self.extra[2..4] == b"AE"
                && matches!(method, 0 | 8)
                && (version != 2 || self.crc == 0)
                && self.flags & !0x080f == 0
                && self.flags & 1 != 0
                && !self.name.is_empty()
                && self.name.len() <= MAX_NAME.min(u16::MAX as usize)
                && extent.method == ZIP_AES_METHOD
                && extent.packed >= overhead
                && extent.header < extent.data
                && extent.data - extent.header >= (30 + self.name.len() + 11) as u64
                && (method != 0 || extent.packed - overhead == entry.size)
                && entry.check
                    == if entry.directory {
                        Check::Directory
                    } else {
                        self.check()
                    },
            "Invalid ZIP AES member in cut index"
        );
        Ok(())
    }

    // Regenerate only the single member's central record, with its local
    // header offset rebased to zero. ZIP64 sizes and directory offset are
    // represented explicitly so the encrypted payload can remain on disk.
    fn tail(&self, entry: &Entry, central_offset: u64) -> Result<Vec<u8>> {
        let extent = entry.extent.as_ref().context("Missing ZIP AES extent")?;
        let size64 = entry.size >= u64::from(u32::MAX);
        let packed64 = extent.packed >= u64::from(u32::MAX);
        let mut extra = Vec::new();
        if size64 || packed64 {
            put16(&mut extra, 1);
            put16(&mut extra, 8 * (u16::from(size64) + u16::from(packed64)));
            if size64 {
                put64(&mut extra, entry.size);
            }
            if packed64 {
                put64(&mut extra, extent.packed);
            }
        }
        put16(&mut extra, 0x9901);
        put16(&mut extra, 7);
        extra.extend_from_slice(&self.extra);
        let mut tail = Vec::new();
        put32(&mut tail, 0x02014b50);
        put16(&mut tail, 51); // made by
        put16(&mut tail, 51); // extraction version
        put16(&mut tail, self.flags);
        put16(&mut tail, ZIP_AES_METHOD);
        put32(&mut tail, 0); // DOS time/date are irrelevant to AES
        put32(&mut tail, self.crc);
        put32(&mut tail, u32::try_from(extent.packed).unwrap_or(u32::MAX));
        put32(&mut tail, u32::try_from(entry.size).unwrap_or(u32::MAX));
        put16(&mut tail, self.name.len() as u16);
        put16(&mut tail, extra.len() as u16);
        put16(&mut tail, 0); // comment length
        put16(&mut tail, 0); // disk
        put16(&mut tail, 0); // attributes
        put32(&mut tail, if entry.directory { 16 } else { 0 });
        put32(&mut tail, 0); // local header position
        tail.extend_from_slice(&self.name);
        tail.extend_from_slice(&extra);
        let central_size = tail.len() as u64;
        let wide = central_offset >= u64::from(u32::MAX);
        if wide {
            let zip64 = central_offset
                .checked_add(central_size)
                .context("ZIP64 offset overflow")?;
            put32(&mut tail, 0x06064b50);
            put64(&mut tail, 44);
            put16(&mut tail, 45);
            put16(&mut tail, 45);
            put32(&mut tail, 0);
            put32(&mut tail, 0);
            put64(&mut tail, 1);
            put64(&mut tail, 1);
            put64(&mut tail, central_size);
            put64(&mut tail, central_offset);
            put32(&mut tail, 0x07064b50);
            put32(&mut tail, 0);
            put64(&mut tail, zip64);
            put32(&mut tail, 1);
        }
        put32(&mut tail, 0x06054b50);
        put16(&mut tail, 0);
        put16(&mut tail, 0);
        put16(&mut tail, 1);
        put16(&mut tail, 1);
        put32(&mut tail, central_size as u32);
        put32(&mut tail, u32::try_from(central_offset).unwrap_or(u32::MAX));
        put16(&mut tail, 0);
        Ok(tail)
    }
}

fn put16(data: &mut Vec<u8>, n: u16) {
    data.extend_from_slice(&n.to_le_bytes());
}
fn put32(data: &mut Vec<u8>, n: u32) {
    data.extend_from_slice(&n.to_le_bytes());
}
fn put64(data: &mut Vec<u8>, n: u64) {
    data.extend_from_slice(&n.to_le_bytes());
}

impl ZipAesCut {
    pub fn journal_bytes(&self) -> u64 {
        self.members
            .values()
            .map(|m| m.name.len() as u64 * 4 + 200)
            .sum()
    }

    pub fn validate(&self, entries: &[Entry]) -> Result<()> {
        ensure!(
            !self.members.is_empty() && self.journal_bytes() <= 16 * 1024 * 1024,
            "Invalid or oversized ZIP AES cut index"
        );
        let mut count = 0;
        for entry in entries {
            if let Some(member) = self.members.get(&entry.ordinal) {
                member.validate(entry)?;
                count += 1;
            } else {
                ensure!(
                    entry.directory
                        && entry
                            .extent
                            .as_ref()
                            .is_some_and(|e| e.method == 0 && e.packed == 0),
                    "ZIP AES profile requires every regular file to be authenticated"
                );
            }
        }
        ensure!(
            count == self.members.len(),
            "ZIP AES cut index contains unknown members"
        );
        Ok(())
    }

    pub fn decode(
        &self,
        file: &mut (impl Read + Seek),
        entry: &Entry,
        password: Option<&[u8]>,
        visit: impl FnOnce(&mut dyn Read) -> Result<()>,
    ) -> Result<()> {
        let extent = entry.extent.as_ref().context("Missing ZIP AES extent")?;
        let member = self
            .members
            .get(&entry.ordinal)
            .context("Missing ZIP AES member")?;
        member.validate(entry)?;
        let end = extent
            .data
            .checked_add(extent.packed)
            .context("ZIP AES range overflow")?;
        ensure!(
            end <= file.seek(SeekFrom::End(0))?,
            "ZIP AES payload is not retained"
        );
        let len = end - extent.header;
        let tail = member.tail(entry, len)?;
        let mut archive = zip::ZipArchive::new(MemberView {
            file,
            start: extent.header,
            length: len,
            tail,
            position: 0,
        })?;
        let mut item = archive
            .by_index_decrypt(0, password.context(ArchivePassword)?)
            .map_err(zip_open_error)?;
        ensure!(
            item.encrypted()
                && item.size() == entry.size
                && item.compressed_size() == extent.packed
                && item.name_raw() == member.name,
            "ZIP AES reconstructed entry differs from plan"
        );
        visit(&mut item)?;
        // Force a final read even for a zero-byte entry; zip verifies the MAC
        // at EOF, including ciphertext not consumed by a decompressor.
        let mut byte = [0];
        ensure!(
            item.read(&mut byte)? == 0,
            Damage("ZIP AES decoder did not finish the payload")
        );
        Ok(())
    }
}

struct MemberView<'a, R> {
    file: &'a mut R,
    start: u64,
    length: u64,
    tail: Vec<u8>,
    position: u64,
}

impl<R: Read + Seek> Read for MemberView<'_, R> {
    fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
        let n = if self.position < self.length {
            self.file
                .seek(SeekFrom::Start(self.start + self.position))?;
            self.file.take(self.length - self.position).read(out)?
        } else {
            let offset = usize::try_from(self.position - self.length).unwrap_or(usize::MAX);
            self.tail.get(offset..).unwrap_or_default().read(out)?
        };
        self.position += n as u64;
        Ok(n)
    }
}

impl<R> Seek for MemberView<'_, R> {
    fn seek(&mut self, pos: SeekFrom) -> io::Result<u64> {
        let end = self
            .length
            .checked_add(self.tail.len() as u64)
            .ok_or_else(|| io::Error::other("ZIP view length overflow"))?;
        self.position = match pos {
            SeekFrom::Start(n) => Some(n),
            SeekFrom::End(n) => end.checked_add_signed(n),
            SeekFrom::Current(n) => self.position.checked_add_signed(n),
        }
        .ok_or_else(|| io::Error::other("Invalid ZIP view seek"))?;
        Ok(self.position)
    }
}
