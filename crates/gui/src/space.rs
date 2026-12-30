pub(crate) mod volume;

use crate::{bytes, locale::Language};
use arcsafe_core::{MaxSpaceReport, RefusalKind, SpaceEstimate, SpacePhase, SpaceSimulation};
use eframe::egui;

pub fn summary(ui: &mut egui::Ui, lang: Language, plan: &arcsafe_core::Preflight) {
    amount(
        ui,
        lang,
        "Free space at check",
        "المتاح وقت الفحص",
        Some(plan.free_bytes),
    );
    amount(
        ui,
        lang,
        "Required free space (estimate)",
        "المساحة الحرة المطلوبة (تقدير)",
        plan.peak_extra_bytes,
    );
    ui.horizontal_wrapped(|ui| {
        ui.label(lang.text("Lowest projected free space", "أقل مساحة حرة متوقعة"));
        if let Some(simulation) = &plan.simulation {
            ui.strong(signed_bytes(simulation.lowest_free_bytes));
        } else {
            ui.weak(lang.text("Unavailable", "غير متاح"));
        }
    });
    ui.label(if plan.mode == arcsafe_core::Mode::Safe || !plan.can_start() {
        lang.text("The original archive stays intact.", "يبقى الأرشيف الأصلي سليمًا.")
    } else if cfg!(windows) {
        lang.text(
            "With your approval, archive data is released during extraction and the archive and its parts are deleted after verification.",
            "بموافقتك، تُحرّر بيانات الأرشيف أثناء الاستخراج، ويُحذف الأرشيف وأجزاؤه بعد التحقق.",
        )
    } else {
        lang.text(
            "With your approval, data is permanently removed from the original archive during extraction.",
            "بموافقتك، تُزال بيانات الأرشيف الأصلي نهائيًا أثناء الاستخراج.",
        )
    });
}

pub fn preference_action(lang: Language, prefer_speed: bool) -> std::borrow::Cow<'static, str> {
    if prefer_speed {
        lang.text("Prefer lower space use", "فضّل استخدام مساحة أقل")
    } else {
        lang.text("Prefer speed (experimental)", "فضّل السرعة (تجريبي)")
    }
}

pub fn preference(ui: &mut egui::Ui, lang: Language, plan: &arcsafe_core::Preflight) {
    use arcsafe_core::ReleaseRecommendation::*;
    if !plan.speed_preference_available {
        return;
    }
    let description = match plan.release_recommendation {
        Some(FewerSpaceChecks) => lang.text(
            "Speed preference selected streaming for fewer disk-space checks.",
            "اختار تفضيل السرعة التدفق لتقليل فحوص مساحة القرص.",
        ),
        Some(LessCheckpointWork) => lang.text(
            "Speed preference selected truncation for less checkpoint work.",
            "اختار تفضيل السرعة القص لتقليل عمليات نقاط الاستئناف.",
        ),
        _ => return,
    };
    ui.label(description);
    ui.weak(lang.text("Experimental, low confidence", "تجريبي، ثقة منخفضة"));
}

pub fn observed(
    ui: &mut egui::Ui,
    lang: Language,
    estimate: Option<SpaceEstimate>,
    sample: Option<arcsafe_core::SpaceSample>,
) {
    amount(
        ui,
        lang,
        "Required free space (estimate)",
        "المساحة الحرة المطلوبة (تقدير)",
        estimate.and_then(|estimate| estimate.peak_required_bytes),
    );
    if let Some(sample) = sample {
        amount(
            ui,
            lang,
            "Observed peak drop in free space (this attempt)",
            "أكبر انخفاض مرصود في المساحة الحرة (هذه المحاولة)",
            Some(sample.observed_peak_extra_bytes),
        );
        amount(
            ui,
            lang,
            "Latest free space",
            "آخر قياس للمساحة الحرة",
            Some(sample.available_bytes),
        );
    }
}

