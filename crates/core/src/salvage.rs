use crate::{Refusal, RefusalKind, engine::copy_payload, fsops, plan};
use anyhow::{Context, Result, ensure};
use arcsafe_formats::{Entry, Extent};
use serde::Serialize;
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs::File,
    io::{Read, Seek, Write},
    path::{Path, PathBuf},
};

mod zip_scan;

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum SalvageState {
    Recoverable,
    Recovered,
    Corrupt,
    Missing,
    Unsupported,
    Unsafe,
    NotRecovered,
}

#[derive(Clone, Debug, Serialize)]
pub struct SalvageEntry {
    pub path: String,
    pub size: Option<u64>,
    pub directory: bool,
    pub offset: u64,
    pub state: SalvageState,
    pub reason: String,
    pub blake3: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub descriptor_warning: Option<String>,
}

#[derive(Clone, Debug, Serialize)]
pub struct SalvageReport {
    pub source: PathBuf,
    pub source_sha256: String,
    pub inventory_complete: bool,
    pub inventory_warning: Option<String>,
    pub output: Option<PathBuf>,
    pub entries: Vec<SalvageEntry>,
    pub error: Option<String>,
}

impl SalvageReport {
    pub fn requires_skip_confirmation(&self) -> bool {
        !self.inventory_complete
            || self.entries.iter().any(|entry| {
                !matches!(
                    entry.state,
                    SalvageState::Recoverable | SalvageState::Recovered
                )
            })
    }

    pub fn recoverable_count(&self) -> usize {
        self.entries
            .iter()
            .filter(|e| e.state == SalvageState::Recoverable)
            .count()
    }
}

#[derive(Clone)]
pub struct SalvagePreview {
    report: SalvageReport,
    candidates: Vec<Candidate>,
}

impl SalvagePreview {
    pub fn report(&self) -> &SalvageReport {
        &self.report
    }
}

#[derive(Clone)]
struct Candidate {
    report: SalvageEntry,
    entry: Option<Entry>,
}

impl Candidate {
    fn new(path: String, size: Option<u64>, directory: bool, offset: u64) -> Self {
        Self {
            report: SalvageEntry {
                path,
                size,
                directory,
                offset,
                state: SalvageState::Recoverable,
                reason: String::new(),
                blake3: None,
                descriptor_warning: None,
            },
            entry: None,
        }
    }
    fn fail(&mut self, state: SalvageState, reason: &str) {
        self.report.state = state;
        self.report.reason = reason.into();
        self.report.blake3 = None;
        self.entry = None;
    }
}

fn fingerprint(file: &mut File) -> Result<String> {
    file.rewind()?;
    let mut hash = Sha256::new();
    let mut buffer = vec![0; 128 * 1024];
    loop {
        let n = file.read(&mut buffer)?;
        if n == 0 {
            break;
        }
        hash.update(&buffer[..n]);
    }
    Ok(hash
        .finalize()
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect::<String>())
}

