use super::{Boundary, Request, Status, WARNING, deletion_enabled};
use crate::{
    Mode, PackFormat, PackRequest,
    fsops::{self, flush_dir},
    pack, plan,
};
use anyhow::{Context, Result, ensure};
use arcsafe_formats::{Check, Entry, hash_reader};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use std::{
    collections::BTreeSet,
    fs::{File, FileTimes, OpenOptions},
    io::{self, BufReader, Read, Seek, Write},
    os::windows::fs::{FileTimesExt, MetadataExt, OpenOptionsExt},
    path::{Path, PathBuf},
    time::SystemTime,
};
use zip::ZipArchive;

const MAX_FILES: usize = 4096;
const MAX_BATCH_FILES: usize = 64;
const MAX_RECORD: u64 = 8 * 1024 * 1024;
const PLAN_NAME: &str = "pack-v1.journal";
type Identity = (String, u64);

#[derive(Deserialize, Serialize)]
struct Fingerprint {
    size: u64,
    crc: u32,
    blake3: String,
}

#[derive(Deserialize, Serialize)]
struct Source {
    name: String,
    id: Identity,
    created: SystemTime,
    modified: SystemTime,
    fingerprint: Fingerprint,
}

#[derive(Deserialize, Serialize)]
struct Plan {
    root: Identity,
    folder: Identity,
    level: u8,
    batches: Vec<Vec<Source>>,
}

#[derive(Deserialize, Serialize)]
struct Authorized {
    bytes: u64,
    digest: String,
}

#[derive(Deserialize, Serialize)]
enum Completion {
    Released,
    Kept,
}

struct BatchState {
    authorization: Option<Authorized>,
    completion: Option<Completion>,
}

struct Job {
    path: PathBuf,
    root: PathBuf,
    root_handle: File,
    folder_handle: File,
    _lock: File,
    plan: Plan,
}

pub fn start(
    request: &Request,
    confirmed: bool,
    mut observe: impl FnMut(Boundary) -> bool,
) -> Result<Status> {
    admit(confirmed)?;
    ensure!(
        (1..=9).contains(&request.level),
        "Choose compression level 1–9"
    );
    ensure!(request.batch_bytes != 0, "Batch size must be positive");
    ensure!(
        (1..=MAX_FILES).contains(&request.sources.len()),
        "Select 1–{MAX_FILES} regular files"
    );
    let path = fsops::target(&request.job)?;
    let root = path
        .parent()
        .context("Job must have an existing parent")?
        .to_path_buf();
    let root_handle = pin_directory(&root)?;
    let root_id = fsops::ntfs_id(&root_handle)?;
    flush_dir(
        &root_handle,
        root.parent()
            .context("Use a subdirectory below the volume root")?,
    )?;
    flush_dir(&root_handle, &root)?;
    ensure!(
        fsops::metadata(&path)?.is_none(),
        "The job folder already exists"
    );

    let mut files = Vec::with_capacity(request.sources.len());
    for selected in &request.sources {
        let full = fsops::target(selected)?;
        ensure!(
            full.parent() == Some(root.as_path()),
            "Select regular files next to the new job folder"
        );
        let name = full
            .file_name()
            .and_then(|name| name.to_str())
            .context("Invalid source name")?;
        let mut file = fsops::release_part(&full, true)?;
        let id = check_file(&file, &full, &root_id.0)?;
        let meta = file.metadata()?;
        let fingerprint = transfer(&mut BufReader::new(&mut file), meta.len(), &mut io::sink())?;
        files.push(Source {
            name: name.to_owned(),
            id,
            created: meta.created()?,
            modified: meta.modified()?,
            fingerprint,
        });
    }
    let mut batches = Vec::new();
    let mut batch = Vec::new();
    let mut bytes = 0u64;
    for source in files {
        if !batch.is_empty()
            && (batch.len() == MAX_BATCH_FILES
                || bytes.saturating_add(source.fingerprint.size) > request.batch_bytes)
        {
            batches.push(std::mem::take(&mut batch));
            bytes = 0;
        }
        bytes = bytes
            .checked_add(source.fingerprint.size)
            .context("Batch length overflow")?;
        batch.push(source);
    }
    batches.push(batch);
    validate_sources(&batches, &root_id.0)?;
    fsops::create_dir(&path)?;
    let folder_handle = pin_directory(&path)?;
    let plan = Plan {
        root: root_id,
        folder: fsops::ntfs_id(&folder_handle)?,
        level: request.level,
        batches,
    };
    let lock = fsops::lock_sidecar(&path.join(".arcsafe-pack-lock"))?;
    let job = Job {
        path,
        root,
        root_handle,
        folder_handle,
        _lock: lock,
        plan,
    };
    job.write_record(PLAN_NAME, &job.plan)?;
    flush_dir(&job.root_handle, &job.root)?;
    if !observe(Boundary::Planned) {
        return status_of(&job.states()?, &job.plan);
    }
    job.run(&mut observe)
}

