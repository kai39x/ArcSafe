use crate::{Language, bytes, locale};
use eframe::egui;
use std::{
    path::PathBuf,
    time::{Duration, Instant},
};

const SAMPLE_INTERVAL: Duration = Duration::from_millis(500);
const STALE_AFTER: Duration = Duration::from_secs(2);

#[derive(Default)]
pub(crate) struct WriteSpeed {
    baseline: Option<(Instant, u64)>,
    last_write: Option<Instant>,
    rate: Option<f64>,
    stable_intervals: u8,
}

impl WriteSpeed {
    pub(crate) fn record(&mut self, at: Instant, written: u64) {
        if self.last_write.is_none_or(|last| at - last >= STALE_AFTER) {
            *self = Self::default();
        }
        self.last_write = Some(at);
        // A resumed stream reports its already saved bytes in the first event.
        let (previous, base) = *self.baseline.get_or_insert((at, written));
        let elapsed = at - previous;
        if elapsed < SAMPLE_INTERVAL || written <= base {
            return;
        }
        let latest = (written - base) as f64 / elapsed.as_secs_f64();
        if let Some(rate) = self.rate
            && (0.75..=1.25).contains(&(latest / rate))
        {
            self.stable_intervals = self.stable_intervals.saturating_add(1);
            self.rate = Some(rate * 0.7 + latest * 0.3);
        } else {
            self.stable_intervals = 1;
            self.rate = Some(latest);
        }
        self.baseline = Some((at, written));
    }

    fn readings(&self, now: Instant, remaining: u64) -> Option<(u64, Option<Duration>)> {
        let last = self.last_write?;
        let rate = self.rate?;
        if now - last >= STALE_AFTER || remaining == 0 {
            return None;
        }
        let eta = (self.stable_intervals >= 3)
            .then(|| Duration::from_secs((remaining as f64 / rate).ceil() as u64));
        Some((rate as u64, eta))
    }

    pub(crate) fn show(&self, ui: &mut egui::Ui, lang: Language, remaining: u64) {
        let now = Instant::now();
        if let Some((rate, eta)) = self.readings(now, remaining) {
            if let Some(last) = self.last_write {
                ui.ctx().request_repaint_after(STALE_AFTER - (now - last));
            }
            crate::metric(
                ui,
                lang.text("Output write rate", "معدل كتابة المخرجات"),
                format!("{}/s", bytes(rate)),
            );
            if let Some(eta) = eta {
                crate::metric(
                    ui,
                    lang.text(
                        "Estimated time to finish writing this file",
                        "الوقت المقدّر لإكمال كتابة هذا الملف",
                    ),
                    duration(eta),
                );
            }
        }
    }
}

fn duration(value: Duration) -> String {
    let seconds = value.as_secs();
    format!(
        "{}:{:02}:{:02}",
        seconds / 3600,
        seconds / 60 % 60,
        seconds % 60
    )
}

pub(crate) struct WaitForSpace {
    pub directory: PathBuf,
    pub available: u64,
    pub required: Option<u64>,
}

impl WaitForSpace {
    pub(crate) fn show(&self, ui: &mut egui::Ui, lang: Language) {
        ui.label(locale::diagnostic(
            &crate::paths::display_path(&self.directory).to_string_lossy(),
        ));
        crate::metric(
            ui,
            lang.text("Latest free space", "آخر قياس للمساحة الحرة"),
            bytes(self.available),
        );
        if let Some(required) = self.required {
            crate::space::shortfall(ui, lang, self.available, required);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn eta_requires_stable_recent_writes_excluding_the_resume_checkpoint() {
        let start = Instant::now();
        let tick = |n: u64| start + Duration::from_millis(500 * n);
        let mut speed = WriteSpeed::default();
        speed.record(tick(0), 1_000_000);
        assert_eq!(speed.readings(tick(0), 15_000), None);
        speed.record(tick(1), 1_000_500);
        speed.record(tick(2), 1_001_000);
        assert_eq!(speed.readings(tick(2), 15_000), Some((1000, None)));
        speed.record(tick(3), 1_001_500);
        assert_eq!(
            speed.readings(tick(3), 15_000),
            Some((1000, Some(Duration::from_secs(15))))
        );
        speed.record(tick(4), 1_003_000);
        assert_eq!(speed.readings(tick(4), 15_000), Some((3000, None)));
        assert_eq!(speed.readings(tick(4), 0), None);
        assert_eq!(speed.readings(tick(8), 15_000), None);
        speed.record(tick(10), 1_004_500);
        assert_eq!(speed.readings(tick(10), 15_000), None);
    }
}
