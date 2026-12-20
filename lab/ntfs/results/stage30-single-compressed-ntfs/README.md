# Stage 30 — single compressed file verification

Windows x64, local NTFS, static Release CLI and GUI. All source data was generated. The image reference consists of three independently compressed units with a zero-filled disk-image prefix. The same decoded payload SHA-256 for the four codecs was `b2b896fb8a748fdec4bf034a0707bb2bf181efeb1d53f4d30fdad52b670b5989`.

## Results

| Case | Result |
| --- | --- |
| Safe extraction, source SHA-256 unchanged | 4/4 |
| Truncated source refusal before writing any output | 4/4 |
| Multi-unit process-kill and resume | 56/56 |
| Single-unit fallback, publication and hole interruption | 8/8 |
| Insufficient configured headroom | 4/4 |
| Rust workspace test suite, including four new integration tests | 82/82 |
| Windows GUI | Safe default observed; Max-Space GZ preflight accepted; Safe extraction SHA-256 and final journal verified |

Each multi-unit profile exercised 14 interruption boundaries including incomplete output, before/during/after journal writes, authorization, sparse marking, physical zeroing, source synchronization, first and second recorded checkpoints, final publication and final release. All final outputs matched the generated SHA-256. The source was independently checked byte-for-byte against the reference with exactly the authorized aligned ranges zeroed. All four torn journal cases contained 40 bytes of an incomplete frame and resumed. Each codec also refused tampering with the retained compressed bytes, staged prefix and complete journal digest, then resumed after restoring the test bytes.

## Actual NTFS source allocation (bytes)

| Codec | First recorded release | Second recorded release, cumulative | Final release, cumulative |
| --- | ---: | ---: | ---: |
| GZ | 2,035,712 | 4,132,864 | 6,230,016 |
| XZ | 2,035,712 | 4,132,864 | 6,230,016 |
| ZST | 2,035,712 | 4,132,864 | 6,230,016 |
| BZ2 | 2,064,384 | 4,161,536 | 6,258,688 |

The first verified staged prefix was 2,131,968 decoded bytes. The physical source allocation was measured with NTFS FileStandardInfo. The free-space change of the shared host volume was also recorded, and can include concurrent writes/deletions. Logical source EOF stayed constant.

For the single-unit fallback, the entire decoded payload was available and verified at publication, before any release. Killing immediately after publication retained the entire source. Killing after the final hole measured 2,068,480 bytes reclaimed for GZ/XZ/ZST and 2,076,672 for BZ2. All eight cases resumed to the same expected SHA-256.

## Evidence

- [Multi-unit results](summary.json), [first-release allocation and hashes](first-release.csv), individual JSON and cold/final journal copies.
- [Single-unit and configured-space results](../stage30-single-compressed-supplement/summary.json).
- [GUI Safe and Max-Space preflight verification](gui-safe.json).
- [Evidence SHA-256 manifest](SHA256SUMS.txt).
- Portable Release CLI SHA-256 `d17419eebee52a3b75e3659381543003c787886ac6b5fd5a5e62dcd16ef7e84d`; GUI SHA-256 `92fd510aff080b72b885f55ecdcebbe87bb8db61934e20e7326a06257a61e7bc`.

The tests used process termination. Hyper-V guest power-off, physical host/storage power loss, actual full-volume interruption, destructive GUI interruption and Linux/macOS execution were not run for stage 30. Max-Space remains experimental and explicit. Safe remains the factory default.