pub fn resume(
    path: &Path,
    confirmed: bool,
    mut observe: impl FnMut(Boundary) -> bool,
) -> Result<Status> {
    admit(confirmed)?;
    Job::open(path)?.run(&mut observe)
}

pub fn status(path: &Path) -> Result<Status> {
    let job = Job::open(path)?;
    let states = job.states()?;
    job.check_archive_records(&states)?;
    status_of(&states, &job.plan)
}

pub fn restore(path: &Path, output: &Path) -> Result<usize> {
    let job = Job::open(path)?;
    let states = job.states()?;
    let output = fsops::target(output)?;
    let parent = output.parent().context("Restore output has no parent")?;
    ensure!(
        parent == job.root,
        "Restore into a new sibling folder beside the job"
    );
    ensure!(
        fsops::metadata(&output)?.is_none(),
        "Restore output already exists"
    );
    ensure!(
        states.iter().any(|state| state.authorization.is_some()),
        "No verified batches are recorded yet"
    );
    let work = tempfile::Builder::new()
        .prefix(".arcsafe-pack-restore-")
        .tempdir_in(parent)?;
    let staging = work.path().join("files");
    fsops::create_dir(&staging)?;
    let mut count = 0;
    for (index, state) in states.iter().enumerate() {
        if let Some(record) = &state.authorization {
            let mut archive = job.archive(index)?;
            check_archive_stamp(&mut archive, record)?;
            verify_zip(&mut archive, &job.plan.batches[index], Some(&staging))?;
            count += job.plan.batches[index].len();
        }
    }
    flush_dir(&job.root_handle, &staging)?;
    pack::publish_directory(&staging, &output)?;
    flush_dir(&job.root_handle, parent)?;
    Ok(count)
}

fn admit(confirmed: bool) -> Result<()> {
    ensure!(confirmed, "{WARNING} Explicit confirmation is required.");
    ensure!(
        deletion_enabled(),
        "This build has no qualified Max-Space Pack deletion profile"
    );
    Ok(())
}

impl Job {
    fn open(path: &Path) -> Result<Self> {
        let path = fsops::target(path)?;
        let root = path
            .parent()
            .context("Job folder has no parent")?
            .to_path_buf();
        let root_handle = pin_directory(&root)?;
        let folder_handle = pin_directory(&path)?;
        let lock_path = path.join(".arcsafe-pack-lock");
        ensure!(
            fsops::metadata(&lock_path)?.is_some_and(|meta| meta.is_file()),
            "Missing Pack job lock"
        );
        let lock = OpenOptions::new()
            .read(true)
            .write(true)
            .custom_flags(0x0020_0000)
            .open(lock_path)?;
        fs2::FileExt::try_lock_exclusive(&lock).context("Another process holds the Pack job")?;
        let plan: Plan =
            read_record(&path.join(PLAN_NAME))?.context("Missing Max-Space Pack journal")?;
        ensure!(
            plan.folder == fsops::ntfs_id(&folder_handle)?
                && plan.root == fsops::ntfs_id(&root_handle)?
                && plan.folder.0 == plan.root.0
                && (1..=9).contains(&plan.level),
            "Job or source directory identity has changed"
        );
        validate_sources(&plan.batches, &plan.root.0)?;
        Ok(Self {
            path,
            root,
            root_handle,
            folder_handle,
            _lock: lock,
            plan,
        })
    }