pub fn simulation(ui: &mut egui::Ui, lang: Language, simulation: Option<&SpaceSimulation>) {
    crate::appearance::disclosure(
        ui,
        lang,
        "space_simulator",
        lang.text("Space simulator", "محاكي المساحة"),
        simulation.is_some(),
        |ui| {
            let Some(simulation) = simulation else {
                ui.label(lang.text(
                    "Timeline unavailable. Review the preflight result.",
                    "المخطط غير متاح. راجع نتيجة الفحص المسبق.",
                ));
                return;
            };
            ui.weak(lang.text(
                "Estimated free space on the output volume.",
                "المساحة الحرة المقدّرة على وحدة الإخراج.",
            ));
            chart(ui, lang, simulation);
            balance(
                ui,
                lang,
                SpacePhase::Start,
                simulation.start_free_bytes.into(),
            );
            ui.horizontal_wrapped(|ui| {
                ui.label(lang.text("Lowest projected free space", "أقل مساحة حرة متوقعة"));
                projection(ui, simulation, simulation.lowest_free_bytes);
            });
            ui.horizontal_wrapped(|ui| {
                ui.label(phase_label(lang, SpacePhase::Finish));
                projection(ui, simulation, simulation.finish_free_bytes);
            });
            amount(
                ui,
                lang,
                "Planning floor",
                "الحد الأدنى في الخطة",
                Some(simulation.floor_bytes),
            );
            if simulation.shortfall_bytes > 0 {
                ui.colored_label(
                    ui.visuals().error_fg_color,
                    format!(
                        "{} {}",
                        lang.text("Output space shortfall", "المساحة الناقصة على وحدة الإخراج"),
                        bytes(simulation.shortfall_bytes),
                    ),
                );
            }
        },
    );
}

fn chart(ui: &mut egui::Ui, lang: Language, simulation: &SpaceSimulation) {
    let points = &simulation.points;
    let Some(end) = points.last() else { return };
    let low = simulation.lowest_free_bytes;
    let high = points
        .iter()
        .map(|point| point.free_bytes)
        .max()
        .unwrap_or(low);
    let span = (high - low).max(1) as f32;
    let (rect, response) = ui.allocate_exact_size(
        egui::vec2(ui.available_width(), 116.0),
        egui::Sense::hover(),
    );
    let plot = rect.shrink(8.0);
    let y = |free: i128| plot.bottom() - ((free - low) as f32 / span) * plot.height();
    let x = |step| {
        let offset = (step as f32 / end.step.max(1) as f32) * plot.width();
        if lang.arabic() {
            plot.right() - offset
        } else {
            plot.left() + offset
        }
    };
    let painter = ui.painter_at(rect);
    painter.rect_filled(rect, 5.0, ui.visuals().faint_bg_color);
    let floor = i128::from(simulation.floor_bytes);
    if (low..=high).contains(&floor) {
        painter.hline(
            plot.x_range(),
            y(floor),
            egui::Stroke::new(1.0_f32, ui.visuals().weak_text_color()),
        );
    }
    let line = egui::Stroke::new(2.0_f32, ui.visuals().hyperlink_color);
    for pair in points.windows(2) {
        let [from, to] = [pair[0], pair[1]];
        painter.line_segment(
            [
                egui::pos2(x(from.step), y(from.free_bytes)),
                egui::pos2(x(to.step), y(to.free_bytes)),
            ],
            line,
        );
    }
    if let Some(pointer) = response.hover_pos()
        && let Some(point) = points.iter().min_by(|a, b| {
            (x(a.step) - pointer.x)
                .abs()
                .total_cmp(&(x(b.step) - pointer.x).abs())
        })
    {
        let point_x = x(point.step);
        painter.vline(
            point_x,
            plot.y_range(),
            egui::Stroke::new(1.0_f32, ui.visuals().weak_text_color()),
        );
        painter.circle_filled(egui::pos2(point_x, y(point.free_bytes)), 4.0, line.color);
        response.on_hover_text(format!(
            "{} {} · {} · {}",
            lang.text("Step", "الخطوة"),
            point.step,
            phase_label(lang, point.phase),
            signed_bytes(point.free_bytes),
        ));
    }
}

fn phase_label(lang: Language, phase: SpacePhase) -> std::borrow::Cow<'static, str> {
    let ar = match phase {
        SpacePhase::Start => "قبل الاستخراج",
        SpacePhase::Journal => "المساحة المقدّرة للسجل",
        SpacePhase::Write => "بعد كتابة المخرجات",
        SpacePhase::Release => "بعد تحرير مساحة من المصدر",
        SpacePhase::Finish => "بعد الاستخراج",
    };
    lang.text(phase.label(), ar)
}

