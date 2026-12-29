"""Check P21 trials against the two opt-in profiles and the original P20 build."""
import json
from pathlib import Path
from statistics import median
import sys


def require(condition, label):
    if not condition:
        raise ValueError(label)


def read(path, builds, cases, pairs=0):
    header, *rows = [json.loads(s) for s in path.read_text(encoding='utf-8').splitlines()]
    require(header['builds'] == builds and header['interval'] == 0.05, path)
    current = None
    grouped = {}
    for row in rows:
        case = row['case']
        if 'archive' in row:
            require(case not in grouped and cases.setdefault(case, row) == row, (path, case))
            current = case
            grouped[case] = []
            continue
        require(case == current and row['returncode'] == 0 and row['samples'] >= 2
                and row['verified'] == cases[case]['files'], (path, case, row['pair']))
        require(('profile' in row) == (pairs == 0), (path, case, 'tracing'))
        grouped[case].append(row)
    for case, trials in grouped.items():
        order = range(len(builds))
        expected = [(i, j) for i in range(pairs or 1) for j in (order[::-1] if i % 2 else order)]
        require([(r['pair'], r['build']) for r in trials] == expected, (path, case, 'order'))
    return grouped


def check_profiles(case, old, new, files):
    fields = ['source_read', 'stage_write', 'stage_sync', 'journal_sync', 'directory_sync',
              'source_sync', 'space_check', 'verify_output', 'source_mutation']
    for key in fields:
        for metric in ('calls', 'bytes'):
            require(old['stages'].get(key, {}).get(metric) == new['stages'].get(key, {}).get(metric),
                    (case, key, metric))
    counts = new['counters']
    require(old['counters'] == {k: v for k, v in counts.items() if not k.startswith('sample_')},
            (case, 'counters'))
    actual = {k: v for k, v in counts.items() if k.startswith('sample_') and k != 'sample_periodic'}
    expected = {}
    if not case.startswith('safe'):
        expected.update(sample_stage_synced=files, sample_finished=1)
        if case.startswith('stored'):
            expected.update(sample_before_hole=1, sample_stream_ready=3)
        else:
            expected.update(sample_before_truncate=files)
    require(actual == expected, (case, actual, expected))
    total = sum(actual.values()) + counts.get('sample_periodic', 0)
    require(total == new['stages'].get('space_sample', {}).get('calls', 0), (case, 'samples'))


def main(root):
    cases = {}

    def builds(name):
        with (root / name).open(encoding='utf-8') as stream:
            return json.loads(next(stream))['builds']

    reference = builds('base.jsonl')
    candidate = builds('candidate.jsonl')
    require(len(reference) == len(candidate) == 1 and reference != candidate, 'builds')
    base = read(root / 'base.jsonl', reference, cases)
    after_profiles = read(root / 'candidate.jsonl', candidate, cases)
    require(base.keys() == after_profiles.keys() == {
        'target', 'scale', 'safe', 'safe-reserve', 'stored', 'stored-reserve', 'reserve', 'deflate'
    }, 'profile coverage')
    for case in base:
        check_profiles(case, base[case][0]['profile'], after_profiles[case][0]['profile'], cases[case]['files'])
    trials = read(root / 'pairs.jsonl', reference + candidate, cases, 5)
    require(trials.keys() == base.keys() - {'scale'}, 'timing coverage')
    original = builds('original.jsonl')[:1]
    require(original[0]['sha256'] == '9111a52f5cf4cfd22f9f5ca135aef7b63d250003636e4106e127c39978cc9d71',
            'pre-P20 reference')
    prior = read(root / 'original.jsonl', original + candidate, cases, 5)
    require('target' in prior and prior.keys() <= base.keys(), 'missing original comparison')
    repeat = read(root / 'repeat.jsonl', reference + candidate, cases, 9)
    require(repeat.keys() == {'safe-reserve', 'safe', 'deflate'}, 'repeat coverage')
    for label, rows in [('P20', trials), ('original', prior), ('repeat', repeat)]:
        for case, runs in rows.items():
            before, after = [[r['seconds'] for r in runs if r['build'] == i] for i in (0, 1)]
            wins = sum(a < b for a, b in zip(after, before))
            print(label, case, round(median(before), 4), round(median(after), 4), wins)
    with (root / 'boundaries.jsonl').open(encoding='utf-8') as stream:
        require(json.loads(next(stream))['builds'] == reference + candidate, 'boundary builds')
        checkpoints = [json.loads(s) for s in stream]
    require(len(checkpoints) == 8, 'boundary run count')
    for case, key, pairs in [('deflate', 'deflate', 3), ('small-files', 'target', 1)]:
        for pair in range(pairs):
            rows = [r for r in checkpoints if r['case'] == case and r['pair'] == pair]
            require(sorted(r['build'] for r in rows) == [0, 1], (case, pair))
            for row in rows:
                require(row['archive'] == cases[key]['archive'], (case, 'archive'))
                require([p for p, _ in row['samples']] ==
                        ['StageSynced', 'BeforeTruncate'] * cases[key]['files'], (case, 'order'))
                require(row['peak'] == max(v for _, v in row['samples']), (case, 'peak'))
            differences = sum(a != b for a, b in zip(rows[0]['samples'], rows[1]['samples']))
            print(case, pair, 'different allocations', differences, 'peaks', [r['peak'] for r in rows])
    all_rows = [r for group in (base, after_profiles, trials, prior, repeat)
                for rows in group.values() for r in rows]
    print('runs', len(all_rows), 'verified files', sum(r['verified'] for r in all_rows))


if __name__ == '__main__':
    main(Path(sys.argv[1]))