    fn run(&self, observe: &mut impl FnMut(Boundary) -> bool) -> Result<Status> {
        let mut states = self.states()?;
        self.check_archive_records(&states)?;
        for (index, state) in states.iter_mut().enumerate() {
            if state.completion.is_some() {
                continue;
            }
            let batch = &self.plan.batches[index];
            let output = self.path.join(batch_name(index));
            if state.authorization.is_none() {
                // Before a durable authorization every original must still be intact.
                let mut allocated = 0u64;
                for source in batch {
                    let file = self
                        .original(source)?
                        .context("An original disappeared before authorization")?;
                    allocated = allocated
                        .checked_add(
                            fsops::allocated_bytes(&file)?.context("Missing source allocation")?,
                        )
                        .context("Batch allocation overflow")?;
                }
                if fsops::metadata(&output)?.is_none() {
                    let staged = self
                        .path
                        .join(format!("batch-{:05}.pending.zip", index + 1));
                    if fsops::metadata(&staged)?.is_none() {
                        pack(
                            &PackRequest {
                                sources: batch
                                    .iter()
                                    .map(|file| self.root.join(&file.name))
                                    .collect(),
                                output: staged.clone(),
                                format: PackFormat::Zip,
                                level: self.plan.level,
                                part_bytes: None,
                            },
                            None,
                            |_| {},
                        )?;
                    }
                    let mut file = fsops::volume(&staged)?;
                    verify_zip(&mut file, batch, None)?;
                    let packed =
                        fsops::allocated_bytes(&file)?.context("Missing archive allocation")?;
                    drop(file);
                    if packed >= allocated {
                        std::fs::remove_file(&staged)?;
                        self.write_record(&done_name(index), &Completion::Kept)?;
                        state.completion = Some(Completion::Kept);
                        if !observe(Boundary::Recorded) {
                            break;
                        }
                        continue;
                    }
                    flush_dir(&self.folder_handle, &self.path)?;
                    if !observe(Boundary::Staged) {
                        break;
                    }
                    fsops::publish(&staged, &output, Mode::Safe)?;
                    flush_dir(&self.folder_handle, &self.path)?;
                    if !observe(Boundary::Named) {
                        break;
                    }
                }
                let mut archive = self.archive(index)?;
                verify_zip(&mut archive, batch, None)?;
                ensure!(
                    fsops::allocated_bytes(&archive)?.context("Missing archive allocation")?
                        < allocated,
                    "Published batch cannot reclaim allocated space"
                );
                // This also covers restart after the rename and before its journal record.
                flush_dir(&self.folder_handle, &self.path)?;
                flush_dir(&self.root_handle, &self.root)?;
                archive.rewind()?;
                let (digest, bytes) = hash_reader(&mut archive)?;
                let record = Authorized { bytes, digest };
                self.write_record(&ready_name(index), &record)?;
                state.authorization = Some(record);
                if !observe(Boundary::Authorized) {
                    break;
                }
            }
            // Keep the verified archive handle open and deny writes/deletes
            // until all source unlinks and the completion record are durable.
            let mut archive = self.archive(index)?;
            check_archive_stamp(
                &mut archive,
                state
                    .authorization
                    .as_ref()
                    .context("Missing batch authorization")?,
            )?;
            verify_zip(&mut archive, batch, None)?;
            for source in batch {
                if let Some(file) = self.original(source)? {
                    arcsafe_ntfs::unlink_verified_file(&file)?;
                    drop(file);
                    if !observe(Boundary::Unlinked) {
                        return status_of(&states, &self.plan);
                    }
                }
            }
            flush_dir(&self.root_handle, &self.root)?;
            for source in batch {
                ensure!(
                    fsops::metadata(&self.root.join(&source.name))?.is_none(),
                    "An original name has reappeared"
                );
            }
            if !observe(Boundary::SourceSynced) {
                break;
            }
            self.write_record(&done_name(index), &Completion::Released)?;
            state.completion = Some(Completion::Released);
            if !observe(Boundary::Recorded) {
                break;
            }
        }
        status_of(&states, &self.plan)
    }

    fn original(&self, source: &Source) -> Result<Option<File>> {
        let path = self.root.join(&source.name);
        if fsops::metadata(&path)?.is_none() {
            return Ok(None);
        }
        let mut file = fsops::release_part(&path, true)?;
        let id = check_file(&file, &path, &self.plan.root.0)?;
        let meta = file.metadata()?;
        ensure!(
            id == source.id
                && meta.created()? == source.created
                && meta.modified()? == source.modified
                && meta.len() == source.fingerprint.size,
            "Original changed: {}",
            path.display()
        );
        let result = transfer(
            &mut BufReader::new(&mut file),
            source.fingerprint.size,
            &mut io::sink(),
        )?;
        matches_source(source, &result)?;
        Ok(Some(file))
    }

    fn archive(&self, index: usize) -> Result<File> {
        let file = fsops::volume(&self.path.join(batch_name(index)))?;
        ensure!(
            self.plan.folder.0 == arcsafe_ntfs::local_volume(&file)?,
            "Archive crosses volumes"
        );
        Ok(file)
    }

