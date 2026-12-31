"""Recompute P25 comparisons from saved, path-free measurements."""
import json
from pathlib import Path
from statistics import median
import sys

MIB = 1024**2
KNOWN = {
    'trial': '3fa47792c3717edd4e5be48ca42d63ab2b6e974e4eddb2bd05389420c8d3d5c6',
    'original': '9111a52f5cf4cfd22f9f5ca135aef7b63d250003636e4106e127c39978cc9d71',
    'p20': '685f4fb561dcbc464fb1369013af25396b3fd0c938d05af374b7254fe25d2e6d',
    'p24': '67329ebb615af74ff0ed78abc7ac2918799aaae8ab32e42c0b34d47a91f5062a',
}
METRICS = ('seconds', 'peakAdditionalJobBytes', 'peakVolumeUsedDeltaBytes', 'peakWorkingSetBytes')


def require(ok, message):
    if not ok:
        raise ValueError(message)


def summary(rows, keys, pairs):
    require(len(rows) == pairs * len(keys), 'Missing measurement')
    require([(r['pair'], r['build']) for r in rows] ==
            [(i, key) for i in range(pairs) for key in (keys if i % 2 == 0 else reversed(keys))],
            'Unexpected order')
    for row in rows:
        require(row['verified'] == 1 and row['returncode'] == 0 and 'profile' not in row
                and row['peakWorkingSetBytes'] > 0, 'Unverified run or tracing enabled')
    require(len({r.get('released') for r in rows}) == 1, 'Different allocation release')
    stats = {}
    for key in keys:
        data = [r for r in rows if r['build'] == key]
        stats[key] = {}
        for m in METRICS:
            values = [r[m] for r in data]
            stats[key][m] = [median(values), min(values), max(values)]
    trial = [r['seconds'] for r in rows if r['build'] == 'trial']
    for key in keys:
        if key != 'trial':
            ref = [r['seconds'] for r in rows if r['build'] == key]
            stats[key]['wins_by_trial'] = sum(a < b for a, b in zip(trial, ref, strict=True))
            stats[key]['gain_percent'] = 100 * (1 - median(trial) / median(ref))
    return stats


def audit(folder):
    hashes = dict(KNOWN)
    inputs = {}
    results = {}

    def load(name):
        meta, *rows = map(json.loads, (folder / (name + '.jsonl')).read_text().splitlines())
        for key, info in meta['builds'].items():
            require(hashes.setdefault(key, info['sha256']) == info['sha256'], 'Build changed')
        for row in rows:
            if 'archive' in row:
                label = (row.get('size', 96), row.get('case') == 'deflate')
                sample = (row['archive'], row['expected'])
                require(inputs.setdefault(label, sample) == sample, 'Different input or expected file')
        return rows

    for name in ('profile', 'scale', 'trialprofile'):
        for row in load(name):
            if 'seconds' not in row:
                continue
            stages = row['profile']['stages']
            counters = row['profile']['counters']
            size = row['size'] * MIB
            require(row['verified'] == 1 and row['released'] > 0 and row['returncode'] == 0,
                    'Profile did not finish')
            require(stages['source_read']['bytes'] == 3 * size
                    and stages['restart_index']['bytes'] == 2 * size
                    and stages['stage_write']['bytes'] == size, 'Unexpected pass count')
            output = stages['verify_output']['bytes'] + counters.get('parallel_verify_output_bytes', 0)
            require(output == 3 * size - 16 * MIB, 'Unexpected output verification')
            if row['build'] == 'trial':
                require(counters['parallel_verify_output_bytes'] == size - 16 * MIB,
                        'Worker did not check the expected prefix')
            results[f"{name}-{row['case']}-{row['size']}"] = dict(
                batches=counters['synced_releases'], verified_output=output, released=row['released'])
    for name, keys, cases in (
        ('pairs', ['p24', 'trial'], ('default', 'reserve')),
        ('repeat', ['trial', 'p24'], ('default', 'reserve')),
        ('references', ['original', 'p20', 'p24', 'trial'], ('default', 'reserve')),
        ('controls', ['p24', 'trial'], ('safe', 'safe-reserve', 'deflate')),
    ):
        rows = load(name)
        for case in cases:
            data = [r for r in rows if r['case'] == case and 'seconds' in r]
            require(all(r['size'] == (1024 if name in ('pairs', 'repeat') else 96) for r in data), 'Wrong size')
            results[name + '-' + case] = summary(data, keys, 5)
    checks = load('checks')
    for i in range(5):
        batch = [r for r in checks if r.get('pair') == i]
        require(len({r['reserve'] for r in batch}) == 1, 'Different reserves')
    for tight in (True, False):
        data = [r for r in checks if r.get('tight') is tight]
        require(all(r['minimum'] >= 0 and (r['headroom'] < 96*MIB if tight else
                    r['headroom'] > 192*MIB) for r in data), 'Headroom mismatch')
        results['tight' if tight else 'wide'] = summary(data, ['p24', 'trial'], 5)
    stopped = [r for r in checks if 'stopped' in r]
    killed = [r for r in checks if 'final_checkpoint' in r]
    require(len(stopped) == 4 and all(r['state']['done'] and r['stopped']['exit'] for r in stopped),
            'Stop/resume incomplete')
    require(len(killed) == 6 and all(r['final_checkpoint']['done'] and
            r['final_sha256'] == r['expected_sha256'] for r in killed)
            and {r['point'] for r in killed if r['tamper_refused']} ==
            {'StreamChunkReady', 'StreamHoleSynced'}, 'Interruption coverage')
    for size in (96, 1024):
        floors = [r for r in checks if r.get('size') == size]
        require([r['build'] for r in floors] == ['p24', 'trial'] and
                len({(r['floor'], r['refused'], r['accepted'], r['released']) for r in floors}) == 1,
                'Different planning floor or release')
    require({(r['writer'], r['reader']) for r in checks if 'reader' in r and
             r['before']['streamChunks'] > 1 and r['after']['done']} ==
            {('trial', 'p24'), ('p24', 'trial')}, 'Missing journal compatibility test')
    return dict(hashes=hashes, comparisons=results)


if __name__ == '__main__':
    print(json.dumps(audit(Path(sys.argv[1])), indent=2))
