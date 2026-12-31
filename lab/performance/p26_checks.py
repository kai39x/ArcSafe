"""P26. Reject malformed streams, compare recovery and test live write guards."""
import argparse
import json
import random
from pathlib import Path
import shutil
import struct
import subprocess
import tempfile
import zipfile

from p02_benchmark import KEEP_FREE, MIB, file_record, verify_output
from p03_profile import environment, extract_options, generated_zip, invoke, stop_at, verified_status
from p05_preflight import recovery
from p25_checks import guard
from p26_deflate import BUILDS, WORK, check, fixture
from streaming import exercise, fixture as restart_fixture, plan_from


def damage(original, kind):
    data = bytearray(original)
    central = struct.unpack_from('<I', data, len(data) - 6)[0]
    assert data[central:central + 4] == b'PK\x01\x02'
    if kind == 'short-zip':
        return data[:-20]
    if kind == 'short-stream':
        # Keep the directory and both size fields consistent with the shortened payload.
        packed = struct.unpack_from('<I', data, 18)[0]
        struct.pack_into('<I', data, 18, packed - 1)
        struct.pack_into('<I', data, central + 20, packed - 1)
        struct.pack_into('<I', data, len(data) - 6, central - 1)
        del data[central - 1]
    elif kind == 'bad-crc':
        data[14] ^= 1
        data[central + 16] ^= 1
    elif kind == 'bad-size':
        data[22] ^= 1
        data[central + 24] ^= 1
    else:
        raise ValueError(kind)
    return data


def rejection(binary, folder, damaged):
    archive = folder / 'sample.zip'
    archive.write_bytes(damaged)
    before = file_record(archive)
    opts = extract_options(archive, 'max-space', 1, ['--stream=16'])
    result = subprocess.run([binary, 'extract', *opts, '--yes'], env=environment(False),
                            cwd=folder, capture_output=True, timeout=60)
    assert 0 < result.returncode < 10 and file_record(archive) == before
    assert not (folder / 'job.journal').exists() and not (folder / 'out').exists()
    message = (result.stdout + result.stderr).decode('utf-8', 'replace').replace(str(folder), '<trial>')
    return dict(code=result.returncode, message=message.strip(), archive=before)


def budget():
    with (WORK / 'budget.jsonl').open('x', encoding='utf-8') as out:
        print(json.dumps(dict(builds={k: file_record(v) for k, v in BUILDS.items()})), file=out)
        for kind, batch in [('random', 64), ('mixed', 16)]:
            with tempfile.TemporaryDirectory(dir=WORK) as temp:
                root = Path(temp)
                archive, expected = fixture(root, kind)
                record = file_record(archive)
                for key, binary in BUILDS.items():
                    with tempfile.TemporaryDirectory(dir=root) as trial:
                        folder = Path(trial)
                        source = folder / archive.name
                        shutil.copyfile(archive, source)
                        opts = extract_options(source, 'max-space', 1, [f'--stream={batch}'])
                        _, plan, _ = invoke(binary, ['plan', *opts], folder)
                        floor = next(int(line.split(': ')[1]) for line in plan.splitlines()
                                     if line.startswith('Estimated peak additional bytes: ')) - KEEP_FREE
                        assert 8 * MIB < floor < 128 * MIB
                        for delta in (-4 * MIB, 4 * MIB):
                            reserve = shutil.disk_usage(folder).free - floor - delta
                            opts[opts.index('--keep-free') + 1] = str(reserve)
                            _, stdout, stderr = invoke(binary, ['extract', *opts, '--yes'], folder,
                                                       expected_exit=3 if delta < 0 else 0)
                            if delta < 0:
                                assert 'Insufficient free space' in stdout + stderr
                                assert file_record(source) == record and not (folder / 'out').exists()
                                assert not (folder / 'job.journal').exists()
                            else:
                                assert shutil.disk_usage(folder).free >= reserve
                                verify_output(folder / 'out', expected)
                                state = verified_status(binary, folder)
                        print(json.dumps(dict(build=key, kind=kind, batch=batch, archive=record,
                                              floor=floor, refused=floor-4*MIB, accepted=floor+4*MIB,
                                              released=state['recordedAllocatedRelease'])), file=out, flush=True)


