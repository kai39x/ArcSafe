"""Generated stage 31 fixtures and end-to-end Safe checks. Requires pycdlib."""
import argparse
import gzip
import hashlib
import io
import json
import struct
import subprocess
import tarfile
import tempfile
import zipfile
from pathlib import Path

def sha(path):
    with path.open('rb') as stream:
        return hashlib.file_digest(stream, 'sha256').hexdigest()


def ar(members):
    result = bytearray(b'!<arch>\n')
    for name, data in members:
        result.extend(f'{name:<16}{0:<12}{0:<6}{0:<6}{100644:<8}{len(data):<10}`\n'.encode('ascii'))
        result.extend(data)
        if len(data) % 2:
            result.extend(b'\n')
    return result


def tar_bytes(name, content):
    stream = io.BytesIO()
    with tarfile.open(fileobj=stream, mode='w:gz') as tar:
        entry = tarfile.TarInfo(name)
        entry.size = len(content)
        tar.addfile(entry, io.BytesIO(content))
    return stream.getvalue()


def rpm_header(tags):
    data = bytearray()
    index = bytearray()
    for tag, value in tags:
        index.extend(struct.pack('>IIII', tag, 6, len(data), 1))
        data.extend(value.encode() + b'\0')
    return b'\x8e\xad\xe8\x01' + bytes(4) + struct.pack('>II', len(tags), len(data)) + index + data


def cpio(name, content, inode):
    name = name.encode() + b'\0'
    fields = [inode, 0o100644, 0, 0, 1, 0, len(content), 0, 0, 0, 0, len(name), 0]
    header = b'070701' + ''.join(f'{i:08x}' for i in fields).encode() + name
    return header + bytes(-len(header) % 4) + content + bytes(-len(content) % 4)


def create_fixtures(root, binary):
    import pycdlib
    import brotli
    import lz4.frame

    data = b'ArcSafe generated fixture\x00' * 1024
    names = {'日本語.txt': data, '中文.txt': data[::-1]}
    iso = pycdlib.PyCdlib()
    iso.new(interchange_level=3)
    iso.add_fp(io.BytesIO(data), len(data), iso_path='/FILE.TXT;1')
    path = root / 'plain.iso'
    iso.write(str(path))
    iso.close()
    yield path, {'FILE.TXT': data}
    for is_udf in (False, True):
        iso = pycdlib.PyCdlib()
        iso.new(interchange_level=3, joliet=3, udf='2.60' if is_udf else None)
        iso.add_directory(iso_path='/DIR', joliet_path='/目录', udf_path='/目录' if is_udf else None)
        for i, (name, content) in enumerate(names.items()):
            iso.add_fp(io.BytesIO(content), len(content), iso_path=f'/DIR/FILE{i}.TXT;1',
                       joliet_path='/目录/' + name, udf_path='/目录/' + name if is_udf else None)
        path = root / ('sample.udf' if is_udf else 'sample.iso')
        iso.write(str(path))
        iso.close()
        yield path, {f'目录/{name}': content for name, content in names.items()}
    path = root / 'sample.ar'
    path.write_bytes(ar([('first.txt/', data), ('second.txt/', data[::-1])]))
    yield path, {'first.txt': data, 'second.txt': data[::-1]}
    path = root / 'gnu-long.ar'
    long_name = '日本語のファイル名.txt'
    path.write_bytes(ar([('//', long_name.encode() + b'/\n'), ('/0', data)]))
    yield path, {long_name: data}
    path = root / 'bsd-long.ar'
    long_name = '非常长的中文文件名字.txt'
    encoded = long_name.encode()
    path.write_bytes(ar([(f'#1/{len(encoded)}', encoded + data)]))
    yield path, {long_name: data}
    control, payload = tar_bytes('control', b'Package: arcsafe-test\n'), tar_bytes('中文.txt', data)
    path = root / 'sample.deb'
    path.write_bytes(ar([('debian-binary', b'2.0\n'), ('control.tar.gz', control), ('data.tar.gz', payload)]))
    yield path, {'debian-binary': b'2.0\n', 'control.tar.gz': control, 'data.tar.gz': payload}
    lead = b'\xed\xab\xee\xdb\x03\x00' + bytes(90)
    signature = rpm_header([])
    payload = b''.join(cpio('./' + name, content, i+1) for i, (name, content) in enumerate(names.items()))
    payload += cpio('TRAILER!!!', b'', 3)
    path = root / 'sample.rpm'
    path.write_bytes(lead + signature + rpm_header([(1124, 'cpio'), (1125, 'gzip')]) + gzip.compress(payload))
    yield path, names
    for ext, packed in [('lz4', lz4.frame.compress(data, content_checksum=True, block_checksum=True)), ('br', brotli.compress(data))]:
        path = root / ('中文.img.' + ext)
        path.write_bytes(packed)
        yield path, {'中文.img': data}
    path = root / 'sample.exe'
    path.write_bytes(binary.read_bytes())
    with zipfile.ZipFile(path, 'a', compression=zipfile.ZIP_DEFLATED) as archive:
        for name, content in names.items():
            archive.writestr(name, content)
    yield path, names


