import json
from pathlib import Path
import sys
import tempfile

sys.path.insert(0, str(Path('lab/performance').resolve()))
from p26_deflate import WORK, ROOT, check, fixture, file_record, commands, run, KEEP_FREE

check()
binary = ROOT / 'target/release/arcsafe.exe'
result = {'rebuilt': file_record(binary)}
with tempfile.TemporaryDirectory(dir=WORK) as temp:
    archive, expected = fixture(Path(temp), 'mixed')
    result.update(archive=file_record(archive), expected=expected)
    for mode in ('safe', 'max-space'):
        _, cmd = commands('arcsafe', mode, 'deflate', archive.name, KEEP_FREE)
        if mode == 'max-space':
            cmd.append('--stream=16')
        result[mode] = dict(cmd=cmd, **run(binary, archive, result['archive'], expected, mode, cmd, False))
print(json.dumps(result, indent=2))
