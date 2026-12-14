# Architecture

## Workspace

| Crate | Responsibilities |
| --- | --- |
| `formats` | Signature detection, index normalization, codec adapters and proof of independent input ranges |
| `core` | Path policy, preflight, space estimate, durable journal, recovery, extraction and release |
| `ntfs` | Win32 queries on open file and directory handles, fixed local volume identity and NTFS allocation changes |
| `cli` | Commands, confirmations and progress text |
| `gui` | Preflight screens, progress and cooperative control via a background worker |
| `testsupport` | Locally generated archive fixtures |

Both interfaces call the same extraction and recovery functions. UI callbacks can request a cooperative stop at file boundaries and between writes.

The desktop keeps preferences in a per-user file, separate from recent operations. The GUI supplies the additional reserve, Safe 7z decoder thread count and independent worker count when core creates the preflight. Core checks the reserve in both the estimate and the runtime space check. Nondefault extraction options use journal version 5 or version 6 for shared solid 7z ranges. The options carry through to resume, and older journals supply one independent worker by default.

## Plan and admission

Source, output and journal paths are normalized under existing parents. The engine checks signatures, rejects conflicting destination paths and indexes the format before creating the journal. Max-Space additionally checks device identity, a native filesystem allowlist, hard-link count and directory sync. A locked file handle and a persistent sidecar lock protect cooperating destructive jobs. The sidecar remains on disk so a second process cannot create a new inode and acquire a different lock.

**Extract here** permits only Safe extraction into the source's canonical parent with an automatically named reserved journal in that directory. For split archives, the first part determines the journal name. Preflight checks normalized output paths, reuses only real directories and refuses any existing file. The regular staged, no-replace publication and verified resume path also applies to these jobs. With the new-folder preference, the GUI can rerun preflight against an unused sibling destination when a conflict is detected.

The journal's initial frame includes the operation ID, paths, source size and mtime, full BLAKE3 digest, per-cut range digests, verification information, indexed extents and warnings. ZIP uses the relevant central-directory data in normalized form. TAR has no embedded payload checksums, so the index stores BLAKE3 of each payload. For 7z Max-Space, the initial frame also stores the bounded metadata tail. A virtual reader reconstructs the metadata using the surviving prefix and that tail. Reads of released packed ranges fail.

Max-Space sorts independent ranges from highest to lowest offset. Each cut target is the start of the finished file extent or 7z block. Directories and empty entries without a packed 7z range publish first. A prefix outside any releasable range remains in the source.

The estimate uses filesystem allocation units and checks the high-water mark immediately before each cut. Previously released allocation is credited for fully allocated sources on the ext family and for admitted, fully allocated NTFS sources. This is an estimate because free space can change during work and storage layers may retain blocks. Runtime preflight checks still apply before each staged file.

New Max-Space plans record the preflight free-space snapshot, estimated peak requirement, and predicted logical and allocation release when available. The report uses the allocation decrease recorded at each committed cut for its measured release. The volume's net free space also reflects published output, journal growth, and other writers. Older journals still provide their recorded release totals, with the initial estimate shown as unavailable.

Safe preview uses the same path normalization as preflight. Selective preflight checks that the preview still matches the archive and estimates output allocation for the selected entries. The journal records the selected ordinals along with the full normalized index and source fingerprint. Selective journals use version 2. Full extraction continues to read and write version 1. ZIP opens selected members only. Stream formats may decode unselected data to reach the requested entries, and only selected entries are staged and published.

The integrity command opens the source read-only. It checks the index and consumes payloads into a bounded buffer, checking decoded sizes and the archive's checksums. The TAR indexer already consumes the complete decoded stream and validates its framing. Plain TAR, TAR.XZ and TAR.Zstandard can contain readable data without verified payload coverage, so the check reports that full verification was unavailable. Codec refusals, access failures and missing credentials also produce that result. A confirmed structural, size or checksum failure reports corruption.

### Independent decode workers

One worker is the default. For eligible single-volume archives, core can batch independent Deflate ZIP or ZIP64 entries and verified 7z packed blocks. It reads each packed range from the locked source into a private buffer. Workers decode the buffers in parallel. The packed and decoded payloads share a 64 MiB budget. Each 7z block has one decoder, and at most two blocks run concurrently to limit dictionary memory. Small batches, oversized ranges, partially completed 7z blocks and other layouts use the serial path.

All workers finish before the coordinator publishes or cuts any part of a batch. The coordinator stages each member, verifies its size, CRC and BLAKE3, and commits in the original plan order. Max-Space keeps at most one authorized cut in the journal. It checks the retained source and release range before each cut and uses the existing NTFS synchronization and allocation path. A stopped process loses only the decoded buffers for work it has yet to commit. Resume verifies the existing checkpoint first and reconstructs the next batch from the retained archive. [Benchmarks and recovery checks](lab/performance/README.md)

