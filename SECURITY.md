# Security

## Threat model

Input archives may be malformed or hostile. Choose a local parent directory controlled by your account. Run with ordinary privileges. ArcSafe rejects absolute or traversing archive paths, special entries, links, reparse points, nonportable names, duplicate destinations and common case-equivalent names. It does not restore executable permissions, device entries, owners, extended attributes or archive ACLs. It writes only into a new output tree and never replaces an existing final file.

The journal's chained checksums detect corruption and torn writes. They do not authenticate a journal from another person. Only resume journals produced by your own jobs. Concurrent programs or admins that ignore advisory locks, edit an output tree, replace directory paths or mutate the source are outside the guarantee. ArcSafe checks the named inode on Linux and the NTFS volume GUID and file ID for Windows destructive jobs, as well as file metadata, retained archive ranges and published outputs and stops when checks disagree. These checks cannot close every race against another process with the same privileges.

The source and output volume must honor synchronization requests. Device firmware that acknowledges unwritten data, physical failure, filesystem corruption, snapshots and external edits are outside the guarantee. ArcSafe verifies transfer fidelity. TAR payloads can already be corrupted before their first fingerprint. CRC32 detects accidental corruption and is unsuitable as adversarial authentication. A valid checksum does not make extracted content safe to execute.

## Failures

A decode, checksum, I/O, free-space or synchronization failure stops the job. The original is read-only in Safe mode. Max-Space never cuts a range until its output and journal publication are durable. The original archive can no longer be opened by conventional readers after the first cut. The journal and already published outputs are necessary to finish the job. If a published file is altered or lost after a cut, restore that exact file from a backup before resuming.

For a stopped job, retain the source, output and journal. Use `status` to see the recorded checkpoint, `resume` to validate and continue, or `clean` to remove private staged data when it can be regenerated. Never delete a journal for a partly truncated archive.

On Windows, Safe keeps the source read-only even during recovery. After a power failure, a missing final name or journal can require a fresh extraction from the original. Windows Max-Space requires a verified archive layout on local NTFS, uses writable directory handles for namespace barriers and stops if synchronization or identity checks fail. [NTFS durability decision](ARCHITECTURE.md#windows-and-local-ntfs)

Core, the archive adapters and both interfaces forbid `unsafe`. The small Windows-only `arcsafe-ntfs` crate wraps Win32 calls on borrowed handles and documents each unsafe call. Native dependencies and codecs may also use unsafe code. The application makes no network requests. Archive paths, passwords and contents are processed locally. Journals store paths, sizes and digests, and 7z Max-Space journals store the archive's metadata tail.

Report security issues privately to the repository maintainer with the affected version, format, platform and filesystem. Use a synthetic archive with no private data.
