"""Recheck single-member ZIP release choices on disposable Windows NTFS copies."""
import argparse
import json
from pathlib import Path
import re
import shutil
import tempfile
import zipfile
from unittest.mock import patch

from p02_benchmark import (
    KEEP_FREE, MIB, SAMPLE_SECONDS, file_record, measure, shared_allocation, storage,
    verify_output, work_allocation,
)
from p03_profile import environment, generated_zip, invoke, load_report, verified_status
from p09_release_choice import EOF, STREAM, METRICS, PROFILES, options, span, strategy


BUILDS = {
    'p24': Path('target/p24/p24.exe').resolve(),
    'pre20': Path('lab/performance/baselines/p20/arcsafe.exe').resolve(),
}
CASES = {
    'calibrate': (2202, (96, 96)),
    'holdout': (2828, (112, 48)),
    'edges': (2829, None),
}
SPEED = 'prefer-speed'


def trial(binary, archive, original, expected, reserve, label, traced):
    with tempfile.TemporaryDirectory(dir=archive.parent) as scratch:
        folder = Path(scratch)
        source = folder / archive.name
        shutil.copyfile(archive, source)
        if file_record(source) != original:
            raise ValueError('Disposable source differs')
        before = shared_allocation(source)
        cmd = ['extract', *options(reserve=reserve, extra=PROFILES[label]), '--yes']
        result = measure([binary, *cmd], folder, work_allocation(folder), environment(traced))
        log = result['log']
        if result['returncode'] or not result['peakWorkingSetBytes']:
            raise RuntimeError(log.replace(str(folder), '<trial>'))
        selected = strategy(log)
        want = EOF if label == 'eof' or (label == SPEED and not reserve) else STREAM
        if selected != want:
            raise ValueError((label, selected, want))
        verify_output(folder / 'out', expected)
        state = verified_status(binary, folder)
        released = before - shared_allocation(source)
        after = file_record(source)
        if released <= 0 or (selected == EOF and after['bytes'] != 0):
            raise ValueError('Missing source release')
        if selected == STREAM and (after['bytes'] != original['bytes']
                                   or state['recordedAllocatedRelease'] != released):
            raise ValueError('Source release disagrees with status')
        row = {key: result[key] for key in METRICS}
        row.update(strategy=selected, command=cmd, samples=len(result['samples']),
                   released=released, source_after=after)
        if label == SPEED:
            row['estimates'] = estimates(log)
        if traced:
            timing = load_report(folder / 'timings.json')
            if timing['stages']['execution_preflight']['calls'] != 1:
                raise ValueError('Expected one execution preflight')
            row['timings'] = timing
        return row


def estimates(log):
    return [int(re.search(rf'^{name} estimate: (\d+) bytes', log, re.M)[1])
            for name in ('Truncation', 'Sparse streaming')]


def check_edges(folder, archive, original, reserve, in_range):
    plans = {}
    for label in ('least-space', SPEED):
        args = ['plan', *options(reserve=reserve, extra=PROFILES[label])]
        seconds, log, _ = invoke(BUILDS['p24'], args, folder)
        plans[label] = dict(seconds=seconds, strategy=strategy(log), estimates=estimates(log),
                            reason=re.findall(r'^Speed preference: (.+)$', log, re.M))
    speed = plans[SPEED]
    default = plans['least-space']
    expected = (STREAM if reserve else EOF) if in_range else default['strategy']
    if (speed['strategy'] != expected or speed['estimates'] != default['estimates']
            or not speed['reason'] or ('lower modeled peak' in speed['reason'][0]) == in_range
            or file_record(archive) != original):
        raise ValueError(plans)
    return plans