    fn write_record(&self, name: &str, value: &impl Serialize) -> Result<()> {
        let json = serde_json::to_vec(value)?;
        ensure!(
            json.len() as u64 + 65 <= MAX_RECORD,
            "Pack journal record is too large"
        );
        let mut stage = tempfile::Builder::new()
            .prefix(".arcsafe-pack-record-")
            .tempfile_in(&self.path)?;
        writeln!(stage, "{}", blake3::hash(&json).to_hex())?;
        stage.write_all(&json)?;
        stage.as_file().sync_all()?;
        stage
            .persist_noclobber(self.path.join(name))
            .map_err(|error| error.error)?;
        flush_dir(&self.folder_handle, &self.path)?;
        Ok(())
    }

    fn states(&self) -> Result<Vec<BatchState>> {
        let mut pending = false;
        let mut states = Vec::new();
        for index in 0..self.plan.batches.len() {
            let authorization: Option<Authorized> =
                read_record(&self.path.join(ready_name(index)))?;
            let completion: Option<Completion> = read_record(&self.path.join(done_name(index)))?;
            ensure!(
                !pending || (authorization.is_none() && completion.is_none()),
                "Pack journal has a gap"
            );
            match (&authorization, &completion) {
                (Some(record), None | Some(Completion::Released)) => {
                    ensure!(
                        record.bytes > 0 && blake3::Hash::from_hex(&record.digest).is_ok(),
                        "Invalid archive record"
                    );
                }
                (None, Some(Completion::Kept)) => {
                    ensure!(
                        fsops::metadata(&self.path.join(batch_name(index)))?.is_none(),
                        "Unexpected archive for a skipped batch"
                    );
                }
                (None, None) => {}
                _ => anyhow::bail!("Conflicting Pack journal records"),
            }
            pending |= completion.is_none();
            states.push(BatchState {
                authorization,
                completion,
            });
        }
        Ok(states)
    }

    fn check_archive_records(&self, states: &[BatchState]) -> Result<()> {
        for (index, state) in states.iter().enumerate() {
            if let Some(record) = &state.authorization {
                check_archive_stamp(&mut self.archive(index)?, record)?;
            }
        }
        Ok(())
    }
}

fn pin_directory(path: &Path) -> Result<File> {
    let file = OpenOptions::new()
        .access_mode(0x80)
        .share_mode(3)
        .custom_flags(0x0200_0000 | 0x0020_0000)
        .open(path)?;
    ensure!(
        file.metadata()?.file_attributes() & (0x10 | 0x400) == 0x10,
        "Expected a directory without a reparse point: {}",
        path.display()
    );
    Ok(file)
}

fn check_file(file: &File, path: &Path, volume: &str) -> Result<Identity> {
    let id = fsops::ntfs_id(file)?;
    ensure!(
        id.0 == volume && id == fsops::ntfs_id(&fsops::open_named(path, false)?)?,
        "Original identity differs or crosses NTFS volumes"
    );
    fsops::single_link(file)?;
    ensure!(
        file.metadata()?.file_attributes() & !(0x20 | 0x80 | 0x2000) == 0,
        "Original has unsupported Windows attributes: {}",
        path.display()
    );
    ensure!(
        arcsafe_ntfs::only_default_stream(file)
            .context("Cannot prove the source has only one data stream")?,
        "Original has alternate data streams: {}",
        path.display()
    );
    Ok(id)
}

fn validate_sources(batches: &[Vec<Source>], volume: &str) -> Result<()> {
    ensure!(
        !batches.is_empty() && batches.len() <= MAX_FILES,
        "Invalid batch count"
    );
    let mut ids = BTreeSet::new();
    let mut entries = Vec::new();
    for batch in batches {
        ensure!(
            (1..=MAX_BATCH_FILES).contains(&batch.len()),
            "Invalid batch size"
        );
        for source in batch {
            ensure!(
                entries.len() < MAX_FILES
                    && source.id.0 == volume
                    && ids.insert(source.id.1)
                    && !source.name.contains('/')
                    && blake3::Hash::from_hex(&source.fingerprint.blake3).is_ok(),
                "Invalid or repeated original"
            );
            entries.push(Entry {
                path: source.name.clone(),
                ordinal: entries.len(),
                size: source.fingerprint.size,
                directory: false,
                check: Check::Crc32(source.fingerprint.crc),
                extent: None,
            });
        }
    }
    plan::normalize_entries(&mut entries)?;
    Ok(())
}