def execute(binary, *args, check=True):
    result = subprocess.run([str(binary), *map(str, args)], capture_output=True, encoding='utf-8', errors='replace')
    if check and result.returncode:
        raise RuntimeError(f'{args}: {result.returncode}\n{result.stdout}\n{result.stderr}')
    return result


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('binary', type=Path)
    parser.add_argument('evidence', type=Path)
    args = parser.parse_args()
    binary = args.binary.resolve()
    results = []
    with tempfile.TemporaryDirectory(prefix='ArcSafe-stage31-') as temp:
        root = Path(temp)
        for archive, expected in create_fixtures(root, binary):
            before = sha(archive)
            output = root / (archive.name + '.out')
            journal = root / (archive.name + '.journal')
            listing = execute(binary, 'list', archive, '--json')
            integrity = execute(binary, 'verify', archive, check=False)
            if archive.suffix == '.exe':
                assert integrity.returncode == 0 and 'Healthy' in integrity.stdout
            else:
                assert integrity.returncode != 0 and 'Independent checksums' in integrity.stderr, (archive.name, integrity.stderr)
            execute(binary, 'extract', archive, '-o', output, '--journal', journal)
            execute(binary, 'resume', journal)
            found = {p.relative_to(output).as_posix(): sha(p) for p in output.rglob('*') if p.is_file()}
            reference = {name: hashlib.sha256(content).hexdigest() for name, content in expected.items()}
            assert {name: (output / name).stat().st_size for name in found} == {
                name: len(content) for name, content in expected.items()}
            assert found == reference, (archive.name, found, reference)
            assert before == sha(archive), archive.name
            status = execute(binary, 'status', journal)
            assert 'Finished: true' in status.stdout
            selected = next(iter(expected))
            selected_output = root / (archive.name + '.selected')
            execute(binary, 'extract', archive, '-o', selected_output, '--select', selected)
            selected_hashes = {p.relative_to(selected_output).as_posix(): sha(p) for p in selected_output.rglob('*') if p.is_file()}
            assert selected_hashes == {selected: reference[selected]}
            assert (selected_output / selected).stat().st_size == len(expected[selected])
            refusal = execute(binary, 'plan', archive, '-o', root / 'refused', '--mode', 'max-space', check=False)
            if archive.name != 'sample.ar':
                assert 'Refused:' in refusal.stdout or refusal.returncode != 0, archive.name
            assert sha(archive) == before, archive.name
            results.append({'fixture': archive.name, 'source_sha256': before, 'output_sha256': found,
                            'journal_sha256': sha(journal), 'status': status.stdout,
                            'completed_safe_journal_reopened': True, 'selected_sha256': selected_hashes,
                            'max_space_plan': refusal.stdout + refusal.stderr, 'listing': listing.stdout,
                            'integrity': integrity.stdout + integrity.stderr})
            print(f'PASS {archive.name}', flush=True)
            args.evidence.parent.mkdir(parents=True, exist_ok=True)
            args.evidence.write_text(json.dumps(results, indent=2, ensure_ascii=False), encoding='utf-8')
        malformed = {
            'truncated.ar': (root / 'sample.ar').read_bytes()[:-2],
            'traversal.ar': ar([('../escape/', b'forbidden')]),
            'thin.ar': b'!<thin>\n',
            'corrupt.rpm': (root / 'sample.rpm').read_bytes()[:-3],
            'truncated.lz4': (root / '中文.img.lz4').read_bytes()[:-3],
            'trailing.br': (root / '中文.img.br').read_bytes() + b'trailing',
        }
        bad_iso = bytearray((root / 'plain.iso').read_bytes())
        bad_iso[16 * 2048 + 158] ^= 0x80
        malformed['corrupt.iso'] = bad_iso
        bad_udf = bytearray((root / 'sample.udf').read_bytes())
        bad_udf[256 * 2048 + 16] ^= 1
        malformed['corrupt.udf'] = bad_udf
        for name, content in malformed.items():
            source = root / name
            source.write_bytes(content)
            original = sha(source)
            out = root / (name + '.out')
            journal = root / (name + '.journal')
            result = execute(binary, 'extract', source, '-o', out, '--journal', journal, check=False)
            assert result.returncode and not out.exists() and not journal.exists(), (name, result.stdout, result.stderr)
            assert sha(source) == original
            results.append({'fixture': name, 'malformed_refused': True, 'source_sha256': original, 'error': result.stderr})
            print(f'PASS rejected {name}', flush=True)
            args.evidence.write_text(json.dumps(results, indent=2, ensure_ascii=False), encoding='utf-8')


if __name__ == '__main__':
    main()
