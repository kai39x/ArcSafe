"""Validate P22 pair order, inputs, verification counts and opt-in I/O profiles."""
import json
from pathlib import Path
from statistics import median
import sys


def require(condition, message):
    if not condition:
        raise ValueError(message)


def load(root, name):
    header, *rows = [json.loads(line) for line in (root / (name + '.jsonl')).read_text(
        encoding='utf8').splitlines()]
    return header, rows


def read(root, name, builds, cases, archives):
    header, rows = load(root, name)
    require(header['builds'] == builds and header['sample_seconds'] == 0.05
            and header['disk'] == dict(filesystem='NTFS', fixed=True), name)
    groups = {}
    for row in rows:
        case, count, reserve = row['case'], row['files'], row['reserve']
        key = case, count, reserve
        shape = case.startswith('deep'), count
        require(archives.setdefault(shape, row['archive']) == row['archive'], (name, key))
        cmd = ['extract', 'sample.zip', '-o', 'out', '--mode',
               'smart' if case == 'smart' else 'safe', '--journal', 'job.journal']
        if reserve:
            cmd.extend(['--keep-free', str(reserve), '--workers', '1'])
        if case.endswith('-old'):
            cmd.append('--skip-existing')
        require(row['cmd'] == cmd and row['returncode'] == 0 and row['seconds'] > 0
                and row['samples'] >= 2 and row['peakWorkingSetBytes'] > 0
                and row['verified'] == count + case.endswith('-old')
                and ('profile' in row) == (len(builds) == 1), (name, key, row['pair']))
        groups.setdefault(key, []).append(row)
    require(groups.keys() == cases, (name, 'coverage'))
    order = list(builds)
    sequence = [(i, k) for i in range(5 if len(builds) == 2 else 1)
                for k in (order[::-1] if i % 2 else order)]
    for key, group in groups.items():
        require([(r['pair'], r['build']) for r in group] == sequence, (name, key, 'order'))
    return groups


def compare(rows):
    pair = [[r for r in rows if r['build'] == key] for key in ('base', 'candidate')]
    times = [[r['seconds'] for r in group] for group in pair]
    before, after = map(median, times)
    wins = sum(a < b for a, b in zip(times[1], times[0]))
    peaks = [[median(r[field] for r in group) / 1024 for group in pair] for field in (
        'peakAdditionalJobBytes', 'peakVolumeUsedDeltaBytes', 'peakWorkingSetBytes')]
    return dict(seconds=[[median(t), min(t), max(t)] for t in times], wins=wins,
                reduction=100 * (1 - after / before), peaks_kib=peaks)


