// Included only in the isolated native measurement build, never in the product.
use super::*;
use std::{env, fs, sync::atomic::AtomicUsize};

pub static PROGRESS: AtomicUsize = AtomicUsize::new(0);
pub static POINTS: AtomicUsize = AtomicUsize::new(0);

pub fn flag(key: &str) -> bool {
    env::var(key).as_deref() == Ok("1")
}

#[derive(Default)]
pub struct Trial {
    stage: &'static str,
    since: Option<Instant>,
    timings: Vec<(&'static str, u128)>,
    frames: Vec<(&'static str, u128, usize, u128)>,
    last: Option<Instant>,
    remaining: usize,
    approvals: usize,
    max: bool,
    queue: bool,
    review_only: bool,
}

impl Trial {
    fn enter(&mut self, stage: &'static str) {
        let now = Instant::now();
        if let Some(start) = self.since {
            self.timings.push((self.stage, (now - start).as_micros()));
        }
        self.stage = stage;
        self.since = Some(now);
    }

    fn execute(&mut self, app: &mut App, ctx: &egui::Context) {
        let source = env::current_dir().unwrap().join("sample.zip");
        assert_eq!(Path::new(&app.archive), source);
        assert_eq!(app.output, default_output(&source));
        assert!(!app.checked);
        if self.max {
            app.start(ctx, false);
            assert!(app.control.is_none() && app.preflight.is_some());
            app.checked = true;
            self.approvals += 1;
        }
        fs::write("started", []).unwrap();
        self.enter("execute");
        app.start(ctx, false);
        assert!(app.control.is_some());
    }

    pub fn next(&mut self, app: &mut App, ctx: &egui::Context, start: Instant) {
        let elapsed = start.elapsed().as_micros();
        let gap = self
            .last
            .replace(start)
            .map_or(0, |t| (start - t).as_micros());
        self.frames.push((
            self.stage,
            elapsed,
            PROGRESS.swap(0, Ordering::Relaxed),
            gap,
        ));
        let source = env::current_dir().unwrap().join("sample.zip");
        match self.stage {
            "" => {
                app.language = if flag("P29_AR") {
                    Language::Arabic
                } else {
                    Language::English
                };
                self.max = flag("P29_MAX");
                self.queue = flag("P29_QUEUE");
                self.review_only = flag("P29_REVIEW");
                self.enter("warm");
                self.remaining = 6;
            }
            "warm" if self.remaining > 0 => self.remaining -= 1,
            "warm" if self.queue => {
                self.enter("add");
                app.view = View::Queue;
                app.queue.bench_add(source, self.max);
                fs::write("started", []).unwrap();
                self.enter("dispatch");
            }
            "warm" => {
                self.enter("select");
                app.handle_drop(vec![source]);
                app.mode = if self.max {
                    ExtractionMode::MaxSpace
                } else {
                    ExtractionMode::Safe
                };
                if self.max {
                    self.enter("review");
                    app.preflight(ctx, false);
                } else {
                    self.enter("preview");
                    app.preview(ctx);
                }
            }
            "preview" if app.messages.is_none() => {
                assert!(app.tree.is_some(), "{}", app.status);
                self.enter("review");
                app.preflight(ctx, false);
            }
            "review" if app.messages.is_none() => {
                assert!(
                    app.preflight.as_ref().is_some_and(|p| p.can_start()),
                    "{}",
                    app.status
                );
                if self.review_only {
                    self.enter("redraw");
                    self.remaining = 70;
                } else {
                    self.execute(app, ctx);
                }
            }
            "redraw" if self.remaining > 0 => self.remaining -= 1,
            "redraw" => {
                assert!(POINTS.load(Ordering::Relaxed) > 0);
                app.checked = true;
                app.reset_report();
                app.reset_progress();
                assert!(!app.checked);
                app.output = env::current_dir()
                    .unwrap()
                    .join("changed")
                    .display()
                    .to_string();
                self.enter("destination");
                app.preflight(ctx, false);
            }
            "destination" if app.messages.is_none() => {
                let p = app.preflight.as_ref().unwrap();
                assert_eq!(p.output.file_name().unwrap(), "changed");
                assert!(p.can_start() && !app.checked);
                self.enter("done");
            }
            "dispatch" if app.queue.bench_review() => {
                assert!(self.max && self.approvals == 0);
                self.approvals += 1;
                self.enter("execute");
                app.queue.bench_approve();
            }
            "dispatch" | "execute" if self.queue && !app.queue.exclusive() => {
                assert!(app.queue.bench_complete());
                assert_eq!(self.approvals, usize::from(self.max));
                self.enter("done");
            }
            "execute" if !self.queue && app.messages.is_none() => {
                assert!(
                    app.completed_output.is_some() && app.cleanup_failure.is_none(),
                    "{}",
                    app.status
                );
                assert!(app.files.0 > 0 && app.files.0 == app.files.1);
                self.enter("done");
            }
            "done" => {
                let size = ctx.content_rect().size();
                let result = serde_json::json!({
                    "times": self.timings, "frames": self.frames, "files": app.files,
                    "size": [size.x, size.y], "approvals": self.approvals,
                    "chart_points": POINTS.load(Ordering::Relaxed)
                });
                fs::write("result.json", result.to_string()).unwrap();
                ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                self.stage = "closed";
            }
            _ => {}
        }
        if !matches!(self.stage, "execute" | "dispatch" | "closed") {
            ctx.request_repaint();
        }
    }
}
