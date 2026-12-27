"""Exercise the Max-Space filesystem and journal paths with many small files."""

import argparse
import hashlib
import json
from pathlib import Path
import shutil
import subprocess
import tempfile
import zipfile

from adaptive import hash_file, status
from stage41_extreme import GIB, measure, plan


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--cli', type=Path, required=True)
    parser.add_argument('--work', type=Path, required=True)
    parser.add_argument('--evidence', type=Path, required=True)
    parser.add_argument('--count', type=int, default=100_000)
    parser.add_argument('--expect-entry-limit', action='store_true')
    parser.add_argument('--headroom-gib', type=float, default=4)
    args = parser.parse_args()
    cli = args.cli.resolve(strict=True)
    evidence = args.evidence.resolve()
    evidence.mkdir(parents=True, exist_ok=False)
    with tempfile.TemporaryDirectory(prefix='phase41-many-', dir=args.work.resolve(strict=True)) as temp:
        root = Path(temp)
        source = root / 'objects.zip'
        output = root / 'out'
        journal = root / 'out.arcsafe-journal'
        expected = hashlib.sha256()
        with zipfile.ZipFile(source, 'w', compression=zipfile.ZIP_STORED) as archive:
            for index in range(args.count):
                name = f'group-{index // 512:04d}/item-{index:07d}.txt'
                data = (f'event {index:07d} verification\n'.encode() * 40)[:1000]
                archive.writestr(name, data)
                expected.update(name.encode() + b'\0' + hashlib.sha256(data).digest())
        archive_hash = hash_file(source)
        floor = shutil.disk_usage(root).free - int(args.headroom_gib * GIB)
        common = [source, '-o', output, '--journal', journal, '--mode', 'max-space', '--keep-free', str(floor)]
        if args.expect_entry_limit:
            refused = subprocess.run([cli, 'extract', *common, '--yes'], capture_output=True, text=True)
            (evidence / 'refused.txt').write_text(refused.stdout + refused.stderr, encoding='utf8')
            assert refused.returncode and 'entry limit' in refused.stderr.lower(), refused.stderr
            assert not output.exists() and not journal.exists() and hash_file(source) == archive_hash
            (evidence / 'result.json').write_text(json.dumps({'result': 'REFUSED', 'entries': args.count,
                         'sourceSha256Unchanged': archive_hash}, indent=2) + '\n', encoding='utf8')
            print('Entry-limit refusal preserved the source', flush=True)
            return
        review = plan([cli, 'plan', *common], evidence / 'plan.txt')
        assert 'Accepted:' in review and hash_file(source) == archive_hash, review
        print('Accepted', args.count, 'files', flush=True)
        result = measure([cli, 'extract', *common, '--yes', '--wait-for-space'], root, source, evidence / 'extraction.txt')
        assert result['exit'] == 0, result
        assert status(cli, journal)['done']
        digest = hashlib.sha256()
        paths = sorted(path for path in output.rglob('*') if path.is_file())
        assert len(paths) == args.count
        for path in paths:
            name = path.relative_to(output).as_posix()
            digest.update(name.encode() + b'\0' + bytes.fromhex(hash_file(path)))
        assert digest.digest() == expected.digest()
        result.update(files=args.count, archiveSha256=archive_hash, manifestSha256=digest.hexdigest())
        (evidence / 'result.json').write_text(json.dumps(result, indent=2) + '\n', encoding='utf8')
        print('Verified', args.count, 'output hashes', flush=True)


if __name__ == '__main__':
    main()