def main(root):
    archives = {}
    builds = load(root, 'pairs')[0]['builds']
    probe = load(root, 'base')[0]['builds']
    original = load(root, 'original')[0]['builds']['base']
    require(builds['base']['sha256'] == '0e12815fcf60415ec2f8fd2180d4f74e5ee537b822459a7d7cac3097d87482a6'
            and original['sha256'] == '9111a52f5cf4cfd22f9f5ca135aef7b63d250003636e4106e127c39978cc9d71'
            and len({v['sha256'] for v in [*builds.values(), original, probe['base']]}) == 4,
            'reference builds')
    targets = {('flat', 512, reserve) for reserve in [None, 256 << 20]}
    controls = {(case, 512, None) for case in ['deep', 'flat-old', 'deep-old', 'smart']}
    results = {}
    verified = 0
    timed = traces = 0
    for name, refs, cases in [('pairs', builds, targets), ('original', dict(builds, base=original),
                                                         targets), ('controls', builds, controls)]:
        groups = read(root, name, refs, cases, archives)
        for (case, _, reserve), group in groups.items():
            timed += len(group)
            verified += sum(r['verified'] for r in group)
            result = compare(group)
            results[f'{name}/{case}/{reserve or 0}'] = result
            if name == 'pairs':
                require(result['wins'] >= 4 and result['reduction'] >= 5, (name, case, reserve))
    profiles = {(case, n, None) for case in ['flat', 'deep', 'flat-old', 'deep-old']
                for n in [512, 4096]}
    for old, new, cases in [('base', 'candidate', profiles),
                            ('fixed-before', 'fixed-after', {('flat', 512, 256 << 20)})]:
        before = read(root, old, probe, cases, archives)
        after = read(root, new, {'base': builds['candidate']}, cases, archives)
        for key in cases:
            n = key[1]
            a, b = before[key][0], after[key][0]
            traces += 2
            verified += a['verified'] + b['verified']
            left, right = a['profile']['stages'], b['profile']['stages']
            for field in ['source_read', 'stage_write', 'stage_open', 'stage_sync', 'journal_sync',
                          'journal_write', 'space_check', 'verify_output', 'publish_move',
                          'create_directory', 'output_path', 'ensure_parents']:
                for metric in ['calls', 'bytes']:
                    require(left[field][metric] == right[field][metric], (key, field, metric))
            require(right['stage_sync']['calls'] == n and right['journal_sync']['calls'] == 2*n+2
                    and right['verify_output']['bytes'] == n*4096
                    and right['space_check']['calls'] >= n*2
                    and 'source_mutation' not in right and 'space_sample' not in right, key)
    expected = {'original': original, 'p21': builds['base'], 'p22': builds['candidate']}
    header, recovery = load(root, 'recovery')
    require(header['builds'] == expected, 'recovery builds')
    resumed = [r for r in recovery if r['check'] == 'resume']
    require([(r['writer'], r['reader']) for r in resumed] == [
        ('original', 'p22'), ('p21', 'p22'), ('p22', 'p21')], 'cross-version coverage')
    require(all(r['verified'] == 64 and r['refusal'] == 1 and 0 < r['interrupted']['completed'] < 64
                and not r['interrupted']['done'] for r in resumed), 'cross-version recovery')
    disk = [r for r in recovery if r['check'] == 'allocation']
    require(len(disk) == 6, 'allocation trials')
    for mode, reserve in [('safe', None), ('safe', 256 << 20), ('smart', None)]:
        group = [r for r in disk if (r['mode'], r['reserve']) == (mode, reserve)]
        require([r['build'] for r in group] == ['p21', 'p22'], 'disk builds')
        require(all(r['archive'] == archives[False, 512] and r['verified'] == r['samples'] == 512
                    and r['journal_max'] == max(v for _, v in r['changes']) for r in group), 'disk')
    header, queue = load(root, 'queue')
    require(all(header['builds'][k] == v for k, v in expected.items()), 'queue builds')
    require(len(queue) == 1 and queue[0]['archive'] == archives[False, 512]
            and [r['result'] for r in queue[0]['runs']] == ['Paused', 'Complete']
            and queue[0]['verified'] == 512, 'queue')
    header, space = load(root, 'headroom')
    require(header['builds'] == expected and [r['build'] for r in space] == ['p21', 'p22']
            and space[0]['trials'] == space[1]['trials']
            and [t['exit'] for t in space[0]['trials']] == [3, 0], 'reserve limits')
    pressure = json.loads((root / 'pressure.json').read_text(encoding='utf8'))
    require(pressure['available'] < pressure['reserve'] < pressure['required']
            and pressure['started_before_refusal'] == 1 and pressure['resumed_files'] == 2
            and pressure['source_unchanged'], 'live pressure')
    header, scale = load(root, 'scale')
    require(header == load(root, 'pairs')[0], 'scale builds')
    require([(r['case'], r['build']) for r in scale] == [
        (case, k) for case in ['flat', 'deep'] for k in ['base', 'candidate']], 'scale coverage')
    for r in scale:
        require(r['verified'] == r['files'] == 4096 and r['returncode'] == 0
                and r['archive'] == archives[r['case'] == 'deep', 4096]
                and r['reserve'] is None and 'profile' not in r
                and r['cmd'] == ['extract', 'sample.zip', '-o', 'out', '--mode', 'safe',
                                 '--journal', 'job.journal'], 'scale verification')
    print(json.dumps(dict(timed=timed, traces=traces, verified=verified, comparisons=results,
                          scale_files=sum(r['verified'] for r in scale)), indent=2))


if __name__ == '__main__':
    main(Path(sys.argv[1]))
