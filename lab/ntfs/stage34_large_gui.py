"""Generate disposable >4 GiB ZIP64 fixtures for the Stage 34 GUI lab."""
import argparse
import ctypes
import json
import random
import shutil
import struct
import zipfile
from pathlib import Path

from stage34_gui_evidence import sha

GIB = 1024**3
MIB = 1024**2
LARGE = 4 * GIB + 8 * MIB


def write_reference(root):
    block = random.Random(34064).randbytes(8 * MIB - 8)
    with (root / 'large.bin').open('xb') as stream:
        for index in range(LARGE // (8 * MIB)):
            stream.write(struct.pack('<Q', index))
            stream.write(block)
    for name, seed in [('middle.bin', 34), ('last.bin', 64)]:
        (root / name).write_bytes(random.Random(seed).randbytes(MIB))
    return {name: root / name for name in ['large.bin', 'middle.bin', 'last.bin']}


class NonSeekable:
    def __init__(self, stream, unsigned_descriptor=False):
        self.stream = stream
        self.unsigned_descriptor = unsigned_descriptor
        self.stripped = 0

    def write(self, data):
        if self.unsigned_descriptor and len(data) == 24 and data.startswith(b'PK\x07\x08'):
            self.stripped += 1
            return self.stream.write(data[4:]) + 4
        return self.stream.write(data)

    def tell(self):
        return self.stream.tell()

    def seek(self, *args):
        raise OSError('non-seekable archive stream')

    def flush(self):
        self.stream.flush()


def generate(root, evidence, gui, deflate=False, descriptor=False, damage_descriptor=False,
             unsigned_descriptor=False, damage_sizes=False):
    assert not descriptor or deflate
    assert not damage_descriptor or descriptor
    assert not unsigned_descriptor or descriptor
    assert not damage_sizes or damage_descriptor
    root.mkdir(parents=True)
    evidence.mkdir(parents=True)
    fs = ctypes.create_unicode_buffer(64)
    assert ctypes.windll.kernel32.GetVolumeInformationW(root.anchor, None, 0, None, None, None, fs, len(fs))
    assert fs.value == 'NTFS'
    assert shutil.disk_usage(root).free >= 24 * GIB
    references = write_reference(root)
    hashes = {name: sha(path) for name, path in references.items()}
    sizes = {name: path.stat().st_size for name, path in references.items()}
    crc = root / 'large-crc.zip'
    truncated = root / 'large-partial.zip.crdownload'
    with crc.open('xb') as raw:
        sink = NonSeekable(raw, unsigned_descriptor) if descriptor else raw
        with zipfile.ZipFile(sink, 'w', compression=zipfile.ZIP_STORED, allowZip64=True) as archive:
            for name, path in references.items():
                item = zipfile.ZipInfo(name, (2026, 1, 1, 0, 0, 0))
                item.file_size = sizes[name]
                if deflate:
                    item.compress_type = zipfile.ZIP_DEFLATED
                    item._compresslevel = 1
                with path.open('rb') as source, archive.open(item, 'w', force_zip64=True) as dest:
                    shutil.copyfileobj(source, dest, 8 * MIB)
        if unsigned_descriptor:
            assert sink.stripped == len(references)
    print('Generated complete ZIP64', crc.stat().st_size, flush=True)
    original_hash = sha(crc)
    original_size = crc.stat().st_size
    with zipfile.ZipFile(crc) as archive, crc.open('rb') as source:
        assert archive.testzip() is None, 'Generated reference must be healthy'
        positions = {}
        for item in archive.infolist():
            assert item.compress_type == (zipfile.ZIP_DEFLATED if deflate else zipfile.ZIP_STORED)
            source.seek(item.header_offset + 26)
            n, x = struct.unpack('<HH', source.read(4))
            positions[item.filename] = {'header': item.header_offset,
                                        'data': item.header_offset + 30 + n + x,
                                        'size': item.file_size, 'packed': item.compress_size,
                                        'method': item.compress_type}
            assert bool(item.flag_bits & 8) == descriptor
            source.seek(item.header_offset + 6)
            assert bool(struct.unpack('<H', source.read(2))[0] & 8) == descriptor
            if descriptor:
                descriptor_at = positions[item.filename]['data'] + item.compress_size
                source.seek(descriptor_at)
                if unsigned_descriptor:
                    encoded = source.read(20)
                    assert not encoded.startswith(b'PK\x07\x08')
                    checksum, packed, size = struct.unpack('<IQQ', encoded)
                else:
                    signature, checksum, packed, size = struct.unpack('<4sIQQ', source.read(24))
                    assert signature == b'PK\x07\x08'
                assert (checksum, packed, size) == (item.CRC, item.compress_size, item.file_size)
                positions[item.filename]['descriptor_offset'] = descriptor_at
                positions[item.filename]['descriptor_bytes'] = 20 if unsigned_descriptor else 24
        source.seek(-98, 2)
        tail = source.read()
        assert b'PK\x06\x06' in tail and b'PK\x06\x07' in tail
        assert positions['middle.bin']['header'] > 4 * GIB
        assert positions['last.bin']['header'] > 4 * GIB
    shutil.copyfile(crc, truncated)
    assert sha(truncated) == original_hash
    last = positions['last.bin']
    with truncated.open('r+b') as stream:
        descriptor_prefix = 0 if unsigned_descriptor else 4
        stream.truncate(last['descriptor_offset'] + descriptor_prefix + (6 if damage_sizes else 8) if damage_descriptor else last['data'] + last['packed'] // 2)
        stream.flush()
    middle = positions['middle.bin']
    with crc.open('r+b') as stream:
        if damage_sizes:
            locations = [middle['descriptor_offset'] + descriptor_prefix + 8,
                         middle['descriptor_offset'] + descriptor_prefix + 16]
        else:
            locations = [middle['descriptor_offset'] + descriptor_prefix if damage_descriptor else middle['data'] + middle['packed'] // 2]
        for location in locations:
            stream.seek(location)
            byte = stream.read(1)
            stream.seek(location)
            stream.write(bytes([byte[0] ^ 0x80]))
        stream.flush()
    profiles = [('large-crc', crc, 'middle.bin', 'corrupt', True, list(hashes)),
                ('large-partial', truncated, 'last.bin', 'missing', False, list(hashes))]
    if damage_descriptor:
        no_index = root / 'large-descriptor-no-index.zip.crdownload'
        shutil.copyfile(crc, no_index)
        with no_index.open('r+b') as stream:
            stream.truncate(last['descriptor_offset'] + last['descriptor_bytes'])
        profiles = [('large-crc', crc, None, None, True, list(hashes)),
                    ('large-descriptor-no-index', no_index, 'middle.bin', 'corrupt', False, ['large.bin', 'middle.bin']),
                    ('large-partial', truncated, 'last.bin', 'missing', False, list(hashes))]
    cases = []
    for case, source, bad, state, complete, known in profiles:
        assert source.stat().st_size > 4 * GIB
        cases.append({'case': case, 'archive': str(source), 'output': str(source) + '.salvaged',
                      'source_bytes': source.stat().st_size, 'source_sha256_before': sha(source),
                      'expected_inventory_complete': complete, 'expected_known_members': known,
                      'expected_failed_member': bad, 'expected_failed_state': state,
                      'expected_recovered_sha256': {n: hashes[n] for n in known if n != bad},
                      'expected_recovered_sizes': {n: sizes[n] for n in known if n != bad}})
        if damage_descriptor:
            cases[-1]['expected_descriptor_warnings'] = ['middle.bin'] if complete else []
        print(case, cases[-1]['source_bytes'], cases[-1]['source_sha256_before'], flush=True)
    manifest = {'filesystem': fs.value, 'fixture_root': str(root), 'gui_sha256': sha(gui),
                'original_archive_sha256': original_hash, 'original_archive_bytes': original_size,
                'reference_sha256': hashes, 'reference_sizes': sizes, 'member_positions': positions,
                'compression': 'Deflate level 1' if deflate else 'Stored',
                'data_descriptor': descriptor,
                'descriptor_damage': damage_descriptor,
                'unsigned_descriptor': unsigned_descriptor,
                'damage_sizes': damage_sizes,
                'damage_offsets': locations,
                'cases': cases}
    (evidence / 'fixtures.json').write_text(json.dumps(manifest, indent=2), encoding='utf8')


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('root', type=Path)
    parser.add_argument('evidence', type=Path)
    parser.add_argument('gui', type=Path)
    parser.add_argument('--deflate', action='store_true')
    parser.add_argument('--descriptor', action='store_true')
    parser.add_argument('--damage-descriptor', action='store_true')
    parser.add_argument('--unsigned-descriptor', action='store_true')
    parser.add_argument('--damage-sizes', action='store_true')
    args = parser.parse_args()
    generate(args.root.resolve(), args.evidence.resolve(), args.gui.resolve(), args.deflate, args.descriptor, args.damage_descriptor, args.unsigned_descriptor, args.damage_sizes)
