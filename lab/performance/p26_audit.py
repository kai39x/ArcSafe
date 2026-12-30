"""Recompute the P26 evidence with Python's standard library only."""
import json
from pathlib import Path
from statistics import median
import sys

HASHES = {
    'original': '9111a52f5cf4cfd22f9f5ca135aef7b63d250003636e4106e127c39978cc9d71',
    'p24': '67329ebb615af74ff0ed78abc7ac2918799aaae8ab32e42c0b34d47a91f5062a',
    'trial': '7b1ee06c891e18dc5176e9908f3f502c2e8bee0c9da73637d20bfb74d838e153',
}
RESERVES = [None, 256 * 1024**2]
METRICS = ('seconds', 'peakAdditionalJobBytes', 'peakVolumeUsedDeltaBytes', 'peakWorkingSetBytes')


def stats(rows):
    result = {}
    for key in dict.fromkeys(r['build'] for r in rows):
        values = [r for r in rows if r['build'] == key]
        result[key] = {}
        for metric in METRICS:
            data = [r[metric] for r in values]
            result[key][metric] = [median(data), min(data), max(data)]
        if key != 'trial':
            times = [r['seconds'] for r in values]
            trial = [r['seconds'] for r in rows if r['build'] == 'trial']
            result[key]['wins_by_trial'] = sum(t < b for t, b in zip(trial, times, strict=True))
            result[key]['gain_percent'] = 100 * (1 - median(trial) / median(times))
    return result


