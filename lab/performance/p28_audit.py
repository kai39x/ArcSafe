"""Check paired P28 evidence and summarize timings without executing ArcSafe."""
import json
from pathlib import Path
from statistics import median
import sys

MIB = 1024**2
HASHES = {
    'pre20': '9111a52f5cf4cfd22f9f5ca135aef7b63d250003636e4106e127c39978cc9d71',
    'p24': '67329ebb615af74ff0ed78abc7ac2918799aaae8ab32e42c0b34d47a91f5062a',
}
EOF, STREAM = 'Reverse truncation', 'Member streaming'
ORDER = ('p24/eof', 'p24/least-space', 'p24/prefer-speed', 'pre20/prefer-speed')


def compare(a, b):
    return dict(wins=sum(x < y for x, y in zip(a, b, strict=True)),
                median_gain_percent=round(100 * (1 - median(a) / median(b)), 2))


def audit(folder):
    if not __debug__:
        raise ValueError('Run with assertions enabled')
    samples, results = {}, {}
    for name in ('calibrate', 'calibrate-trace', 'holdout', 'holdout-trace', 'edges'):
        header, *cases = map(json.loads, (folder / (name + '.jsonl')).read_text().splitlines())
        traced = name.endswith('-trace')
        group = name.split('-')[0]
        assert header['trace'] == traced and header['group'] == group
        assert header['volume'] == dict(filesystem='NTFS', fixed=True)
        assert {k: v['sha256'] for k, v in header['builds'].items()} == HASHES
        expected = []
        for method in (0, 8):
            sizes = {'calibrate': [96 * MIB], 'holdout': [(48 if method else 112) * MIB],
                     'edges': [32 * MIB - 1, 32 * MIB, 128 * MIB, 128 * MIB + 1]}[group]
            expected.extend((method, n, r) for n in sizes for r in (0, 256 * MIB))
        assert [(c['method'], c['size'], c['reserve']) for c in cases] == expected
        for c in cases:
            method, size, reserve = c['method'], c['size'], c['reserve']
            fixture = (c['source'], c['expected'], c['seed'])
            assert samples.setdefault((method, size), fixture) == fixture
            assert c['expected']['payload.bin']['bytes'] == size
            speed = STREAM if reserve else EOF
            if group == 'edges':
                a, b = (c['plans'][k] for k in ('least-space', 'prefer-speed'))
                assert a['strategy'] == STREAM and a['estimates'] == b['estimates']
                inside = size in (32 * MIB, 128 * MIB)
                assert b['strategy'] == (speed if inside else STREAM)
                assert ('lower modeled peak' in b['reason'][0]) != inside
                continue
            out = results.setdefault(f'{group}-{method}-{reserve // MIB}', {})
            order = ORDER[:3] if traced else ORDER
            assert [(r['pair'], r['build'] + '/' + r['label']) for r in c['rows']] == [
                (i + 1, label) for i in range(1 if traced else 5)
                for label in (reversed(order) if i % 2 else order)]
            times = {k: [] for k in order}
            for row in c['rows']:
                key = row['build'] + '/' + row['label']
                strategy = {'eof': EOF, 'least-space': STREAM, 'prefer-speed': speed}[row['label']]
                assert row['strategy'] == strategy and row['released'] > 0
                assert row['source_after']['bytes'] == (0 if strategy == EOF else c['source']['bytes'])
                assert ('timings' in row) == traced and row['seconds'] > 0
                assert row['samples'] >= 2 and row['peakWorkingSetBytes'] > 0
                if row['label'] == 'prefer-speed':
                    assert out.setdefault('estimates', row['estimates']) == row['estimates']
                if traced:
                    stages = row['timings']['stages']
                    assert stages['execution_preflight']['calls'] == 1
                    out[key] = {k: [s['calls'], s['bytes'], round(s['elapsed_ns'] / 1e6, 3)]
                                for k, s in stages.items() if k.endswith(('_sync', '_read', '_preflight'))
                                or k in ('space_check', 'restart_index', 'verify_output')}
                times[key].append(row['seconds'])
            if not traced:
                for key in times:
                    assert median(times[key]) == c['summary'][key]['seconds']['median']
                eof, stream, preferred, older = (times[k] for k in ORDER)
                out.update(eof_vs_stream=compare(eof, stream),
                           preference_vs_alternative=compare(preferred, eof if reserve else stream),
                           preference_vs_pre20=compare(preferred, older))
                peaks = [c['summary'][k]['peakAdditionalJobBytes']['median'] for k in ORDER]
                out['median_job_peaks'] = dict(zip(ORDER, peaks))
                assert peaks[0] > peaks[1] and out['estimates'][0] > out['estimates'][1]
    recovery = json.loads((folder / 'recovery.json').read_text(encoding='utf-8'))
    assert recovery['binary']['sha256'] == HASHES['p24']
    assert recovery['older']['sha256'] == HASHES['pre20']
    assert [r['strategy'] for r in recovery['recovery']] == [EOF, EOF, STREAM, STREAM, EOF]
    assert all(r['checkpoint']['done'] for r in recovery['recovery'])
    assert recovery['review']['source_after'] == recovery['review']['source_before']
    final = json.loads((folder / 'final-recovery.json').read_text(encoding='utf-8'))
    messages = json.loads((folder / 'messages.json').read_text(encoding='utf-8'))
    assert final['binary'] == messages['binary']
    assert final['older'] == recovery['binary']
    assert final['review']['source_after'] == final['review']['source_before']
    assert [r['strategy'] for r in messages['reviews']] == [EOF, STREAM]
    assert [r['strategy'] for r in final['recovery']] == [EOF, EOF, STREAM, STREAM, EOF]
    assert all(r['checkpoint']['done'] for r in final['recovery'])
    return results


if __name__ == '__main__':
    print(json.dumps(audit(Path(sys.argv[1])), indent=2))