## Write and cut protocol

1. Create a private staged payload on the output volume. Bound decoded bytes by the plan. Flush and synchronize it, verify the archive checksum or baseline, then reread the staged data and verify its digest.
2. Append and synchronize `Staged` with the output digest.
3. Atomically publish without replacing a destination. On Linux this uses an exclusive rename. Synchronize the destination, ancestor entries and staging directory.
4. Append and synchronize `Published`. This completes Safe entries, metadata-only 7z entries and earlier members of a shared 7z block. The last member authorizes the block cut after the decoder completes.
5. For Max-Space payloads, recheck the source checkpoint, final output, volume and release-range digest. Truncate through the locked source handle, synchronize that file, then append and synchronize `Cut`.
6. Append and synchronize `Done` after all entries are complete. Remove the empty operation staging directory. Retain the journal and source inode.

Each record is a bounded length-prefixed JSON payload followed by a chained BLAKE3 digest. The first frame is written to a separate same-volume file, synchronized, published without replacement, and followed by a directory sync. A partial final frame can be removed on the next append. A complete frame with a bad digest is treated as corruption.

## Resume

Recovery checks the length against the last committed cut and the one cut authorized by a pending `Published` record, then verifies the remaining byte ranges. It verifies every recorded final output from disk. A pending staged file is reused only after size and digest validation. If the staged and final names are both absent while the source range remains intact, recovery can retry the entry. If a cut happened before its record, recovery verifies the final path and shorter source again before committing the checkpoint.

## Durability decisions

On destructive resume, core synchronizes the journal again before acting on a recovered publication. A process can die after the kernel accepts a complete journal frame and before the original writer finishes its synchronization call.

Linux Max-Space uses exclusive rename, explicit directory synchronization, separate file synchronization and an append-only journal. Source storage must honor those writes. A future macOS implementation needs evidence for namespace and storage-cache ordering on APFS.

### Windows and local NTFS

