from pathlib import Path
import random,sys,tempfile,subprocess,secrets,hashlib,json
sys.path.insert(0,'lab/ntfs')
from encrypted_archives import generate, SAFE_PROFILES
exe=Path('target/p15/before.exe').resolve()
results=[]
with tempfile.TemporaryDirectory(dir='target/p15') as root:
    root=Path(root).resolve()
    inp=root/'in'
    inp.mkdir()
    (inp/'first.bin').write_bytes(random.Random(15).randbytes(140000))
    (inp/'last.bin').write_bytes(random.Random(16).randbytes(250000))
    pw=secrets.token_hex(16)
    wrong=secrets.token_hex(16)
    (root/'right').write_text(pw)
    (root/'wrong').write_text(wrong)
    for name,fmt,flags,split in SAFE_PROFILES:
        if split:continue
        src,=generate(root/name,inp,name,fmt,flags,False,pw)
        for case in ['wrong','damaged']:
            data=bytearray(src.read_bytes())
            if case=='damaged':
                data[len(data)//2]^=1
                src.write_bytes(data)
            for action in ('verify','safe','max-space'):
                job=root/f'{name}-{case}-{action}'
                job.mkdir()
                cmd=[exe,'verify' if action=='verify' else 'extract',src,'--password-file',root/('wrong' if case=='wrong' else 'right')]
                if action!='verify':cmd.extend(['-o','out','--journal','j','--mode',action])
                if action=='max-space':cmd+=['--yes']
                proc=subprocess.run(cmd,cwd=job,capture_output=True,timeout=35)
                msg=proc.stderr.decode('utf8','replace').split('ArcSafe: ')[-1].strip().replace(str(root),'<work>')
                assert proc.returncode and not (job/'out').exists() and data==src.read_bytes()
                assert all(s not in msg for s in [pw,wrong,str(root),str(Path.cwd())])
                print(name,case,action,proc.returncode,msg,flush=True)
                results.append([name,case,action,proc.returncode,msg,(job/'j').exists()])
with Path('target/p15/baseline-replay.json').open('x') as report:
    json.dump(results,report,indent=2)
