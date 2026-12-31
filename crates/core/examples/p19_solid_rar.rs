//! Lab only. Run through lab/ntfs/p19_solid_rar.py on its two-member fixtures.
use anyhow::{Context, Result, ensure};
use rars::{
    Archive, ArchiveReadOptions, ArchiveReader, ArchiveVersion, Builder,
    codec::{
        rar29::Unpack29,
        rar50::{DecodeMode, Unpack50Decoder},
    },
};
use serde_json::{Value, json};
use std::{
    fs::{self, File},
    io::{self, Read, Seek, SeekFrom},
    ops::Range,
    sync::{Arc, Mutex},
};

const WINDOW: usize = 1 << 20;

fn generate() -> Result<()> {
    for (family, version) in [
        ("rar4", ArchiveVersion::Rar40),
        ("rar5", ArchiveVersion::Rar50),
    ] {
        for (kind, solid) in [("solid", true), ("control", false)] {
            let mut builder = Builder::new(version)
                .store(false)
                .solid(solid)
                .dictionary_size(Some(WINDOW as u64));
            for name in ["a.bin", "b.bin"] {
                builder.add_bytes(name.as_bytes().to_vec(), fs::read(name)?, None, None)?;
            }
            let path = format!("{family}-{kind}.rar");
            ensure!(!fs::exists(&path)?);
            builder.write_to_path(path.as_ref(), None)?;
        }
    }
    Ok(())
}

// The codec modules are doc-hidden, not a stable persistence API. Give the clone
// only the second payload. A fresh decoder receives exactly the same slice.
fn layout(path: &str) -> Result<Value> {
    let archive = ArchiveReader::read_path(path)?;
    let raw = fs::read(path)?;
    let a = fs::read("a.bin")?;
    let b = fs::read("b.bin")?;
    let solid = archive.is_solid();
    ensure!(a.len() == WINDOW && b.len() == WINDOW);
    let (first, second, version, warm, cold) = match archive {
        Archive::Rar15To40(rar) => {
            use rars::rar15_40::Block;
            let files: Vec<_> = rar
                .blocks
                .iter()
                .filter_map(|v| match v {
                    Block::File(f) => Some(f),
                    _ => None,
                })
                .collect();
            ensure!(files.len() == 2 && !files[0].is_solid() && files[1].is_solid() == solid);
            for f in &files {
                ensure!(!f.is_stored() && matches!(f.unp_ver, 29 | 36));
                ensure!((65536 << ((f.block.flags >> 5) & 7)) == WINDOW);
            }
            let first = files[0].packed_range.clone();
            let second = files[1].packed_range.clone();
            let mut decoder = Unpack29::new();
            ensure!(decoder.decode_non_solid_member(&raw[first.clone()], a.len())? == a);
            let decode = |mut d: Unpack29| {
                let input = &raw[second.clone()];
                if solid {
                    d.decode_member(input, b.len())
                } else {
                    d.decode_non_solid_member(input, b.len())
                }
            };
            let warm = decode(decoder.clone())?;
            let cold = decode(Unpack29::new());
            (first, second, files[1].unp_ver, warm, cold)
        }
        Archive::Rar50Plus(rar) => {
            use rars::rar50::Block;
            let files: Vec<_> = rar
                .blocks
                .iter()
                .filter_map(|v| match v {
                    Block::File(f) => Some(f),
                    _ => None,
                })
                .collect();
            ensure!(files.len() == 2);
            let one = files[0].decoded_compression_info()?;
            let two = files[1].decoded_compression_info()?;
            ensure!(!one.solid && two.solid == solid);
            for c in [one, two] {
                ensure!(c.method > 0 && c.dictionary_size == WINDOW as u64);
            }
            let first = files[0].block.data_range.clone();
            let second = files[1].block.data_range.clone();
            let mut decoder = Unpack50Decoder::new();
            ensure!(
                decoder.decode_member_with_dictionary(
                    &raw[first.clone()],
                    one.algorithm_version,
                    a.len(),
                    WINDOW,
                    false,
                    DecodeMode::Lz
                )? == a
            );
            let decode = |mut d: Unpack50Decoder| {
                d.decode_member_with_dictionary(
                    &raw[second.clone()],
                    two.algorithm_version,
                    b.len(),
                    WINDOW,
                    solid,
                    DecodeMode::Lz,
                )
            };
            let warm = decode(decoder.clone())?;
            let cold = decode(Unpack50Decoder::new());
            (first, second, two.algorithm_version, warm, cold)
        }
        _ => anyhow::bail!("Unexpected family"),
    };
    ensure!(warm == b, "In-process decode mismatch");
    Ok(json!({
        "solid":solid, "dictionary":WINDOW, "codec_version":version,
        "first":first, "second":second, "clone_matches":true,
        "fresh_matches":cold.as_ref().is_ok_and(|bytes| *bytes == b),
        "fresh_length":cold.as_ref().ok().map(Vec::len),
        "fresh_different_bytes":cold.as_ref().ok().map(|v|
            v.iter().zip(&b).filter(|(x,y)| x != y).count() + v.len().abs_diff(b.len())),
        "fresh_error":cold.err().map(|e| e.to_string())
    }))
}