Safe uses a read-only source handle. Both Windows modes publish the staged file and the initial journal by same-volume, no-replace move through `tempfile::persist_noclobber`. An existing destination causes publication to fail. Safe can be restarted from the original if a directory entry is lost. [Microsoft MoveFileExW](https://learn.microsoft.com/en-us/windows/win32/api/winbase/nf-winbase-movefileexw)

The destructive profile admits single-volume, unencrypted ZIP and ZIP64 after proving independent Stored or Deflate ranges. It also admits single-volume 7z with independently decodable, verified packed blocks. Core requires an ordinary writable file with one hard link on fixed local NTFS and requires the archive, output and journal to share its volume GUID. It refuses sparse, compressed and EFS sources. It checks the archive's file ID, retains its locked handle with write/delete sharing denied and records the volume and file ID for recovery. Both interfaces call this path. [Volume identity from an open handle](https://learn.microsoft.com/en-us/windows/win32/api/fileapi/nf-fileapi-getfinalpathnamebyhandlew) · [Volume information](https://learn.microsoft.com/en-us/windows/win32/api/fileapi/nf-fileapi-getvolumeinformationbyhandlew)

1. Before extraction, synchronize the locked source and the existing archive, output and journal parents and their immediate parents where present. Fingerprint the source, synchronize the initial journal, publish it without replacement and flush the directory that holds its name.
2. Check the decoded size and CRC, synchronize the staged file and verify its BLAKE3 digest by rereading it. Synchronize the staged record, then publish the final name without replacement. Flush the staging directory, final directory chain through the existing output parent and journal parent. Append and synchronize `Published`.
3. Recheck the final file, archive identity, release range and directory barriers before shortening EOF. Request `FileAllocationInfo` on the same locked handle, check EOF and allocation against the cluster-rounded bound, then synchronize the source. Only then append and synchronize `Cut`. Recovery repeats the allocation and flush when EOF already moved and the cut record is pending. [Microsoft allocation information](https://learn.microsoft.com/en-us/windows/win32/api/winbase/ns-winbase-file_allocation_info)

Directory barriers open specific directories for writing with `FILE_FLAG_BACKUP_SEMANTICS` and apply `FlushFileBuffers` through `File::sync_all`. A failing barrier stops progress at that checkpoint. MS-FSA describes persisting directory metadata and flushing the underlying storage for NTFS. Win32 applies the caller's ACLs to directory handles. The tested ancestor had already survived a clean boot. No step requires a volume-wide flush or membership in Administrators. [MS-FSA flush operation](https://learn.microsoft.com/en-us/openspecs/windows_protocols/ms-fsa/0de7dc40-9627-437e-a4df-c4696cdc3d02) · [NTFS implementation note](https://learn.microsoft.com/en-us/openspecs/windows_protocols/ms-fsa/4e3695bd-7574-4f24-a223-b4679c065b63) · [Directory handles](https://learn.microsoft.com/en-us/windows/win32/api/fileapi/nf-fileapi-createfilew) · [FlushFileBuffers](https://learn.microsoft.com/en-us/windows/win32/api/fileapi/nf-fileapi-flushfilebuffers)

On 2026-12-03 the portable Release CLI passed 20 Hyper-V guest power cuts as an ordinary user on Windows Server 2025. The host checked every published name and SHA-256, surviving archive prefix, journal state and post-resume output. Both formats returned 2,097,152 bytes to NTFS at the first cut. An earlier control that omitted source synchronization lost source data in six cases. Guest power-off exercises NTFS remount and recovery while the physical storage remains powered. [Release evidence](lab/ntfs/results/2026-12-03-release/evidence.zip) · [Per-boot hashes](lab/ntfs/results/2026-12-03-release/boot-hashes.csv) · [Controls and measurements](lab/ntfs/README.md)

### Solid 7z

On Windows NTFS, the index proves one contiguous packed stream per independently decodable block, contiguous regular data members with individual CRCs, and a metadata tail reconstructable without the packed bytes. The engine decodes a block in member order. It verifies each staged member, publishes it and synchronizes its journal record. When interrupted inside a block, it replays the decoder from that block's start and verifies the decoded bytes of previously published members against their journal digests.

The final staging record is written after the decoder has successfully finished the block. A version 6 journal identifies a plan with shared 7z extents. It authorizes a cut only after the final member's publication record. Before cutting, core rechecks every published member's digest and directory barriers, the archive identity and the release range. It shortens EOF on the locked NTFS handle, releases allocation with `FileAllocationInfo`, synchronizes the source and records the cut. This returns each block's space before extraction starts on the next block. A single solid block has one release point. Earlier journal versions retain their existing format. [7z format specification](https://github.com/ip7z/7zip/blob/main/DOC/7zFormat.txt) · [Microsoft allocation information](https://learn.microsoft.com/en-us/windows/win32/api/winbase/ns-winbase-file_allocation_info)

## Split archives

Core discovers contiguous sibling parts from the selected filename. Windows denies write and delete sharing while the set is open. Numbered ZIP and 7z use a seekable view across the original byte ranges. PKWARE `.z01` ZIP and ZIP64 use a bounded central-directory view that translates disk-relative offsets. RAR combines logical members via the decoder's volume API and streams payloads into the same staged writer. A RAR member reaches end of stream only after the decoder verifies it. [PKWARE ZIP specification](https://pkware.cachefly.net/webdocs/casestudies/APPNOTE.TXT) · [RAR volume streaming API](https://docs.rs/rars/0.13.2/rars/fn.extract_volumes_to_with_options.html)

Version 3 journals store the names, order, length, modification time and BLAKE3 digest of every part. Safe opens all parts read-only. Resume checks the complete group and each published file before continuing, including when extraction was selective. Version 1 and 2 single-file journals are still read.

On Windows, Max-Space accepts raw, numbered `.zip.001` sets with an unencrypted ZIP or ZIP64 index on the same fixed local NTFS volume as the output and journal. It validates the joined byte stream with the existing ZIP cut-layout checks. The core locks every original part, checks NTFS identities and same-volume paths, synchronizes the sources, and stores the part identities and BLAKE3 ranges in a version 4 journal. Ranges end at both ZIP entry cut points and original part boundaries. Space preflight budgets for extraction without assuming future allocations will be returned.

After publication and journal synchronization, the core processes the affected parts from last to first, trimming the physical allocation of each part and synchronizing its handle before moving to the preceding part. It keeps the original names as zero-length files when fully consumed. A restart can observe the old length, an intermediate part boundary, or the cut target. The verifier requires the exact part identities, the physical layout of a contiguous retained prefix, fingerprints of each retained range, and matching published files. It can then finish any remaining trims and append the synchronized `Cut` record. The recorded allocation is the sum across all parts. [NTFS guest lab](lab/ntfs/README.md)

The default `windows-ntfs-zip-disks` feature uses the same NTFS protocol for PKWARE `.z01` and final `.zip` sets. Cut planning requires the original ordinary or ZIP64 directory and end records on the final disk, with consistent disk numbers and entry counts. The in-memory directory rebases each local header to its physical position before the directory, and the core fingerprints and cuts the actual joined bytes. A recognized four-byte split signature at the beginning is released after the earliest member in the physical layout has been published. Safe can also read supported directories across disks. [PKWARE ZIP specification](https://pkware.cachefly.net/webdocs/casestudies/APPNOTE.TXT)
