"""Process-kill recovery and physical NTFS allocation checks for stage 31."""
import argparse
import json
import lzma
import random
import struct
import tempfile
import zlib
from collections import Counter
from pathlib import Path

from hole_punch import check_output_sizes
from stage31_verify import ar, sha
from verification import start_case, JOURNAL_POINTS, digest


def zip_xz(path, entries, zip64=False):
    local, central = bytearray(), bytearray()
    for name, content in entries.items():
        name = name.encode('utf-8')
        packed = lzma.compress(content, preset=1)
        crc = zlib.crc32(content)
        offset = len(local)
        common = (63, 0x800, 95, 0, 0, crc, 0xffffffff if zip64 else len(packed), 0xffffffff if zip64 else len(content), len(name))
        local_extra = struct.pack('<HHQQ', 1, 16, len(content), len(packed)) if zip64 else b''
        central_extra = struct.pack('<HHQQQ', 1, 24, len(content), len(packed), offset) if zip64 else b''
        local.extend(struct.pack('<I5H3I2H', 0x04034b50, *common, len(local_extra)) + name + local_extra + packed)
        central.extend(struct.pack('<I6H3I5H2I', 0x02014b50, 63, *common, len(central_extra), 0, 0, 0, 0, 0xffffffff if zip64 else offset) + name + central_extra)
    end = b''
    if zip64:
        end += struct.pack('<IQ2H2I4Q', 0x06064b50, 44, 63, 63, 0, 0, len(entries), len(entries), len(central), len(local))
        end += struct.pack('<IIQI', 0x07064b50, 0, len(local)+len(central), 1)
    end += struct.pack('<I4H2IH', 0x06054b50, 0, 0, 0xffff if zip64 else len(entries), 0xffff if zip64 else len(entries), 0xffffffff if zip64 else len(central), 0xffffffff if zip64 else len(local), 0)
    path.write_bytes(local + central + end)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('cli', type=Path)
    parser.add_argument('evidence', type=Path)
    parser.add_argument('--journal-dir', type=Path)
    args = parser.parse_args()
    binary = args.cli.resolve()
    evidence = {'phase': 31, 'cli_sha256': sha(binary), 'cases': []}
    args.evidence.parent.mkdir(parents=True, exist_ok=True)
    rng = random.Random(31095)
    entries = {name: rng.randbytes(2 * 1024 * 1024 + 1) for name in ('first.bin', 'second.bin')}
    expected = {name: digest(data) for name, data in entries.items()}
    with tempfile.TemporaryDirectory(prefix='ArcSafe-stage31-release-') as folder:
        root = Path(folder)
        for profile in ('ar', 'xz.zip', 'xz.zip64'):
            archive = root / f'sample.{profile}'
            if profile == 'ar':
                archive.write_bytes(ar([(name + '/', data) for name, data in entries.items()]))
            else:
                zip_xz(archive, entries, zip64=profile == 'xz.zip64')
            original = archive.read_bytes()
            first_end = (8 + 60 + len(entries['first.bin']) + len(entries['first.bin']) % 2
                         if profile == 'ar' else 30 + len('first.bin') + len(lzma.compress(entries['first.bin'], preset=1)) + (20 if profile == 'xz.zip64' else 0))
            retained_hashes = {digest(original), digest(original[:first_end]), digest(original[:8] if profile == 'ar' else b'')}
            def case(point=None, occurrence=1, corrupt=False):
                journal_evidence = None if args.journal_dir is None else args.journal_dir / profile / f'{point or "complete"}-{occurrence}{"-corrupt" if corrupt else ""}'
                with tempfile.TemporaryDirectory(prefix='ArcSafe-stage31-case-') as work:
                    result = start_case(binary, Path(work), [archive], expected, [], point, occurrence, corrupt, journal_evidence=journal_evidence)
                    check_output_sizes(Path(work) / 'out', {n: len(data) for n, data in entries.items()})
                result['profile'] = profile
                assert set(result['source_at_stop'].values()) <= retained_hashes
                assert set(result['final_source'].values()) == {digest(original[:8] if profile == 'ar' else b'')}
                if result['source_at_stop'][archive.name] != digest(original):
                    assert result['published_at_stop'].get('second.bin') == expected['second.bin']
                if result['source_at_stop'][archive.name] == digest(original[:8] if profile == 'ar' else b''):
                    assert result['published_at_stop'] == expected
                result['retained_prefix_verified'] = True
                if journal_evidence is not None:
                    assert sha(journal_evidence / 'stopped.journal') == result['journal_at_stop_sha256']
                    assert sha(journal_evidence / 'final.journal') == result['final_journal_sha256']
                    result['journal_evidence'] = journal_evidence.as_posix()
                evidence['cases'].append(result)
                args.evidence.write_text(json.dumps(evidence, indent=2), encoding='utf-8')
                print(f'PASS {profile} {point or "complete"} #{occurrence}', flush=True)
                return result
            baseline = case()
            for point, count in Counter(baseline['checkpoints']).items():
                if point not in JOURNAL_POINTS:
                    for occurrence in range(1, count + 1):
                        case(point, occurrence)
            for position in range(1, len(baseline['journal_records']) + 1):
                for point in JOURNAL_POINTS:
                    case(point, position)
            cut = next(item for item in evidence['cases'] if item['profile'] == profile and item['point'] == 'CutSynced')
            assert cut['source_allocation_before'] > cut['source_allocation_after_stop']
            case('CutRecorded', corrupt=True)


if __name__ == '__main__':
    main()