fn balance(ui: &mut egui::Ui, lang: Language, phase: SpacePhase, value: i128) {
    ui.horizontal_wrapped(|ui| {
        ui.label(phase_label(lang, phase));
        ui.strong(signed_bytes(value));
    });
}

fn projection(ui: &mut egui::Ui, simulation: &SpaceSimulation, free: i128) {
    ui.strong(signed_bytes(free))
        .on_hover_text(format!("{free} B"));
    let change = free - i128::from(simulation.start_free_bytes);
    if change != 0 {
        let sign = if change > 0 { "+" } else { "" };
        ui.weak(format!("({sign}{})", signed_bytes(change)));
    }
}

fn signed_bytes(value: i128) -> String {
    let absolute = value.unsigned_abs();
    let text = u64::try_from(absolute).map_or_else(|_| format!("{absolute} B"), bytes);
    if value < 0 {
        format!("−{text}")
    } else {
        text
    }
}

pub(super) fn strategy_name(lang: Language, strategy: arcsafe_core::ReleaseStrategy) -> String {
    use arcsafe_core::ReleaseStrategy::*;
    let arabic = match strategy {
        ReverseTruncation => "تقليص الأرشيف من نهايته",
        SplitVolumes => "تقليص الأجزاء وحذفها عند انتهاء الحاجة إليها",
        HolePunching => "تحرير مساحة داخل الأرشيف",
        MemberStreaming => "تحرير مساحة من الملف على دفعات",
        HybridMemberStreaming => "تحرير الدفعات والملفات المكتملة",
        SolidStreaming => "تحرير مساحة من كتل الضغط المتصل على دفعات",
        SplitRarStreaming => {
            "تحرير مساحة من أرشيف RAR على دفعات وحذف الأجزاء عند انتهاء الحاجة إليها"
        }
        CompressedTarGroups => "تحرير مساحة من مجموعات أرشيف TAR المضغوط",
        AuthenticatedZip => "تحرير مساحة من ملفات ZIP بعد التحقق من أصالتها",
    };
    let english = strategy.to_string();
    lang.text(&english, arabic).into_owned()
}

