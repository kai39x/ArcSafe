"""Check the recorded P30 lab results. No extraction or writes."""
import json
from pathlib import Path
import re
import sys
from collections import Counter

from p30_recovery import SAFE, POINTS


def audit(root):
    def read(name):
        return (root / name).read_text(encoding='utf8')

    def report(name):
        return json.loads(read(name + '.json'))

    def sequence(name):
        header, *rows = map(json.loads, read(name + '.jsonl').splitlines())
        assert header['cli']['sha256'] == cli and header['old']['sha256'] == old
        return rows

    hashes = {name: digest for digest, name in (line.split() for line in read('frozen.txt').splitlines())}
    cli = hashes['arcsafe.exe']
    legacy = report('legacy-final')
    old = legacy['oldBinarySha256']
    assert old != cli == legacy['newBinarySha256']
    assert legacy['finished']['done'] and legacy['interrupted']['completed'] == 1
    queue = report('queue')
    assert queue['worker_sha256'] == hashes['arcsafe-gui.exe'] and queue['older_sha256'] == old
    assert len(queue['cases']) == 16 and all(x['result'] == 'PASS' for x in queue['cases'].values())

    matrix = sequence('matrix')
    assert len(matrix) == len(SAFE) * 2 + len(POINTS)
    for mode, points in [('safe', SAFE), ('smart', SAFE), ('max-space', POINTS)]:
        rows = [r for r in matrix if r.get('mode', r['test']) == mode]
        assert [(r['index'], r['point']) for r in rows] == list(enumerate(points))
        assert all(r['verified'] == 2 for r in rows)
        if mode != 'max-space':
            assert all(r['preserved'] for r in rows)
        else:
            assert [r['checked'] for r in rows] == [points[:i+1].count('Truncated')
                                                     for i in range(len(points))]
    negative = sequence('negative')
    assert Counter(r['test'] for r in negative) == {
        'max-space': 3, 'selection': 3, 'journal': 3, 'legacy-safe': 1}
    assert {r['journal'] for r in negative if 'journal' in r} == {'tail', 'header', 'corrupt'}
    assert {r['refused_change'] for r in negative if 'refused_change' in r} == {'source', 'output'}
    assert all(r['preserved'] for r in negative if r['test'] == 'selection')
    smart, = sequence('smart')
    assert smart['verified'] == 8 and smart['consent_checks'] == 2
    between, pressure = sequence('reserve')
    assert between['available'] < between['reserve'] and between['exit'] == 3
    assert pressure['stop']['written'] == 131072 and pressure['stop']['exit'] == 3
    assert between['verified'] == pressure['verified'] == 2

    rar, encrypted = report('rar'), report('encrypted')
    assert rar['cli'] == encrypted['cli'] == cli and rar['older'] == encrypted['older'] == old
    assert len(rar['profiles']) == 4
    for profile in rar['profiles'].values():
        assert len(profile['valid']) == 4 and len(profile['recovery']) == 9
        for r in profile['recovery']:
            assert r['final']['status']['done'] and r['final']['outputs'] == profile['reference']
            assert all(r[k]['unchanged'] for k in ('no_consent', 'missing', 'changed_bytes',
                                                   'identical_replacement'))
    protected = [r for rows in encrypted['profiles'].values() for r in rows]
    assert len(protected) == 117 and sum(bool(r['point']) for r in protected) == 21
    for r in protected:
        if 'final' in r:
            assert r['final']['done'] and r['published'] == encrypted['expected']
        else:
            assert r['refused'] and not r['published']

    counts = {}
    for name, count in [('streaming-final', 11), ('sparse', 18), ('solid', 20),
                        ('adaptive', 5), ('extended_release-final', 162)]:
        data = report(name)
        cases = data['cases']
        assert data['cli_sha256'] == cli and len(cases) == count
        assert all((r.get('final_checkpoint') or r.get('final_status'))['done'] for r in cases)
        if name == 'streaming-final':
            assert all(r['final_sha256'] == r['expected_sha256'] for r in cases + [data['budget_test']])
            assert any(r['tamper_refused'] for r in cases)
        if name == 'solid':
            assert all(r['expected_hashes'] == r['final_hashes'] for r in cases)
        if name == 'extended_release-final':
            assert all(r['retained_prefix_verified'] for r in cases)
            assert sum('corrupt_refusal' in r for r in cases) == 3
        counts[name] = count
    extended = report('extended-final')
    assert len(extended) == 19 and sum(bool(r.get('malformed_refused')) for r in extended) == 8
    results = re.findall(r'test result: ok\. (\d+) passed; (\d+) failed; (\d+) ignored;', read('workspace.txt'))
    totals = [sum(map(int, values)) for values in zip(*results)]
    assert totals == [172, 0, 3]
    checks = dict(line.split() for line in read('checks.txt').splitlines())
    assert {'fmt', 'clippy', 'workspace', 'release', 'smoke', 'queue', 'matrix', 'negative',
            'smart', 'reserve', 'legacy-final', 'rar', 'encrypted', 'extended-final', *counts} <= checks.keys()
    assert set(checks.values()) == {'0'}
    return dict(builds=hashes, workspace=dict(zip(['passed', 'failed', 'ignored'], totals)),
                zip_matrix=len(matrix), encrypted_cases=len(protected), queue=len(queue['cases']),
                rar_recoveries=sum(len(p['recovery']) for p in rar['profiles'].values()),
                extended_safe=len(extended), **counts)


if __name__ == '__main__':
    if not __debug__:
        raise RuntimeError('Run with assertions enabled')
    print(json.dumps(audit(Path(sys.argv[1])), indent=2))