/// After local header parsing, reject conflicting intervals and paths before
/// decoding or publishing any member. Use the same normalization as extraction.
fn check_candidates(candidates: &mut [Candidate]) -> Result<()> {
    let mut intervals: Vec<(u64, u64, usize)> = Vec::new();
    for (index, candidate) in candidates.iter_mut().enumerate() {
        let Some(entry) = &mut candidate.entry else {
            continue;
        };
        match plan::normalized_name(&entry.path, entry.directory) {
            Ok(name) if !name.is_empty() => entry.path = name,
            _ => {
                candidate.fail(SalvageState::Unsafe, "Unsafe or reserved archive path");
                continue;
            }
        }
        let Some(Extent {
            header,
            data,
            packed,
            ..
        }) = entry.extent.as_ref()
        else {
            continue;
        };
        if entry.directory && entry.size != 0 {
            candidate.fail(SalvageState::Corrupt, "Directory contains payload");
            continue;
        }
        intervals.push((
            *header,
            data.checked_add(*packed).context("Member range overflow")?,
            index,
        ));
    }
    intervals.sort_unstable();
    let mut conflicts = BTreeSet::new();
    let mut furthest = None;
    for (start, end, index) in intervals {
        if let Some((prior_end, prior)) = furthest
            && start < prior_end
        {
            conflicts.insert(index);
            conflicts.insert(prior);
        }
        if furthest.is_none_or(|(prior_end, _)| end > prior_end) {
            furthest = Some((end, index))
        }
    }
    for index in conflicts {
        candidates[index].fail(SalvageState::Corrupt, "Overlapping ZIP member ranges");
    }

    struct Claim {
        spelling: String,
        representative: usize,
        explicit: Option<(usize, bool)>,
    }
    let mut claims = BTreeMap::<String, Claim>::new();
    let mut conflicts = BTreeSet::new();
    for (index, candidate) in candidates.iter().enumerate() {
        let Some(entry) = &candidate.entry else {
            continue;
        };
        let parts: Vec<_> = entry.path.split('/').collect();
        for count in 1..=parts.len() {
            let prefix = parts[..count].join("/");
            let explicit = (count == parts.len()).then_some((index, entry.directory));
            let key = plan::path_key(&prefix);
            if let Some(claim) = claims.get_mut(&key) {
                let different = claim.spelling != prefix;
                let existing_file = claim.explicit.is_some_and(|(_, dir)| !dir);
                let new_file = explicit.is_some_and(|(_, dir)| !dir);
                if different
                    || existing_file
                    || new_file
                    || (explicit.is_some() && claim.explicit.is_some())
                {
                    conflicts.insert(index);
                    conflicts.insert(claim.representative);
                    if let Some((owner, _)) = claim.explicit {
                        conflicts.insert(owner);
                    }
                }
                if claim.explicit.is_none() {
                    claim.explicit = explicit;
                }
            } else {
                claims.insert(
                    key,
                    Claim {
                        spelling: prefix,
                        representative: index,
                        explicit,
                    },
                );
            }
        }
    }
    for index in conflicts {
        candidates[index].fail(
            SalvageState::Unsafe,
            "Duplicate or conflicting archive path",
        );
    }
    let mut remaining: Vec<Entry> = candidates.iter().filter_map(|c| c.entry.clone()).collect();
    // Defensive final validation includes the same index/path budgets as Safe.
    plan::normalize_entries(&mut remaining)?;
    Ok(())
}

fn scan_candidate(file: &mut File, candidate: &mut Candidate) {
    let Some(entry) = &candidate.entry else {
        return;
    };
    let extent = entry.extent.as_ref().unwrap();
    let result = if extent.method == 8 {
        zip_scan::verify_deflate(file, entry)
    } else {
        let mut hash = None;
        arcsafe_formats::direct(file, extent, |input| {
            hash = Some(copy_payload(entry, input, |_| Ok(()))?);
            Ok(())
        })
        .and_then(|_| hash.context("Missing salvage digest"))
    };
    match result {
        Ok(hash) => {
            candidate.report.path = entry.path.clone();
            candidate.report.blake3 = Some(hash);
            candidate.report.reason = "Size and CRC verified".into();
        }
        Err(error) => candidate.fail(SalvageState::Corrupt, &format!("{error:#}")),
    }
}

pub fn scan_salvage(source: &Path) -> Result<SalvagePreview> {
    let source = plan::input_path(source)?;
    ensure!(
        crate::split::Volumes::open(&source)?.is_none(),
        "Multi-volume archives are outside single-file salvage"
    );
    let mut file = fsops::volume(&source)?;
    let hash = fingerprint(&mut file)?;
    let (mut candidates, warning) = zip_scan::scan(&mut file)?;
    check_candidates(&mut candidates)?;
    for candidate in &mut candidates {
        scan_candidate(&mut file, candidate);
    }
    ensure!(
        fingerprint(&mut file)? == hash,
        "Source changed during salvage scan"
    );
    fsops::identity_matches(&file, &source)?;
    let report = SalvageReport {
        source,
        source_sha256: hash,
        inventory_complete: warning.is_none(),
        inventory_warning: warning,
        output: None,
        entries: candidates.iter().map(|c| c.report.clone()).collect(),
        error: None,
    };
    Ok(SalvagePreview { report, candidates })
}

fn create_parents(root: &Path, entry: &Entry) -> Result<PathBuf> {
    ensure!(
        fsops::metadata(root)?.is_some_and(|m| m.is_dir()) && root.canonicalize()? == root,
        "Salvage output root changed"
    );
    let mut path = root.to_path_buf();
    let mut components = entry.path.split('/').peekable();
    while let Some(component) = components.next() {
        path.push(component);
        if components.peek().is_some() || entry.directory {
            fsops::ensure_dir(&path)?;
            ensure!(path.canonicalize()? == path, "Salvage directory changed");
        }
    }
    ensure!(
        path.parent()
            .context("Missing salvage parent")?
            .canonicalize()?
            == path.parent().unwrap(),
        "Salvage parent changed"
    );
    Ok(path)
}