pub fn report(
    ui: &mut egui::Ui,
    lang: Language,
    estimate: Option<SpaceEstimate>,
    measured: Option<MaxSpaceReport>,
) {
    if let Some(budget) = estimate.and_then(|value| value.budget) {
        ui.label(strategy_name(lang, budget.strategy));
        for (en, ar, bytes) in [
            (
                "Disk space occupied by the archive at check",
                "مساحة القرص التي يشغلها الأرشيف وقت الفحص",
                budget.source_allocated_bytes,
            ),
            (
                "Expected output size",
                "حجم المخرجات المتوقع",
                Some(budget.output_logical_bytes),
            ),
            (
                "Disk space needed for conventional extraction",
                "مساحة القرص اللازمة للاستخراج التقليدي",
                Some(budget.conventional_output_allocation),
            ),
            (
                "Largest write that must complete in one step",
                "أكبر دفعة يجب كتابتها في خطوة واحدة",
                Some(budget.largest_write_unit),
            ),
            (
                "Estimated journal space",
                "المساحة المقدّرة للسجل",
                Some(budget.journal_bytes),
            ),
        ] {
            amount(ui, lang, en, ar, bytes);
        }
        if let Some((initial, released)) = budget
            .source_allocated_bytes
            .zip(measured.and_then(|value| value.allocated_released_bytes))
        {
            amount(
                ui,
                lang,
                "Disk space still occupied by the archive",
                "المساحة التي لا يزال الأرشيف يشغلها على القرص",
                Some(initial.saturating_sub(released)),
            );
        }
    }
    if let Some(choice) = estimate.and_then(|value| value.adaptive) {
        ui.label(if choice.sparse_selected {
            lang.text(
                "Automatic strategy: Free space within the archive",
                "الطريقة المختارة تلقائيًا: تحرير مساحة داخل الأرشيف",
            )
        } else {
            lang.text(
                "Automatic strategy: Truncate the archive",
                "الطريقة المختارة تلقائيًا: تقليص الأرشيف من نهايته",
            )
        });
        amount(
            ui,
            lang,
            "Truncation estimate",
            "تقدير المساحة المطلوبة عند تقليص الأرشيف",
            choice.truncation_required,
        );
        amount(
            ui,
            lang,
            "Sparse streaming estimate",
            "تقدير المساحة المطلوبة عند تحريرها داخل الأرشيف على دفعات",
            choice.sparse_required,
        );
    }
    amount(
        ui,
        lang,
        "Available at preflight",
        "المتاح وقت الفحص",
        estimate.map(|value| value.available_bytes),
    );
    amount(
        ui,
        lang,
        "Peak extra space required (estimate)",
        "ذروة المساحة الإضافية المطلوبة (تقدير)",
        estimate.and_then(|value| value.peak_required_bytes),
    );
    if let Some(block) = estimate.and_then(|value| value.largest_seven_block) {
        amount(
            ui,
            lang,
            "Unpacked size of the 7z block that needs the most space",
            "حجم كتلة 7z التي تتطلب أكبر مساحة بعد فك ضغطها",
            Some(block.unpacked_bytes),
        );
        amount(
            ui,
            lang,
            "Free space needed before this block can release space (estimate)",
            "المساحة الحرة اللازمة لمعالجة هذه الكتلة قبل تحرير مساحة (تقدير)",
            Some(block.required_bytes),
        );
    }
    amount(
        ui,
        lang,
        "Estimated disk space recovered from the archive",
        "مساحة القرص المتوقع تحريرها من الأرشيف",
        estimate.and_then(|value| value.expected_allocated_release),
    );
    amount(
        ui,
        lang,
        "Estimated amount of archive data released",
        "حجم بيانات الأرشيف المتوقع إزالتها",
        estimate.and_then(|value| value.expected_logical_release),
    );
    amount(
        ui,
        lang,
        "Disk space recovered from the archive",
        "مساحة القرص التي حُررت فعليًا من الأرشيف",
        measured.and_then(|value| value.allocated_released_bytes),
    );
    if let Some(measured) = measured {
        amount(
            ui,
            lang,
            "Amount of archive data released",
            "حجم بيانات الأرشيف التي أُزيلت وفقًا للسجل",
            Some(measured.logical_released_bytes),
        );
    }
}

