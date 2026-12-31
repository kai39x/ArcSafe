"""Build a separate, instrumented Windows GUI from this checkout."""
from pathlib import Path
import shutil
import subprocess
import sys

base = Path("target/p29")
name = sys.argv[1]
assert name in ("before", "after")
root = base / name
root.mkdir()
for file in ("Cargo.toml", "Cargo.lock", "install.ps1"):
    shutil.copy(file, root)
shutil.copytree("crates", root / "crates")
gui = root / "crates/gui"
src = gui / "src"
if name == "before":
    base_sha = "fc846dc2c7c9630df4630339076571f0911b78a2"
    # Use only on the P29 checkout. Restore the three product files in the copy.
    for unit in ("locale.rs", "main.rs", "space.rs"):
        (src / unit).write_bytes(subprocess.check_output(
            ["git", "show", f"{base_sha}:crates/gui/src/{unit}"]))
shutil.copy(Path(__file__).with_name("p29_native.rs"), src / "trial.rs")


def edit(file, old, new):
    path = src / file
    text = path.read_text(encoding="utf-8")
    if text.count(old) != 1:
        raise RuntimeError((file, old))
    path.write_text(text.replace(old, new), encoding="utf-8")


binary = "p29-" + name
edit("../Cargo.toml", '[package]\nname = "arcsafe-gui"', '[package]\nname = "' + binary + '"')
edit("../../../Cargo.lock", 'name = "arcsafe-gui"', 'name = "' + binary + '"')
edit("../Cargo.toml", '[[bin]]\nname = "arcsafe-gui"', '[[bin]]\nname = "' + binary + '"')
edit("../build.rs", "arg-bin=arcsafe-gui", "arg-bin=" + binary)
edit("main.rs", "mod appearance;", "mod trial;\nmod appearance;")
edit("main.rs", "struct App {", "struct App {\n    trial: trial::Trial,")
edit("main.rs", "let options = eframe::NativeOptions", """
    let dir = std::env::current_dir().unwrap();
    assert!(dir.file_name().unwrap().to_string_lossy().starts_with("p29-"));
    assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 0);
    let mut file = std::fs::File::create_new(dir.join("sample.zip")).unwrap();
    std::io::copy(&mut std::io::stdin(), &mut file).unwrap();
    drop(file);
    let options = eframe::NativeOptions""")
edit("main.rs", ".with_inner_size([1180.0, 790.0])",
     ".with_active(false).with_drag_and_drop(false).with_inner_size(if trial::flag(\"P29_SMALL\") { [560.0, 500.0] } else { [1180.0, 790.0] })")
edit("main.rs", "let recent_dir = recent::state_dir();", 'let recent_dir = Some(dir.join("state"));')
edit("main.rs", "Box::new(|cc|", "Box::new(move |cc|")
edit("main.rs", "app.load_recent(&cc.egui_ctx);", "")
edit("main.rs", "self.receive(ctx);", "let begin = Instant::now(); self.receive(ctx);")
edit("main.rs", "self.refresh_disk(ctx);", """self.refresh_disk(ctx);
        let mut trial = std::mem::take(&mut self.trial);
        trial.next(self, ctx, begin);
        self.trial = trial;""")
edit("main.rs", "self.extraction_event(event, at),",
     "{ trial::PROGRESS.fetch_add(1, Ordering::Relaxed); self.extraction_event(event, at) },")
edit("main.rs", '"تفاصيل الخطة"),\n        false,', '"تفاصيل الخطة"),\n        true,')
edit("main.rs", ".id_salt(view)", ".id_salt(view).stick_to_bottom(true)")
edit("space.rs", "let points = &simulation.points;", """let points = &simulation.points;
    crate::trial::POINTS.store(points.len(), std::sync::atomic::Ordering::Relaxed);""")
edit("queue.rs", "active.progress = Some((index, total));", """
                        crate::trial::PROGRESS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                        active.progress = Some((index, total));""")
edit("queue.rs", "impl Panel {", """impl Panel {
    pub fn bench_add(&mut self, source: PathBuf, max: bool) {
        assert!(self.jobs.is_empty());
        self.new_mode = if max { Mode::MaxSpace } else { Mode::Safe };
        self.add(vec![source], 0);
        assert_eq!(self.jobs.len(), 1);
        self.armed = true;
    }
    pub fn bench_complete(&self) -> bool {
        matches!(self.jobs[0].state, State::Complete)
    }
    pub fn bench_review(&self) -> bool {
        self.active.first().is_some_and(|a| a.review.is_some())
    }
    pub fn bench_approve(&mut self) {
        self.active[0].bench_send();
    }""")
edit("queue/approval.rs", "impl Active {", """impl Active {
    pub(super) fn bench_send(&mut self) {
        let mut review = self.review.take().unwrap();
        assert!(!review.checked && !review.refreshed);
        review.checked = true;
        review.send(self.control.as_mut().unwrap()).unwrap();
    }""")
for pattern, label in [("let mut review = inspect()?;", "review"),
                       ("let current = inspect()?;", "recheck"),
                       ("let report = arcsafe_core::plan_with_credentials(&req, options, None, &[], secret)?;", "plan")]:
    edit("queue/worker.rs", pattern,
         "let clock = std::time::Instant::now(); " + pattern +
         f' std::fs::write("{label}.us", clock.elapsed().as_micros().to_string())?;')

subprocess.run(["cargo", "+stable", "build", "--locked", "--offline", "--release",
                "--manifest-path", str(root / "Cargo.toml"), "--target-dir", "target",
                "-p", binary, "-p", "arcsafe-cli"], check=True)
for exe in (binary, "arcsafe"):
    shutil.copy(Path("target/release", exe + ".exe"), root)