def run(group, folder, size, method, seed, traced):
    with patch('p03_profile.SEED', seed):
        archive, expected = generated_zip(folder, [('payload.bin', size)], method)
    original = file_record(archive)
    for reserve in (0, KEEP_FREE):
        case = dict(size=size, method=method, seed=seed, reserve=reserve, source=original,
                    expected=expected)
        if group == 'edges':
            case['plans'] = check_edges(folder, archive, original, reserve,
                                        32 * MIB <= size <= 128 * MIB)
            yield case
            continue
        jobs = [('p24', label) for label in PROFILES]
        if not traced:
            jobs.append(('pre20', SPEED))
        rows = []
        for index in range(1 if traced else 5):
            for build, label in (jobs if index % 2 == 0 else reversed(jobs)):
                row = trial(BUILDS[build], archive, original, expected, reserve, label, traced)
                rows.append(dict(build=build, label=label, pair=index + 1, **row))
        if len({tuple(row['estimates']) for row in rows if 'estimates' in row}) != 1:
            raise ValueError('Different plan budgets')
        for plan in (EOF, STREAM):
            if len({r['source_after']['sha256'] for r in rows if r['strategy'] == plan}) != 1:
                raise ValueError('Source range mismatch')
        summary = {}
        for build, label in jobs:
            matching = [r for r in rows if (r['build'], r['label']) == (build, label)]
            summary[f'{build}/{label}'] = {k: span([r[k] for r in matching]) for k in METRICS}
        yield dict(case, rows=rows, summary=summary)


def check_messages(work):
    binary = work / 'p28.exe'
    result = dict(binary=file_record(binary), reviews=[])
    with tempfile.TemporaryDirectory(dir=work) as scratch:
        folder = Path(scratch)
        source, _ = generated_zip(folder, [('payload.bin', 64 * MIB)], zipfile.ZIP_STORED)
        before = file_record(source)
        for reserve, wanted, reason in [
            (0, EOF, 'Truncation avoids intermediate readbacks and syncs'),
            (KEEP_FREE, STREAM, 'Streaming groups writes to reduce keep-free checks'),
        ]:
            args = ['plan', *options(reserve=reserve, extra=PROFILES[SPEED])]
            _, log, _ = invoke(binary, args, folder)
            reasons = re.findall(r'^Speed preference: (.+)$', log, re.M)
            if strategy(log) != wanted or len(reasons) != 1 or not reasons[0].startswith(reason):
                raise ValueError((strategy(log), reasons))
            result['reviews'].append(dict(args=args, strategy=wanted, reason=reasons[0]))
        if file_record(source) != before or set(folder.iterdir()) != {source}:
            raise ValueError('Review modified its inputs')
        result['source'] = before
    with (work / 'messages.json').open('x', encoding='utf-8') as stream:
        json.dump(result, stream, indent=2)
        stream.write('\n')


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('group', choices=[*CASES, 'messages'])
    parser.add_argument('--trace', action='store_true')
    args = parser.parse_args()
    work = Path('target/p28').resolve()
    work.mkdir(parents=True, exist_ok=True)
    volume = storage(work)
    free = shutil.disk_usage(work).free
    if volume != dict(filesystem='NTFS', fixed=True) or free < 4 * 1024 * MIB:
        parser.error('Use fixed local NTFS with at least 4 GiB free')
    if args.trace and args.group in ('messages', 'edges'):
        parser.error('Tracing is only supported during calibration and holdout')
    if args.group == 'messages':
        return check_messages(work)
    seed, sizes = CASES[args.group]
    target = work / (args.group + ('-trace' if args.trace else '') + '.jsonl')
    with target.open('x', encoding='utf-8') as stream:
        meta = dict(group=args.group, trace=args.trace, volume=volume, free=free,
                    interval=SAMPLE_SECONDS, builds={k: file_record(v) for k, v in BUILDS.items()})
        print(json.dumps(meta), file=stream, flush=True)
        for method in (zipfile.ZIP_STORED, zipfile.ZIP_DEFLATED):
            tests = [sizes[method == zipfile.ZIP_DEFLATED] * MIB] if sizes else [
                32 * MIB - 1, 32 * MIB, 128 * MIB, 128 * MIB + 1]
            for size in tests:
                with tempfile.TemporaryDirectory(dir=work) as scratch:
                    for case in run(args.group, Path(scratch), size, method, seed, args.trace):
                        print(json.dumps(case), file=stream, flush=True)
                        print(method, size, case['reserve'], {key: round(v['seconds']['median'], 4)
                              for key, v in case.get('summary', {}).items()}, flush=True)


if __name__ == '__main__':
    main()
