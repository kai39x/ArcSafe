"""Stop an old ArcSafe build after a durable cut and resume with a new build."""

import argparse
import hashlib
import json
from pathlib import Path
import subprocess
import tempfile
import zipfile

from adaptive import execute, hash_file, status
from hole_punch import check_output_sizes


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--old', type=Path, required=True)
    parser.add_argument('--new', type=Path, required=True)
    parser.add_argument('--work', type=Path, required=True)
    parser.add_argument('--evidence', type=Path, required=True)
    args = parser.parse_args()
    old, new = (path.resolve(strict=True) for path in (args.old, args.new))
    expected = {'head.bin': b'head' * 112913, 'tail.bin': b'tail' * 484257}
    with tempfile.TemporaryDirectory(prefix='stage41-old-journal-', dir=args.work.resolve(strict=True)) as scratch:
        root = Path(scratch)
        archive = root / 'fixture.zip'
        output = root / 'output'
        journal = root / 'fixture.arcsafe-journal'
        with zipfile.ZipFile(archive, 'w', compression=zipfile.ZIP_STORED) as bundle:
            for name, data in expected.items():
                with bundle.open(name, 'w', force_zip64=True) as stream:
                    stream.write(data)
        trace, killed = execute([old, 'extract', archive, '-o', output, '--journal', journal,
                                '--mode', 'max-space', '--yes', '--checkpoint-stdio'],
                                lambda channel, line: channel == 'stdout' and line.endswith(' CutRecorded'))
        assert killed, '\n'.join(trace)
        checkpoint = status(new, journal)
        assert checkpoint['completed'] == 1 and not checkpoint['done']
        magic = journal.read_bytes()[:9].hex()
        subprocess.run([new, 'resume', journal, '--yes'], check=True)
        final = status(new, journal)
        check_output_sizes(output, {name: len(data) for name, data in expected.items()})
        hashes = {p.name: hash_file(p) for p in output.iterdir()}
        assert final['done'] and hashes == {name: hashlib.sha256(data).hexdigest() for name, data in expected.items()}
        result = {'result': 'PASS', 'oldBinarySha256': hash_file(old), 'newBinarySha256': hash_file(new),
                  'journalMagicHex': magic, 'interrupted': checkpoint, 'finished': final, 'sha256': hashes}
        args.evidence.write_text(json.dumps(result, indent=2) + '\n', encoding='utf8')


if __name__ == '__main__':
    main()