fn verify_zip(file: &mut File, sources: &[Source], output: Option<&Path>) -> Result<()> {
    file.rewind()?;
    let mut zip = ZipArchive::new(BufReader::new(file))?;
    ensure!(
        zip.len() == sources.len(),
        "Unexpected number of archived files"
    );
    for source in sources {
        let mut entry = zip.by_name(&source.name)?;
        ensure!(
            !entry.is_dir()
                && entry.size() == source.fingerprint.size
                && entry.crc32() == source.fingerprint.crc,
            "Archive metadata differs for {}",
            source.name
        );
        let result = if let Some(output) = output {
            let path = output.join(&source.name);
            let mut file = File::create_new(&path)?;
            let result = transfer(&mut entry, source.fingerprint.size, &mut file)?;
            file.set_times(
                FileTimes::new()
                    .set_created(source.created)
                    .set_modified(source.modified),
            )?;
            file.sync_all()?;
            result
        } else {
            transfer(&mut entry, source.fingerprint.size, &mut io::sink())?
        };
        matches_source(source, &result)?;
    }
    Ok(())
}

fn transfer(input: &mut dyn Read, size: u64, output: &mut dyn Write) -> Result<Fingerprint> {
    let mut crc = crc32fast::Hasher::new();
    let mut blake3 = blake3::Hasher::new();
    let mut buffer = [0; 64 * 1024];
    let mut bound = input.take(size.saturating_add(1));
    let mut bytes = 0u64;
    loop {
        let read = bound.read(&mut buffer)?;
        if read == 0 {
            break;
        }
        output.write_all(&buffer[..read])?;
        bytes += read as u64;
        crc.update(&buffer[..read]);
        blake3.update(&buffer[..read]);
    }
    ensure!(bytes == size, "File size changed during verification");
    Ok(Fingerprint {
        size: bytes,
        crc: crc.finalize(),
        blake3: blake3.finalize().to_hex().to_string(),
    })
}

fn matches_source(source: &Source, result: &Fingerprint) -> Result<()> {
    let expected = &source.fingerprint;
    ensure!(
        expected.size == result.size
            && expected.crc == result.crc
            && expected.blake3 == result.blake3,
        "Size, CRC or BLAKE3 differs for {}",
        source.name
    );
    Ok(())
}

fn check_archive_stamp(archive: &mut File, record: &Authorized) -> Result<()> {
    ensure!(
        archive.metadata()?.len() == record.bytes,
        "Authorized batch archive size changed"
    );
    archive.rewind()?;
    let (digest, bytes) = hash_reader(archive)?;
    ensure!(
        bytes == record.bytes && digest == record.digest,
        "Authorized batch archive changed"
    );
    Ok(())
}

fn read_record<T: DeserializeOwned>(path: &Path) -> Result<Option<T>> {
    if fsops::metadata(path)?.is_none() {
        return Ok(None);
    }
    let file = fsops::volume(path)?;
    let mut bytes = Vec::new();
    file.take(MAX_RECORD + 1).read_to_end(&mut bytes)?;
    ensure!(
        (65..=MAX_RECORD as usize).contains(&bytes.len()) && bytes[64] == b'\n',
        "Invalid Pack journal frame"
    );
    let (stamp, json) = bytes.split_at(65);
    ensure!(
        blake3::hash(json).to_hex().as_bytes() == &stamp[..64],
        "Pack journal checksum mismatch"
    );
    Ok(Some(serde_json::from_slice(json)?))
}

fn batch_name(index: usize) -> String {
    format!("batch-{:05}.zip", index + 1)
}
fn ready_name(index: usize) -> String {
    format!("batch-{:05}.authorized", index + 1)
}
fn done_name(index: usize) -> String {
    format!("batch-{:05}.finished", index + 1)
}

fn status_of(states: &[BatchState], plan: &Plan) -> Result<Status> {
    Ok(Status {
        total_batches: states.len(),
        completed_batches: states
            .iter()
            .filter(|state| state.completion.is_some())
            .count(),
        skipped_batches: states
            .iter()
            .filter(|state| matches!(state.completion, Some(Completion::Kept)))
            .count(),
        archived_files: states
            .iter()
            .zip(&plan.batches)
            .filter(|(state, _)| state.authorization.is_some())
            .map(|(_, batch)| batch.len())
            .sum(),
    })
}
