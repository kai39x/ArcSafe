"""Verify manually operated Stage 34 GUI salvage fixtures, without launching the CLI."""
import argparse
import hashlib
import json
from pathlib import Path

REPORT = '.arcsafe-salvage.json'


def sha(path):
    with path.open('rb') as stream:
        return hashlib.file_digest(stream, 'sha256').hexdigest()


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('evidence', type=Path)
    parser.add_argument('case')
    parser.add_argument('phase', choices=['scan', 'final'])
    args = parser.parse_args()
    manifest = json.loads((args.evidence / 'fixtures.json').read_text(encoding='utf8'))
    case = next(c for c in manifest['cases'] if c['case'] == args.case)
    source, output = Path(case['archive']), Path(case['output'])
    record_path = args.evidence / (args.case + '.json')
    source_sha256 = sha(source)
    assert source_sha256 == case['source_sha256_before']
    assert source.stat().st_size == case['source_bytes']
    if args.phase == 'scan':
        assert not output.exists(), 'GUI scan created an output before consent'
        record = {**case, 'source_sha256_after_scan': source_sha256,
                  'output_absent_before_consent': True, 'result': 'SCAN VERIFIED'}
    else:
        record = json.loads(record_path.read_text(encoding='utf8'))
        assert record['result'] == 'SCAN VERIFIED'
        report_file = output / REPORT
        report = json.loads(report_file.read_text(encoding='utf8'))
        assert report['error'] is None
        assert report['source_sha256'] == source_sha256
        assert Path(report['source']).samefile(source)
        assert Path(report['output']).samefile(output)
        assert report['inventory_complete'] == case['expected_inventory_complete']
        assert bool(report['inventory_warning']) == (not case['expected_inventory_complete'])
        rows = {row['path']: row for row in report['entries']}
        assert len(rows) == len(report['entries'])
        if 'expected_known_members' in case:
            assert set(rows) == set(case['expected_known_members'])
        else:
            assert len(rows) == 3
        if case['expected_failed_member'] is not None:
            failed = rows[case['expected_failed_member']]
            assert failed['state'] == case['expected_failed_state'], failed
            assert failed['reason'] and failed['blake3'] is None
        if 'expected_descriptor_warnings' in case:
            assert sorted(row['path'] for row in rows.values() if row.get('descriptor_warning')) == case['expected_descriptor_warnings']
        recovered = {n: sha(output / n) for n in case['expected_recovered_sha256']}
        assert recovered == case['expected_recovered_sha256']
        assert {p.name for p in output.iterdir()} == set(recovered) | {REPORT}
        for name in recovered:
            row = rows[name]
            assert row['state'] == 'recovered' and row['size'] == case['expected_recovered_sizes'][name]
            assert len(bytes.fromhex(row['blake3'])) == 32
        record.update(source_sha256_after_recovery=source_sha256, recovered_sha256=recovered,
                      report_sha256=sha(report_file), report=report, result='PASS')
    record_path.write_text(json.dumps(record, indent=2), encoding='utf8')
    print(args.case, record['result'], source_sha256)


if __name__ == '__main__':
    main()