def audit(folder):
    if not __debug__:
        raise RuntimeError('Enable assertions')
    inputs, commands, releases, passes, results, combined = {}, {}, {}, {}, {}, {}

    def load(name):
        header, *rows = map(json.loads, (folder / (name + '.jsonl')).read_text().splitlines())
        for k, info in header['builds'].items():
            assert info['sha256'] == HASHES[k]
        if name in ('checks', 'budget'):
            return rows
        assert header['sample'] == (0.002 if name == 'disk' else 0.05)
        assert header['disk'] == {'filesystem': 'NTFS', 'fixed': True} and header['seed'] == 2202
        for r in rows:
            case = r['case']
            if 'archive' in r:
                assert inputs.setdefault(case, r) == r
                continue
            label = (case, r['reserve'])
            assert r['returncode'] == 0 and r['verified'] == len(inputs[case]['expected'])
            assert r['peakWorkingSetBytes'] > 0 and r['samples'] > 1
            assert commands.setdefault(label, r['cmd']) == r['cmd']
            assert releases.setdefault(case, r.get('released')) == r.get('released')
            assert (case == 'safe') == ('released' not in r)
            assert ('profile' in r) == (name in ('profile', 'trialprofile'))
        return [r for r in rows if 'seconds' in r]

    for name, build in [('profile', 'p24'), ('trialprofile', 'trial')]:
        rows = load(name)
        assert len(rows) == len({(r['case'], r['reserve']) for r in rows}) == 16
        for r in rows:
            case = r['case']
            s, c = r['profile']['stages'], r['profile']['counters']
            n = 0 if case in ('twelve', 'safe') else r['verified']
            assert r['build'] == build and r['profile']['first_publish_ns'] > 0
            assert c.get('deflate_indexes_reused', 0) == n
            for stage in ('restart_index', 'restart_index_proof'):
                assert s.get(stage, {}).get('calls', 0) == n
            assert r['plan']['stages'].get('restart_index', {}).get('calls', 0) == n
            assert s['stage_write']['bytes'] == sum(v['bytes'] for v in inputs[case]['expected'].values())
            data = {k: s.get(k, {}).get('bytes', 0) for k in
                    ('restart_index', 'restart_index_proof', 'verify_source', 'verify_output',
                     'stage_write', 'source_read')}
            data.update({k: c.get(k, 0) for k in ('durable_appends', 'synced_releases')})
            for stage in ('stage_sync', 'journal_sync', 'source_sync', 'directory_sync'):
                data[stage] = s.get(stage, {}).get('calls', 0)
            assert passes.setdefault((case, r['reserve']), data) == data
    assert len(passes) == 16
    for name, keys, cases in (
        ('pairs', ['p24', 'trial'], ['random64', 'mixed16', 'twelve16']),
        ('controls', ['p24', 'trial'], ['twelve', 'safe']),
        ('disk', ['trial', 'p24'], ['random64']),
        ('repeat', ['trial', 'p24', 'original'], ['mixed16', 'twelve16']),
    ):
        rows = load(name)
        assert len(rows) == len(keys) * len(cases) * 10
        for case in cases:
            for reserve in RESERVES:
                data = [r for r in rows if r['case'] == case and r['reserve'] == reserve]
                assert [(r['pair'], r['build']) for r in data] == [
                    (i, k) for i in range(5) for k in (reversed(keys) if i % 2 else keys)]
                label = case + ('-reserve' if reserve else '-default')
                results[name + '-' + label] = stats(data)
                if name in ('pairs', 'repeat'):
                    combined.setdefault(label, []).extend(r for r in data if r['build'] != 'original')
    results.update({'total-' + k: stats(v) for k, v in combined.items()})
    checks = load('checks')
    assert len(checks) == 19
    assert {r['kind'] for r in checks[:4]} == {'short-zip', 'short-stream', 'bad-crc', 'bad-size'}
    for r in checks[:4]:
        assert r['results']['p24'] == r['results']['trial'] and r['results']['p24']['code'] == 4
    assert checks[4]['archive'] == inputs['mixed16']['archive']
    assert {r['build'] for r in checks[5:7]} == {'p24', 'trial'}
    for r in checks[5:7]:
        assert r['stopped']['exit'] == 3 and r['state']['done']
    cross = checks[7:11]
    assert {(r['writer'], r['reader'], r['point']) for r in cross} == {
        (w, r, p) for w, r in [('p24', 'trial'), ('trial', 'p24')]
        for p in ['StreamHoleZeroed', 'StreamChunkReady']}
    assert all(r['checkpoint']['done'] for r in cross)
    assert len({r['final_source']['sha256'] for r in cross}) == 1
    assert {r['point'] for r in checks[11:]} == {
        'StreamChunkReady', 'StreamHoleSynced', 'StreamChunkRecorded', 'StreamBatchWriting'}
    for a, b in zip(checks[11::2], checks[12::2], strict=True):
        assert (a['build'], b['build']) == ('p24', 'trial')
        for k in ('point', 'checkpoint', 'holes', 'source_at_stop_sha256', 'partial_sha256',
                  'checkpoint_bits', 'final_sha256', 'final_checkpoint', 'tamper_refused'):
            assert a[k] == b[k], k
        assert a['final_checkpoint']['done'] and a['tamper_refused'] == (a['point'] == 'StreamHoleSynced')
        assert a['final_sha256'] == a['expected_sha256'] == b['expected_sha256']
    budget = load('budget')
    assert len(budget) == 4
    for i, case in [(0, 'random64'), (2, 'mixed16')]:
        first, second = budget[i:i+2]
        assert first['archive'] == inputs[case]['archive']
        assert first['build'] == 'p24' and second == dict(first, build='trial')
        assert first['refused'] == first['floor'] - 4194304 and first['accepted'] == first['floor'] + 4194304
    meta, a, b = map(json.loads, (folder / 'bits.jsonl').read_text().splitlines())
    assert all(meta['builds'][k]['sha256'] == HASHES[k] for k in ('p24', 'trial'))
    assert (a['writer'], a['reader']) == ('p24', 'trial')
    assert b == dict(a, writer='trial', reader='p24')
    assert 0 < a['chunks'][0]['bits'] <= 7 and a['state']['streamChunks'] == 1
    assert a['final']['done'] and a['output'] == meta['expected']['payload.bin']
    results['checks'] = dict(resumed=16, rejected=8, floors=[r['floor'] for r in budget[::2]],
                             restart_bits=a['chunks'][0]['bits'])
    return results


if __name__ == '__main__':
    print(json.dumps(audit(Path(sys.argv[1])), indent=2))