pub fn refusal(
    ui: &mut egui::Ui,
    lang: Language,
    kind: Option<RefusalKind>,
    details: &str,
    mode: arcsafe_core::Mode,
) {
    use RefusalKind::*;
    let (en, ar) = match kind {
        Some(SplitArchive) => (
            "Max-Space is unavailable for this split archive. Select Safe to keep every part.",
            "Max-Space غير متاح لهذا الأرشيف المقسّم.\nاختر Safe للاحتفاظ بكل الأجزاء.",
        ),
        Some(EncryptedArchive) => (
            "Max-Space needs an unencrypted archive.",
            "يتطلب Max-Space أرشيفًا غير مشفّر.",
        ),
        Some(UnsupportedFormat) if cfg!(windows) => (
            "On Windows, Max-Space requires a supported layout for unencrypted ZIP, ZIP64, 7z, RAR or plain TAR archives.",
            "يتطلب Max-Space على ويندوز بنية مدعومة لأرشيف ZIP أو ZIP64 أو 7z أو RAR غير مشفر، أو لأرشيف TAR غير مضغوط.",
        ),
        Some(UnsupportedCompression) => (
            "This ZIP compression method is unavailable for Max-Space on this platform.",
            "طريقة ضغط ZIP هذه غير متاحة لوضع Max-Space على هذه المنصة.",
        ),
        Some(UnsupportedFormat | UnsupportedLayout) => (
            "The archive layout could not be verified for safe truncation.",
            "تعذر التحقق من إمكانية تقليص الأرشيف بأمان.",
        ),
        Some(UnsupportedPlatform) => (
            "Max-Space is disabled on this platform or build.",
            "وضع Max-Space معطّل في هذه النسخة أو على هذا النظام.",
        ),
        Some(Filesystem) => (
            "This filesystem does not support the space recovery methods ArcSafe needs.",
            "لا يدعم نظام الملفات هذا طرق تحرير المساحة التي يتطلبها ArcSafe.",
        ),
        Some(FileSizeLimit) => (
            "A file exceeds the filesystem's maximum file size.",
            "يتجاوز أحد الملفات الحد الأقصى للحجم في نظام الملفات.",
        ),
        Some(ReadOnlySource) => (
            "Max-Space needs write access to the archive.",
            "يتطلب Max-Space صلاحية الكتابة على الأرشيف.",
        ),
        Some(SourceAttributes) => (
            "Max-Space needs an ordinary file without filesystem compression, sparseness, or EFS.",
            "يتطلب Max-Space ملفًا عاديًا. لا يدعم الملفات المتناثرة أو المضغوطة بنظام الملفات أو المشفرة باستخدام EFS.",
        ),
        Some(HardLinks) => (
            "The archive has more than one hard link.",
            "للأرشيف أكثر من رابط صلب.",
        ),
        Some(SameVolume) => (
            "The archive, output and journal must share one volume.",
            "ضع الأرشيف والإخراج وسجل الاستئناف على وحدة تخزين واحدة.",
        ),
        Some(SourcePath) => (
            "ArcSafe could not verify the archive path or file identity.",
            "تعذر التحقق من مسار الأرشيف أو هوية الملف.",
        ),
        Some(UnsafeEntries) => (
            "The archive contains unsafe or conflicting paths.",
            "يحتوي الأرشيف على مسارات غير آمنة أو متعارضة.",
        ),
        Some(OutputExists) => (
            "The output folder already exists. Choose a new folder or resume using the journal.",
            "مجلد الإخراج موجود بالفعل. اختر مجلدًا جديدًا أو استأنف الاستخراج باستخدام السجل.",
        ),
        Some(JournalExists) => (
            "The journal already exists. Use it to resume, or choose a new journal and output folder.",
            "سجل الاستئناف موجود بالفعل. استخدمه للاستئناف أو اختر سجلًا جديدًا ومجلد إخراج جديدًا.",
        ),
        Some(OutputSpace { .. }) => (
            "Insufficient free space on the output volume.",
            "المساحة المتاحة على وحدة الإخراج غير كافية.",
        ),
        Some(JournalSpace { .. }) => (
            "Insufficient free space for the journal.",
            "المساحة المتاحة لسجل الاستئناف غير كافية.",
        ),
        None => (
            "Check the archive, paths and permissions.",
            "راجع الأرشيف والمسارات والصلاحيات.",
        ),
    };
    ui.colored_label(
        ui.visuals().error_fg_color,
        if mode == arcsafe_core::Mode::MaxSpace {
            lang.text(
                "Max-Space cannot continue",
                "تعذر المتابعة في وضع Max-Space",
            )
        } else {
            lang.text("Preflight check failed", "تعذر بدء الاستخراج بعد الفحص")
        },
    );
    ui.label(lang.text(en, ar));
    if let Some(
        OutputSpace {
            available,
            required,
        }
        | JournalSpace {
            available,
            required,
        },
    ) = kind
    {
        shortfall(ui, lang, available, required);
        ui.label(if matches!(kind, Some(JournalSpace { .. })) {
            lang.text(
                "Free space on the journal volume or choose a different journal location.",
                "حرّر مساحة على وحدة السجل أو اختر موقعًا آخر للسجل.",
            )
        } else if mode == arcsafe_core::Mode::MaxSpace {
            lang.text(
                "Free space on the destination volume and check again.",
                "حرّر مساحة على وحدة الوجهة وأعد الفحص.",
            )
        } else {
            lang.text(
                "Free space on the destination volume or choose a different destination.",
                "حرّر مساحة على وحدة الوجهة أو اختر وجهة أخرى.",
            )
        });
    }
    crate::locale::technical_details(ui, lang, details);
}

pub(crate) fn shortfall(ui: &mut egui::Ui, lang: Language, available: u64, required: u64) {
    if required > available {
        amount(
            ui,
            lang,
            "Additional space needed",
            "المساحة الإضافية اللازمة",
            Some(required - available),
        );
    }
}

