use super::{Active, Language, Mode};
use crate::{appearance, bytes, can_extract, locale, max_space_confirmation, metric, paths};
use anyhow::{Context, Result, ensure};
use arcsafe_core::QueueSummary;
use eframe::egui;
use std::io::Write;

// Lives only on the child that sent this review, never on the persisted Job.
pub(super) struct Approval {
    plan: Box<QueueSummary>,
    refreshed: bool,
    checked: bool,
}

impl Approval {
    pub(super) fn new(plan: Box<QueueSummary>, refreshed: bool) -> Self {
        Self {
            plan,
            refreshed,
            checked: false,
        }
    }

    fn send(self, mut control: impl Write) -> Result<()> {
        ensure!(
            can_extract(Mode::MaxSpace, false, self.checked),
            "Approval required"
        );
        writeln!(control, "approve {}", self.plan.token)?;
        control.flush()?;
        Ok(())
    }
}

impl Active {
    pub(super) fn show_review(&mut self, ui: &mut egui::Ui, lang: Language) -> Result<()> {
        let Some(review) = &mut self.review else {
            return Ok(());
        };
        let plan = &review.plan;
        ui.strong(lang.text("Awaiting approval", "بانتظار الموافقة"));
        if review.refreshed {
            ui.colored_label(
                ui.visuals().warn_fg_color,
                lang.text(
                    "The plan changed. Review it again.",
                    "تغيّرت الخطة. راجعها من جديد.",
                ),
            );
        }
        let path = |p: &std::path::Path| {
            locale::diagnostic(&paths::display_path(p).to_string_lossy()).into_owned()
        };
        metric(
            ui,
            lang.text("Archive parts", "أجزاء الأرشيف"),
            plan.parts.len(),
        );
        for part in &plan.parts {
            ui.label(path(part));
        }
        metric(ui, lang.text("Destination", "الوجهة"), path(&plan.output));
        metric(ui, lang.text("Journal", "السجل"), path(&plan.journal));
        if let Some(strategy) = plan.strategy {
            metric(
                ui,
                lang.text("Release method", "طريقة تحرير المساحة"),
                crate::space::strategy_name(lang, strategy),
            );
        }
        metric(
            ui,
            lang.text("Free space at check", "المتاح وقت الفحص"),
            bytes(plan.free),
        );
        if let Some(required) = plan.required {
            metric(
                ui,
                lang.text(
                    "Required free space (estimate)",
                    "المساحة الحرة المطلوبة تقديريًا",
                ),
                bytes(required),
            );
        }
        metric(ui, lang.text("Keep free", "الاحتياطي"), bytes(plan.reserve));
        let label = if let Some(done) = plan.completed {
            metric(
                ui,
                lang.text("Complete", "اكتملت"),
                format!("{done}/{}", plan.total),
            );
            lang.text("Resume extraction", "استأنف الاستخراج")
        } else {
            metric(ui, lang.text("Entries", "العناصر"), plan.total);
            lang.text("Extract", "استخراج")
        };
        max_space_confirmation(ui, lang, &mut review.checked, plan.parts.len() > 1);
        let (approve, cancel) = ui
            .horizontal_wrapped(|ui| {
                (
                    ui.add_enabled(review.checked, appearance::permanent(label))
                        .clicked(),
                    ui.button(lang.text("Cancel", "إلغاء")).clicked(),
                )
            })
            .inner;
        if cancel {
            self.pause();
        } else if approve {
            let review = self.review.take().context("Missing queue review")?;
            review.send(self.control.as_mut().context("Worker stopped")?)?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_checked_review_can_send_its_token() -> Result<()> {
        let plan = Box::new(QueueSummary {
            token: "this-review".into(),
            parts: vec!["sample.zip".into()],
            output: "out".into(),
            journal: "out.arcsafe-journal".into(),
            completed: None,
            total: 1,
            free: 100,
            required: Some(80),
            reserve: 0,
            strategy: None,
        });
        let mut pipe = Vec::new();
        let mut approval = Approval::new(plan.clone(), false);
        approval.checked = true;
        approval.send(&mut pipe)?;
        assert_eq!(pipe, b"approve this-review\n");
        pipe.clear();
        for refreshed in [true, false] {
            assert!(
                Approval::new(plan.clone(), refreshed)
                    .send(&mut pipe)
                    .is_err()
            );
            assert!(pipe.is_empty());
        }
        Ok(())
    }
}