#[derive(Default)]
struct Counts {
    bytes: u64,
    cached: u64,
    denied: u64,
}

struct Meter {
    file: File,
    prior: Range<u64>,
    deny: bool,
    cache: Option<File>,
    counts: Arc<Mutex<Counts>>,
}

impl Seek for Meter {
    fn seek(&mut self, from: SeekFrom) -> io::Result<u64> {
        self.file.seek(from)
    }
}

impl Read for Meter {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let pos = self.file.stream_position()?;
        let inside = self.prior.contains(&pos);
        if inside && self.deny && !buf.is_empty() {
            self.counts.lock().unwrap().denied += 1;
            return Err(io::Error::other("P19 prior payload unavailable"));
        }
        // Short reads at both edges keep header reads distinct from payload reads.
        let limit = if pos < self.prior.start {
            self.prior.start - pos
        } else if inside {
            self.prior.end - pos
        } else {
            u64::MAX
        };
        let n = buf.len().min(limit as usize);
        // Replay a saved packed copy in place of reading the original range.
        // This positive control costs the entire payload, not just a cursor.
        if inside && let Some(cache) = &mut self.cache {
            cache.seek(SeekFrom::Start(pos - self.prior.start))?;
            let read = cache.read(&mut buf[..n])?;
            self.file.seek(SeekFrom::Start(pos + read as u64))?;
            self.counts.lock().unwrap().cached += read as u64;
            return Ok(read);
        }
        let read = self.file.read(&mut buf[..n])?;
        if inside {
            self.counts.lock().unwrap().bytes += read as u64;
        }
        Ok(read)
    }
}

fn probe(path: &str, prior: Range<u64>, policy: &str, api: &str) -> Result<Value> {
    let counts = Arc::new(Mutex::new(Counts::default()));
    let file = File::open(path)?;
    ensure!(prior.start < prior.end && prior.end < file.metadata()?.len());
    let reader = Meter {
        file,
        prior,
        deny: policy == "deny",
        cache: matches!(policy, "cache" | "damaged")
            .then(|| File::open(format!("{path}.{policy}")))
            .transpose()?,
        counts: counts.clone(),
    };
    let options = || {
        ArchiveReadOptions::with_optional_password(None)
            .with_rar50_decode_workers(1)
            .with_rar50_dictionary_size_limit(256 << 20)
    };
    let archive = ArchiveReader::read_reader_with_options(reader, options())?;
    let parsed = {
        let counts = counts.lock().unwrap();
        ensure!(counts.cached == 0 && counts.denied == 0);
        counts.bytes
    };
    let result = (|| -> Result<Vec<u8>> {
        if api == "open_member" {
            let mut bytes = Vec::new();
            archive.open_member(1, options())?.read_to_end(&mut bytes)?;
            Ok(bytes)
        } else {
            ensure!(api == "read_members_at");
            archive
                .read_members_at_with_options(&[1], options())?
                .remove(0)
                .context("Missing member")
        }
    })();
    let expected = fs::read("b.bin")?;
    let counts = counts.lock().unwrap();
    Ok(json!({
        "header_phase_prior_bytes":parsed, "decode_prior_bytes":counts.bytes - parsed,
        "denied_reads":counts.denied, "cached_bytes":counts.cached,
        "matches": result.as_ref().is_ok_and(|v| *v == expected),
        "error":result.err().map(|e| e.to_string())
    }))
}

fn main() -> Result<()> {
    let args: Vec<_> = std::env::args().skip(1).collect();
    let result = match args.as_slice() {
        [op] if op == "generate" => return generate(),
        [op, name] if op == "layout" => layout(name)?,
        [op, name, start, end, policy, api] if op == "probe" => {
            ensure!(matches!(
                policy.as_str(),
                "allow" | "deny" | "cache" | "damaged"
            ));
            probe(name, start.parse()?..end.parse()?, policy, api)?
        }
        _ => anyhow::bail!("Use lab/ntfs/p19_solid_rar.py"),
    };
    println!("{result}");
    Ok(())
}