fn amount(ui: &mut egui::Ui, lang: Language, en: &str, ar: &'static str, value: Option<u64>) {
    ui.horizontal_wrapped(|ui| {
        ui.label(lang.text(en, ar));
        if let Some(value) = value {
            ui.label(egui::RichText::new(bytes(value)).monospace().strong())
                .on_hover_text(format!("{value} B"));
        } else {
            ui.label(egui::RichText::new(lang.text("Unavailable", "غير متاح")).weak());
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use arcsafe_core::SpacePoint;

    #[test]
    #[ignore = "requires a generated two-member Stored ZIP on a disposable NTFS volume"]
    fn simulator_renders_low_space_fixture() -> anyhow::Result<()> {
        use arcsafe_core::{Mode, Request, plan};
        use std::path::PathBuf;

        let archive = PathBuf::from(std::env::var("ARCSAFE_SIMULATOR_TEST_ZIP")?);
        let output = archive.with_extension("gui-render-test");
        for mode in [Mode::Safe, Mode::MaxSpace] {
            let report = plan(&Request {
                archive: archive.clone(),
                output: output.clone(),
                journal: None,
                mode,
            })?;
            let simulation = report.simulation.as_ref().expect("space timeline");
            let context = egui::Context::default();
            let _logo = crate::appearance::setup(&context, crate::settings::Theme::Obsidian);
            let rendered = context.run(egui::RawInput::default(), |ctx| {
                egui::CentralPanel::default().show(ctx, |ui| {
                    super::simulation(ui, Language::English, report.simulation.as_ref());
                });
            });
            let chart_color = context.style().visuals.hyperlink_color;
            let rises = rendered.shapes.iter().filter(|shape| {
                matches!(&shape.shape, egui::Shape::LineSegment { points, stroke }
                    if stroke.color == chart_color && points[0].x < points[1].x && points[0].y > points[1].y)
            }).count();
            let shortage = format!(
                "Output space shortfall {}",
                bytes(simulation.shortfall_bytes)
            );
            let shortfall_visible = rendered.shapes.iter().any(|shape| {
                matches!(&shape.shape, egui::Shape::Text(text) if text.galley.job.text == shortage)
            });
            match mode {
                Mode::Safe => {
                    assert!(simulation.shortfall_bytes > 0 && shortfall_visible);
                    assert_eq!(rises, 0);
                }
                Mode::MaxSpace => {
                    assert_eq!(simulation.shortfall_bytes, 0);
                    assert!(!shortfall_visible);
                    assert_eq!(rises, 2);
                }
            }
            println!(
                "{mode}: free_bytes={}, shortfall_bytes={}, label_rendered={shortfall_visible}, upward_segments={rises}",
                simulation.start_free_bytes, simulation.shortfall_bytes
            );
            assert!(!report.output.exists() && !report.journal.exists());
        }
        Ok(())
    }

    #[test]
    fn simulator_draws_the_timeline_in_both_languages() {
        let simulation = SpaceSimulation {
            start_free_bytes: 30,
            lowest_free_bytes: 5,
            finish_free_bytes: 18,
            floor_bytes: 8,
            shortfall_bytes: 3,
            points: vec![
                SpacePoint {
                    step: 0,
                    phase: SpacePhase::Start,
                    free_bytes: 30,
                },
                SpacePoint {
                    step: 1,
                    phase: SpacePhase::Write,
                    free_bytes: 5,
                },
                SpacePoint {
                    step: 2,
                    phase: SpacePhase::Release,
                    free_bytes: 18,
                },
                SpacePoint {
                    step: 3,
                    phase: SpacePhase::Finish,
                    free_bytes: 18,
                },
            ],
        };

        for language in [Language::English, Language::Arabic] {
            let context = egui::Context::default();
            let _logo = crate::appearance::setup(&context, crate::settings::Theme::Obsidian);
            let rendered = context.run(egui::RawInput::default(), |ctx| {
                egui::CentralPanel::default().show(ctx, |ui| {
                    super::simulation(ui, language, Some(&simulation));
                });
            });
            let chart_color = context.style().visuals.hyperlink_color;
            let segments: Vec<_> = rendered
                .shapes
                .iter()
                .filter_map(|shape| match &shape.shape {
                    egui::Shape::LineSegment { points, stroke } if stroke.color == chart_color => {
                        Some(points)
                    }
                    _ => None,
                })
                .collect();
            assert_eq!(segments.len(), 3);
            assert!(
                segments
                    .iter()
                    .all(|[from, to]| (from.x > to.x) == language.arabic())
            );
        }
    }
}
