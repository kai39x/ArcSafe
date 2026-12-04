# Selective extraction and Explorer drag-out

On 4 December 2026, the ArcSafe x64 Release GUI opened a generated ZIP on Windows 11. The selection included the folder `Keep folder/` and the file `Take.txt`. The GUI prepared the selection in Safe mode, then the tester dragged it into an empty Explorer folder. The CLI independently extracted the same two selections using `--select 'Keep folder/' --select Take.txt` with the default mode.

Explorer and the CLI produced exactly the same two relative file paths and SHA-256 digests. `Skip.txt` was excluded from both outputs. Core verification reported that the GUI's temporary extraction journal completed two entries.

| Relative path | SHA-256 in Explorer | SHA-256 in CLI |
| --- | --- | --- |
| `Take.txt` | `c2da0b7439630bdc84fd8ab2696a2cc9385fa314d91c24030d5bd6b6c94bf059` | `c2da0b7439630bdc84fd8ab2696a2cc9385fa314d91c24030d5bd6b6c94bf059` |
| `Keep folder/ملف Server.txt` | `5c6402f28e0dd9f69cbaba0a42728890b96e1440152fefbca3aab6093e50f22c` | `5c6402f28e0dd9f69cbaba0a42728890b96e1440152fefbca3aab6093e50f22c` |

The source ZIP, `sample for drag.zip`, was 383 bytes. Its SHA-256 before and after the test was `5c6fdc3b4047ed5a28ec599861ec68ed9d27618ef3118f594d4737af29683233`. [Machine-readable evidence](verification.json)

The interactive Explorer comparison used a single ZIP. Separate automated selection tests also covered ZIP64, TAR and its supported compressions, solid and non-solid 7z, RAR, and the supported split families. Each test checked that the source remained intact.

The Windows x64 portable ZIP built for this delivery had SHA-256 `be0069dbd07fa308d3ae802df8cae4cf2f65ce1baa1c6b211795516368d8c0f1`. The bundled GUI opened in Safe on a fresh launch. The bundled CLI extracted the same selection with Safe as the default and produced the same file digests.