fn recover(file: &mut File, root: &Path, candidate: &Candidate) -> Result<()> {
    let entry = candidate
        .entry
        .as_ref()
        .context("Missing verified salvage entry")?;
    let path = create_parents(root, entry)?;
    if entry.directory {
        return Ok(());
    }
    let mut staged =
        tempfile::NamedTempFile::new_in(path.parent().context("Missing output parent")?)?;
    let mut hash = None;
    arcsafe_formats::direct(file, entry.extent.as_ref().unwrap(), |input| {
        hash = Some(copy_payload(entry, input, |bytes| {
            Ok(staged.write_all(bytes)?)
        })?);
        Ok(())
    })?;
    ensure!(
        hash == candidate.report.blake3,
        "Salvage payload changed after review"
    );
    staged.as_file().sync_all()?;
    ensure!(
        path.parent().unwrap().canonicalize()? == path.parent().unwrap(),
        "Salvage parent changed"
    );
    staged.persist_noclobber(&path).map_err(|e| e.error)?;
    fsops::sync_dir(path.parent().unwrap())
}

/// Writes only independently verified members to a fresh directory. The
/// reviewed fingerprint and payload digests must still match at execution.
pub fn salvage(
    preview: &SalvagePreview,
    output: &Path,
    skip_damaged: bool,
) -> Result<SalvageReport> {
    let mut report = preview.report.clone();
    ensure!(
        !report.requires_skip_confirmation() || skip_damaged,
        "Explicit skip-damaged confirmation is required for damaged or unknown members"
    );
    ensure!(
        report.recoverable_count() > 0,
        "No verified members are available to recover"
    );
    let output = fsops::target(output)?;
    ensure!(
        fsops::metadata(&output)?.is_none(),
        Refusal::new(
            RefusalKind::OutputExists,
            "Salvage requires a new output directory"
        )
    );
    let mut source = fsops::volume(&report.source)?;
    ensure!(
        fingerprint(&mut source)? == report.source_sha256,
        "Source changed after salvage scan; scan again"
    );
    let parent = output.parent().context("Missing output parent")?;
    let required = preview
        .candidates
        .iter()
        .filter_map(|c| c.entry.as_ref())
        .try_fold(plan::MARGIN, |n, e| {
            n.checked_add(e.size)
                .and_then(|n| n.checked_add(4096 + 2 * e.path.len() as u64))
                .context("Salvage size overflow")
        })?;
    let caps = crate::filesystem::at_path(parent)?;
    ensure!(
        preview
            .candidates
            .iter()
            .filter_map(|c| c.entry.as_ref())
            .all(|e| caps.accepts_file(e.size)),
        "A recovered file exceeds the destination filesystem limit"
    );
    let available = fs2::available_space(parent)?;
    ensure!(
        available >= required,
        Refusal::new(
            RefusalKind::OutputSpace {
                available,
                required
            },
            "Insufficient space for verified salvage members"
        )
    );
    fsops::create_dir(&output)?;
    ensure!(
        output.canonicalize()? == output && fsops::metadata(&output)?.is_some_and(|m| m.is_dir()),
        "Salvage output root changed"
    );
    report.output = Some(output.clone());
    for (candidate, row) in preview.candidates.iter().zip(&mut report.entries) {
        if candidate.entry.is_none() {
            continue;
        }
        if report.error.is_some() {
            row.state = SalvageState::NotRecovered;
            row.reason = "Recovery stopped after an error".into();
            continue;
        }
        match recover(&mut source, &output, candidate) {
            Ok(()) => {
                row.state = SalvageState::Recovered;
                row.reason = "Verified and published".into();
            }
            Err(error) => {
                row.state = SalvageState::NotRecovered;
                row.reason = format!("{error:#}");
                report.error = Some(row.reason.clone());
            }
        }
    }
    if fingerprint(&mut source)? != report.source_sha256 {
        report.error = Some("Source changed during salvage".into());
    }
    fsops::identity_matches(&source, &report.source)?;
    let mut staged = tempfile::NamedTempFile::new_in(&output)?;
    serde_json::to_writer_pretty(&mut staged, &report)?;
    staged.write_all(b"\n")?;
    staged.as_file().sync_all()?;
    staged
        .persist_noclobber(output.join(".arcsafe-salvage.json"))
        .map_err(|e| e.error)?;
    fsops::sync_dir(&output)?;
    Ok(report)
}
