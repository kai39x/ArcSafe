from pathlib import Path
import sys, shutil,tempfile,json,subprocess
sys.path.insert(0,'lab/ntfs')
from adaptive import hash_file,execute,status
cli=Path('target/p14/before.exe').resolve()
base=Path('target/p14/fixtures')
report={}
for profile in base.glob("rar*"):
    parts=sorted(profile.iterdir(),key=lambda p:(p.name!='sample.rar',p.name))
    row=report[profile.name]={}
    for mode in ("safe","max-space"):
        for distributed in (False,True):
            with tempfile.TemporaryDirectory(dir="target/p14") as tmp:
                root=Path(tmp).resolve()
                paths=[]
                for i,p in enumerate(parts):
                    parent=root/('other folder' if distributed and i%2 else 'archive')
                    parent.mkdir(exist_ok=True)
                    paths.append(Path(shutil.copyfile(p,parent/p.name)))
                cmd=[paths[1],"-o",root/"out","--journal",root/"j"]
                if distributed:
                    for p in paths:
                        if p!=paths[1]: cmd+=["--rar-part",p]
                if mode=="max-space":cmd+=['--mode',mode,'--rar-split']
                def run(*args):
                    return subprocess.run([cli,*args],capture_output=True,encoding='utf8',timeout=30)
                plan=run("plan",*cmd)
                assert "Accepted:" in plan.stdout,plan
                ex=run("extract",*cmd,*(["--yes"] if mode!="safe" else []))
                assert ex.returncode==0,ex
                assert {p.name:hash_file(p) for p in (root/'out').iterdir()}=={p.name:hash_file(p) for p in (base/'input').iterdir()}
                if mode=="safe":assert list(map(hash_file,paths))==list(map(hash_file,parts))
                else:assert not any(p.exists() for p in paths[1:])
                row[mode+('-explicit' if distributed else '-auto-discovery')]='PASS'
    if profile.name.startswith("rar5"):
        with tempfile.TemporaryDirectory(dir="target/p14") as tmp:
            root=Path(tmp).resolve()
            copies=Path(shutil.copytree(profile,root/"archive"))
            j=root/"job"
            args=[copies/parts[0].name,'-o',root/'out','--journal',j,'--mode','max-space','--rar-split']
            log,killed=execute([cli,'extract',*args,'--yes','--checkpoint-stdio'],lambda ch,line:line.startswith('CHECKPOINT ') and line.endswith(' BeforeTruncate'))
            assert killed
            duplicate=Path(shutil.copyfile(copies/parts[1].name,copies/'sample.part02.rar'))
            fresh=run("plan",args[0],'-o',root/'other','--mode','max-space','--rar-split')
            before={p.name:hash_file(p) for p in copies.iterdir()}
            jr=hash_file(j)
            stop=status(cli,j)
            resume=run("resume",j,"--yes")
            row['duplicate_after_BeforeTruncate']=dict(fresh_code=fresh.returncode,fresh_reason=(fresh.stderr+fresh.stdout).splitlines()[-1],before=before,checkpoint=stop,journal_at_stop=jr,resume_exit=resume.returncode,after={p.name:hash_file(p) for p in copies.iterdir()},journal_after=hash_file(j))
    print(profile.name,row.keys(),flush=True)
out=json.dumps(dict(binary=hash_file(cli),cases=report),indent=2)
assert 'Users' not in out
with open('docs/arcsafe-progress/evidence/P14/baseline.json','x') as f:f.write(out+'\n')
