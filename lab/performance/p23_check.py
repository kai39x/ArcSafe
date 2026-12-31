"""Audit the detailed P23 run against the ZIP and the saved CLI plans, from the repo root."""

import hashlib
import json
from pathlib import Path
import re
import zipfile


def main():
    if not __debug__:
        raise RuntimeError('Run without -O: checks require assertions')
    root = Path('target/p23')
    evidence = Path('docs/arcsafe-progress/evidence/P23')
    summary = json.loads((evidence / 'model.json').read_bytes())
    detail = json.loads((root / 'detail.json').read_bytes())
    sample = root / 'sample.zip'
    assert not (root / 'out').exists() and not (root / 'job.journal').exists()
    assert hashlib.sha256(sample.read_bytes()).hexdigest() == detail['source_sha256']
    assert detail['actual_releases'] == 0
    with zipfile.ZipFile(sample) as archive:
        assert archive.testzip() is None
        entries = archive.infolist()[::-1]
    assert len(entries) == 512
    plans = (evidence / 'plan.txt').read_text(encoding='utf-8')
    ceilings = re.findall(r'Estimated peak additional bytes: (\d+)', plans)
    checked = 0
    for row in detail['space']:
        width = row['width']
        assert row['ceiling'] == int(ceilings[bool(row['reserve'])])
        assert not row['fits_after_loss'] and row['fits_at_ceiling'] == (width == 1)
        for name in ('trace', 'single_tail_trace'):
            high = writes = releases = 0
            for step in row.pop(name):
                writes += step['event'] == 'stage_and_verify'
                releases += step['event'] == 'individual_plan_credit'
                assert 0 <= releases <= writes <= 512
                # Six blocks per file and one new directory per 64 names.
                allocation = (writes * 6 + (writes + 63) // 64) * 4096
                assert step['staged'] + step['published'] == allocation
                remain = entries[releases - 1].header_offset if releases else sample.stat().st_size
                credit = 2158592 - (remain + 4095) // 4096 * 4096
                assert step['prior_credit'] == credit
                need = 8388608 + row['reserve'] + 794624 + allocation - credit
                high = max(high, need)
                assert step['need'] == need and step['running_peak'] == high
                checked += 1
            assert writes == releases == 512
            assert high == row['ceiling'] + ((width - 1) * 4096 if name == 'trace' else 0)
    for row in detail['recovery']:
        states = row.pop('states')
        assert len(states) == row['cases']
        for state in states:
            assert state['source_bytes'] == sample.stat().st_size
            assert set(state['finals']).isdisjoint(state['stages'])
            if state['recorded_publications']:
                assert len(state['finals']) == row['width']
        for label in ('staged', 'published'):
            for phase in ('before_write', 'mid_write', 'after_write', 'before_sync', 'after_sync'):
                assert row['by_point'][label + '_' + phase] > 0
    assert detail == summary
    print('PASS', checked, 'space points')
    for key in ('cases', 'torn', 'interrupted_again', 'refused'):
        print(key, sum(len(r[key]) if key == 'refused' else r[key] for r in detail['recovery']))


if __name__ == '__main__':
    main()