def bits():
    # Non-uniform bytes favor Huffman-coded blocks over byte-aligned Stored blocks.
    with tempfile.TemporaryDirectory(dir=WORK) as temp, (WORK / 'bits.jsonl').open('x', encoding='utf-8') as out:
        root = Path(temp)
        payload = root / 'payload.bin'
        archive = root / 'sample.zip'
        rng = random.Random(26)
        table = bytes(i & 63 for i in range(256))
        with payload.open('xb') as data:
            for _ in range(48):
                data.write(rng.randbytes(MIB).translate(table))
        with zipfile.ZipFile(archive, 'x') as bundle:
            bundle.writestr(zipfile.ZipInfo('payload.bin'), payload.read_bytes(), zipfile.ZIP_DEFLATED)
        expected = {payload.name: file_record(payload)}
        print(json.dumps(dict(builds={k: file_record(v) for k, v in BUILDS.items()},
                              expected=expected, archive=file_record(archive))), file=out)
        for writer, reader in [('p24', 'trial'), ('trial', 'p24')]:
            with tempfile.TemporaryDirectory(dir=root) as scratch:
                folder = Path(scratch)
                source = folder / archive.name
                shutil.copyfile(archive, source)
                cmd = ['extract', *extract_options(source, 'max-space', 1, ['--stream=16']), '--yes']
                stopped = stop_at(BUILDS[writer], cmd, folder, 'StreamChunkRecorded', False, True)
                journal = folder / 'job.journal'
                chunks = plan_from(journal)['stream_chunks']['0']
                assert stopped['exit'] and 0 < chunks[0]['bits'] <= 7
                _, report, _ = invoke(BUILDS[reader], ['status', journal.name, '--verify-json'], folder)
                state = json.loads(report)
                assert state['streamChunks'] == 1 and state['streamOutputBytes'] == chunks[0]['output']
                invoke(BUILDS[reader], ['resume', journal.name, '--yes'], folder)
                verify_output(folder / 'out', expected)
                print(json.dumps(dict(writer=writer, reader=reader, chunks=chunks, state=state,
                                      final=verified_status(BUILDS[reader], folder),
                                      output=file_record(folder / 'out' / payload.name),
                                      source=file_record(source))), file=out, flush=True)


def main():
    if not __debug__:
        raise RuntimeError('Run with assertions enabled')
    check()
    parser = argparse.ArgumentParser()
    selection = parser.add_mutually_exclusive_group()
    selection.add_argument('--budget', action='store_true')
    selection.add_argument('--bits', action='store_true')
    args = parser.parse_args()
    if args.bits:
        return bits()
    if args.budget:
        return budget()
    with (WORK / 'checks.jsonl').open('x', encoding='utf-8') as out:
        def save(**data):
            print(json.dumps(data), file=out, flush=True)

        save(builds={k: file_record(v) for k, v in BUILDS.items()})
        with tempfile.TemporaryDirectory(dir=WORK) as temp:
            root = Path(temp)
            sample, _ = generated_zip(root, [('payload.bin', 2 * MIB)], zipfile.ZIP_DEFLATED)
            for kind in ('short-zip', 'short-stream', 'bad-crc', 'bad-size'):
                damaged = damage(sample.read_bytes(), kind)
                rows = {}
                for key, binary in BUILDS.items():
                    with tempfile.TemporaryDirectory(dir=root) as folder:
                        rows[key] = rejection(binary, Path(folder), damaged)
                save(kind=kind, results=rows)
                assert rows['p24'] == rows['trial']
        with tempfile.TemporaryDirectory(dir=WORK) as temp:
            root = Path(temp)
            archive, expected = fixture(root, 'mixed')
            cmd = ['extract', *extract_options(archive, 'max-space', 1, ['--stream=16']), '--yes']
            save(archive=file_record(archive), expected=expected)
            for key, binary in BUILDS.items():
                save(build=key, **guard(binary, root, archive, expected, 'pressure'))
            for writer, reader in (('p24', 'trial'), ('trial', 'p24')):
                for point, kill in [('StreamChunkReady', False), ('StreamHoleZeroed', True)]:
                    row = recovery(BUILDS[writer], BUILDS[reader], root, archive, expected, cmd, point, kill)
                    save(writer=writer, reader=reader, **row)
        with tempfile.TemporaryDirectory(dir=WORK) as temp:
            root = Path(temp)
            archive, payload = restart_fixture(root, 'zip', 96)
            for point, occurrence in [('StreamChunkReady', 1), ('StreamHoleSynced', 1),
                                      ('StreamChunkRecorded', 2), ('StreamBatchWriting', 2)]:
                for key, binary in BUILDS.items():
                    with tempfile.TemporaryDirectory(dir=root) as folder:
                        save(build=key, **exercise(binary, Path(folder), archive, payload, '16',
                                                  point, occurrence, point == 'StreamHoleSynced'))


if __name__ == '__main__':
    main()
