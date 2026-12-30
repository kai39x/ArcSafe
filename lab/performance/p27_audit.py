"""Audit saved P27 JSONL files without running an extractor."""
import json
from pathlib import Path
import sys

from p26_audit import stats

HASHES = {
    'original': '9111a52f5cf4cfd22f9f5ca135aef7b63d250003636e4106e127c39978cc9d71',
    'p24': '67329ebb615af74ff0ed78abc7ac2918799aaae8ab32e42c0b34d47a91f5062a',
    'trial': '78da0dcf7212c2f03f579c6fce2b0fb3864adce12f31ed93e69246d9b9e08a69',
}
CASES = {'medium': 12, 'mixed': 13, 'seven': 5}
RESERVES = [None, 256 * 1024**2]


def audit(folder):
    if not __debug__:
        raise ValueError('Enable assertions')
    inputs, releases, commands, checks, results = {}, {}, {}, {}, {}
    profiles, times = [], []

    def load(name, builds, cases, widths, mode='safe', traced=False, pairs=5):
        lines = (folder / (name + '.jsonl')).read_text(encoding='utf-8').splitlines()
        header, *rows = map(json.loads, lines)
        assert header['sample'] == .05 and header['seed'] == 2202
        assert header['disk'] == {'filesystem': 'NTFS', 'fixed': True}
        assert list(header['builds']) == builds
        for key in builds:
            assert header['builds'][key]['sha256'] == HASHES[key]
        assert [r['case'] for r in rows if 'archive' in r] == list(cases)
        runs = []
        for r in rows:
            case = r['case']
            if 'archive' in r:
                assert inputs.setdefault(case, r) == r
                assert len(r['expected']) == CASES[case]
                continue
            runs.append(r)
            label = (mode, case, r['workers'], r['reserve'])
            assert r['mode'] == mode and r['returncode'] == 0 and r['verified'] == CASES[case]
            assert r['samples'] >= 1 and r['seconds'] > 0 and r['peakWorkingSetBytes'] > 0
            cmd = ['extract', 'blocks.7z' if case == 'seven' else 'sample.zip',
                   '-o', 'out', '--mode', mode, '--journal', 'job.journal']
            if mode == 'max-space':
                cmd.append('--yes')
            if r['reserve']:
                cmd.extend(['--keep-free', str(r['reserve'])])
            if r['workers']:
                cmd.extend(['--workers', str(r['workers'])])
            assert commands.setdefault(label, r['cmd']) == r['cmd'] == cmd
            assert ('profile' in r) == traced
            if mode == 'max-space':
                assert r['released'] > 0 and releases.setdefault(case, r['released']) == r['released']
            else:
                assert 'released' not in r
            if traced:
                p = r['profile']
                s, c, widths_seen = p['stages'], p['counters'], p['batch_widths']
                assert c['published_entries'] == CASES[case]
                assert max(map(int, widths_seen), default=1) <= min(
                    r['workers'], 2 if case == 'seven' else 4)
                assert sum(int(k)*v for k, v in widths_seen.items()) == c.get('parallel_buffered_entries', 0)
                assert not c.get('parallel_fallback_strict_zip_decode')
                if r['workers'] == 1:
                    assert not widths_seen and not c.get('parallel_buffered_entries')
                elif case == 'mixed' and r['workers'] == 4 and r['build'] == 'trial':
                    assert c['parallel_buffered_entries'] == 13
                elif case == 'seven':
                    assert widths_seen == {'2': 2}
                elif case == 'medium':
                    assert c['parallel_buffered_entries'] == 12
                assert c.get('parallel_peak_buffer_bytes', 0) <= (64 if case == 'seven' else 96)*1024**2
                size = sum(f['bytes'] for f in inputs[case]['expected'].values())
                assert s['stage_write']['bytes'] == s['verify_output']['bytes'] == size
                counts = {k: s.get(k, {}).get('calls', 0) for k in
                          ('stage_sync', 'journal_sync', 'directory_sync', 'publication')}
                assert checks.setdefault(label, counts) == counts
                profiles.append(dict(case=case, build=r['build'], workers=r['workers'],
                                     reserve=r['reserve'], batches=widths_seen, syncs=counts,
                                     read_bytes=s.get('source_read', {}).get('bytes', 0),
                                     buffered=c.get('parallel_buffered_entries', 0),
                                     peak_buffer=c.get('parallel_peak_buffer_bytes', 0),
                                     peak_ram=r['peakWorkingSetBytes'],
                                     spawn_ns=s.get('parallel_spawn', {}).get('elapsed_ns', 0),
                                     join_ns=s.get('parallel_join', {}).get('elapsed_ns', 0)))
        assert [(r['case'], r['reserve'], r['workers'], r['pair'], r['build']) for r in runs] == [
            (case, reserve, width, i, k) for case in cases for reserve in RESERVES for width in widths
            for i in range(1 if traced else pairs) for k in (reversed(builds) if i % 2 else builds)]
        if not traced:
            times.extend(runs)

    load('profile', ['p24'], CASES, [1, 2, 4], traced=True)
    load('trialprofile', ['trial'], CASES, [1, 2, 4], traced=True)
    load('pairs', ['p24', 'trial', 'original'], ['mixed'], [4])
    load('repeat', ['trial', 'p24'], ['mixed'], [4])
    load('confirm', ['p24', 'trial'], ['mixed'], [4], pairs=10)
    load('controls', ['p24', 'trial'], ['mixed'], [0, 1, 2])
    load('other', ['p24', 'trial'], ['medium', 'seven'], [0, 2, 4])
    load('maxspace', ['p24', 'trial'], ['mixed'], [4], 'max-space')
    for mode, case, width, reserve in commands:
        rows = [r for r in times if (r['mode'], r['case'], r['workers'], r['reserve'])
                == (mode, case, width, reserve)]
        if not rows:
            continue
        label = f'{mode}-{case}-{width or "default"}-{"256" if reserve else "none"}'
        results[label] = stats([r for r in rows if r['build'] != 'original'])
        if any(r['build'] == 'original' for r in rows):
            results[label]['first_five'] = stats(rows[:15])
            results[label]['second_five'] = stats(rows[15:25])
            results[label]['confirmation'] = stats(rows[25:])
    recovery = json.loads((folder / 'recovery.json').read_text(encoding='utf-8'))
    for key, build in [('before', 'p24'), ('after', 'trial')]:
        assert recovery['binaries'][key]['sha256'] == HASHES[build]
    attempts = recovery['recovery']['rows']
    assert [(r['writer'], r['point']) for r in attempts] == [
        ('after', 'BeforeTruncate'), ('after', 'Truncated'), ('before', 'Truncated')]
    assert all(r['verified_status']['done'] and not r['final_source']['bytes'] for r in attempts)
    assert len(times) == 290 and len(profiles) == 36
    return dict(timed=len(times), resumptions=len(attempts), profiles=profiles, results=results)


if __name__ == '__main__':
    print(json.dumps(audit(Path(sys.argv[1])), indent=2, allow_nan=False))
