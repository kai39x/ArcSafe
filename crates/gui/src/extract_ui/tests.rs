use crate::{App, Language, Mode, Request, appearance, report_ui};
use arcsafe_core::{Event, ExtractionOptions, PackFormat, PackRequest, RefusalKind, SpaceSample};
use eframe::egui;
use egui::{Context, Pos2, RawInput, Rect, Shape, vec2};
use std::{
    fs,
    path::Path,
    sync::{Arc, atomic::AtomicU8},
    time::{Duration, Instant},
};

fn fixture(root: &Path, mode: Mode, payload: &[u8]) -> anyhow::Result<Request> {
    let data = root.join("data.bin");
    fs::write(&data, payload)?;
    let request = Request {
        archive: root.join("test.zip"),
        output: root.join("output"),
        journal: Some(root.join("journal")),
        mode,
    };
    arcsafe_core::pack(
        &PackRequest {
            sources: vec![data],
            output: request.archive.clone(),
            format: PackFormat::Zip,
            level: 0,
            part_bytes: None,
        },
        None,
        |_| {},
    )?;
    Ok(request)
}

fn render(ctx: &Context, lang: Language, draw: impl FnOnce(&mut egui::Ui)) -> Vec<(String, Rect)> {
    let screen = Rect::from_min_size(Pos2::ZERO, vec2(242.0, 900.0));
    let mut draw = Some(draw);
    ctx.run(
        RawInput {
            screen_rect: Some(screen),
            ..Default::default()
        },
        |ctx| {
            egui::CentralPanel::default().show(ctx, |ui| {
                ui.with_layout(egui::Layout::top_down(lang.align()), draw.take().unwrap());
            });
        },
    )
    .shapes
    .into_iter()
    .filter_map(|shape| match shape.shape {
        Shape::Text(text) => Some((
            text.galley.job.text.clone(),
            text.galley.rect.translate(text.pos.to_vec2()),
        )),
        _ => None,
    })
    .collect()
}

#[test]
fn decision_shows_fitting_and_refused_plans_at_narrow_width_in_all_languages() -> anyhow::Result<()>
{
    let root = tempfile::tempdir()?;
    let request = fixture(root.path(), Mode::Safe, b"generated payload")?;
    let fits = arcsafe_core::plan(&request)?;
    let mut moved = request.clone();
    moved.output = root.path().join("another-destination");
    let reserve = fs2::available_space(root.path())? + 64 * 1024 * 1024;
    let shortage = arcsafe_core::plan_with_options(
        &moved,
        ExtractionOptions {
            extra_reserve_bytes: reserve,
            ..Default::default()
        },
    )?;
    assert!(fits.can_start());
    assert!(!shortage.can_start());
    assert!(matches!(
        shortage.refusal_kind,
        Some(RefusalKind::OutputSpace { .. })
    ));
    assert!(
        shortage
            .simulation
            .as_ref()
            .is_some_and(|s| s.shortfall_bytes > 0)
    );
    assert!(!fits.speed_preference_available);

    for lang in Language::ALL {
        let ctx = Context::default();
        let _logo = appearance::setup(&ctx, Default::default());
        let ready = render(&ctx, lang, |ui| report_ui(ui, lang, &fits, Some("R:")));
        let changed = render(&ctx, lang, |ui| report_ui(ui, lang, &shortage, Some("C:")));
        let heading = lang.text("Preflight", "نتيجة الفحص");
        let (_, title) = ready
            .iter()
            .find(|(s, _)| s == &heading)
            .expect("decision title");
        if lang.arabic() {
            assert!(title.right() > 220.0);
        } else {
            assert!(title.left() < 20.0);
        }
        for (text, rect) in ready.iter().chain(&changed) {
            assert!(
                rect.left() >= 0.0 && rect.right() <= 242.0,
                "{lang:?}: {text} {rect:?}"
            );
        }
        assert!(ready.iter().any(|(s, _)| s == "R:"));
        assert!(changed.iter().any(|(s, _)| s == "C:"));
        assert!(!changed.iter().any(|(s, _)| s == "R:"));
        for (en, ar) in [
            (
                "Required free space (estimate)",
                "المساحة الحرة المطلوبة (تقدير)",
            ),
            ("Lowest projected free space", "أقل مساحة حرة متوقعة"),
            (
                "The original archive stays intact.",
                "يبقى الأرشيف الأصلي سليمًا.",
            ),
        ] {
            let label = lang.text(en, ar);
            assert!(ready.iter().any(|(s, _)| s == &label), "{lang:?}: {label}");
            if matches!(lang, Language::Spanish | Language::French) {
                assert_ne!(label, en);
            }
        }
        let additional = lang.text("Additional space needed", "المساحة الإضافية اللازمة");
        assert!(!ready.iter().any(|(s, _)| s == &additional));
        assert!(changed.iter().any(|(s, _)| s == &additional));
    }
    assert!(!fits.output.exists() && !shortage.output.exists());
    Ok(())
}

#[test]
fn unsupported_platform_offers_safe_and_keeps_the_archive() -> anyhow::Result<()> {
    let root = tempfile::tempdir()?;
    let request = fixture(root.path(), Mode::MaxSpace, b"generated payload")?;
    let plan = arcsafe_core::plan(&request)?;
    // Exercise the actual macOS decision there, and its UI on other hosts.
    #[cfg(not(target_os = "macos"))]
    let plan = {
        let mut simulated = plan;
        simulated.refusal_kind = Some(RefusalKind::UnsupportedPlatform);
        simulated.refusal = Some("Max-Space is disabled on this platform".into());
        simulated
    };
    assert_eq!(plan.refusal_kind, Some(RefusalKind::UnsupportedPlatform));
    assert!(!plan.can_start());
    for lang in Language::ALL {
        let ctx = Context::default();
        let _logo = appearance::setup(&ctx, Default::default());
        let rows = render(&ctx, lang, |ui| report_ui(ui, lang, &plan, None));
        for label in [
            lang.text(
                "Max-Space is disabled on this platform or build.",
                "وضع Max-Space معطّل في هذه النسخة أو على هذا النظام.",
            ),
            lang.text(
                "The original archive stays intact.",
                "يبقى الأرشيف الأصلي سليمًا.",
            ),
            lang.text("Choose Safe and check again.", "اختر وضع Safe وأعد الفحص."),
        ] {
            assert!(rows.iter().any(|(s, _)| s == &label), "{lang:?}: {label}");
        }
    }
    Ok(())
}

#[test]
fn progress_hides_eta_while_waiting_verifying_or_paused_and_resamples_on_resume() {
    let ctx = Context::default();
    let lang = Language::English;
    let mut app = App {
        control: Some(Arc::new(AtomicU8::new(0))),
        ..App::default()
    };
    let start = Instant::now() - Duration::from_secs(6);
    let file = || Event::File {
        path: "data.bin".into(),
        bytes: 50_000,
        index: 1,
        total: 1,
    };
    let labels = |app: &mut App| render(&ctx, lang, |ui| app.progress(ui));
    let eta = "Estimated time to finish writing this file";
    let contains = |rows: &[(String, Rect)], label: &str| rows.iter().any(|(s, _)| s == label);
    let feed = |app: &mut App, at: Instant| {
        app.extraction_event(file(), at);
        for i in 0..4 {
            app.extraction_event(Event::Written(500), at + Duration::from_millis(500 * i));
        }
    };
    feed(&mut app, start + Duration::from_secs(4));
    assert!(contains(&labels(&mut app), eta));
    app.control
        .as_ref()
        .unwrap()
        .store(1, std::sync::atomic::Ordering::Relaxed);
    assert!(!contains(&labels(&mut app), eta));
    app.control
        .as_ref()
        .unwrap()
        .store(0, std::sync::atomic::Ordering::Relaxed);

    let now = Instant::now();
    app.extraction_event(
        Event::WaitingForSpace {
            directory: "output".into(),
            available: 53,
            required: Some(100),
        },
        now,
    );
    let waiting = labels(&mut app);
    assert!(contains(&waiting, "Waiting for disk space…"));
    assert!(contains(&waiting, "47 B"));
    assert!(!contains(&waiting, eta));
    app.extraction_event(Event::SpaceAvailable, now);
    let rechecking = labels(&mut app);
    assert!(contains(&rechecking, "Validating the source and journal…"));
    assert!(!contains(&rechecking, eta));
    assert!(!contains(&rechecking, "47 B"));
    app.extraction_event(file(), now);
    app.extraction_event(Event::Written(500), now);
    assert!(!contains(&labels(&mut app), eta));
    app.extraction_event(Event::Verifying, now);
    let verifying = labels(&mut app);
    assert!(contains(&verifying, "Verifying checksums…"));
    assert!(!contains(&verifying, "Output write rate"));
    assert!(!contains(&verifying, eta));
}

#[test]
fn actual_space_samples_have_distinct_labels_from_the_estimate() {
    let ctx = Context::default();
    for lang in Language::ALL {
        let rows = render(&ctx, lang, |ui| {
            crate::space::observed(
                ui,
                lang,
                Some(arcsafe_core::SpaceEstimate {
                    available_bytes: 100,
                    peak_required_bytes: Some(55),
                    expected_logical_release: None,
                    expected_allocated_release: None,
                    largest_seven_block: None,
                    adaptive: None,
                    budget: None,
                }),
                Some(SpaceSample {
                    available_bytes: 70,
                    observed_peak_extra_bytes: 35,
                }),
            );
        });
        let estimate = lang.text(
            "Required free space (estimate)",
            "المساحة الحرة المطلوبة (تقدير)",
        );
        let observed = lang.text(
            "Observed peak drop in free space (this attempt)",
            "أكبر انخفاض مرصود في المساحة الحرة (هذه المحاولة)",
        );
        for label in [estimate.as_ref(), observed.as_ref(), "55 B", "35 B", "70 B"] {
            assert!(rows.iter().any(|(s, _)| s == label), "{lang:?}: {label}");
        }
    }
}

#[cfg(windows)]
#[test]
fn speed_preference_and_resume_require_explicit_consent_on_generated_ntfs_zip() -> anyhow::Result<()>
{
    let root = tempfile::tempdir()?;
    let data = vec![29; 48 * 1024 * 1024];
    let request = fixture(root.path(), Mode::MaxSpace, &data)?;
    let original = fs::read(&request.archive)?;
    let options = ExtractionOptions {
        auto_max_space: true,
        ..Default::default()
    };
    let default = arcsafe_core::plan_with_options(&request, options)?;
    assert!(default.speed_preference_available, "{:?}", default.refusal);
    let ctx = Context::default();
    let mut app = App {
        archive: request.archive.display().to_string(),
        output: request.output.display().to_string(),
        journal: request.journal.as_ref().unwrap().display().to_string(),
        mode: crate::ExtractionMode::MaxSpace,
        preflight: Some(Box::new(default)),
        checked: true,
        ..App::default()
    };
    let finish_worker = |app: &mut App| {
        let deadline = Instant::now() + Duration::from_secs(15);
        while app.messages.is_some() && Instant::now() < deadline {
            app.receive(&ctx);
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(app.messages.is_none(), "worker timed out");
    };
    app.preflight_with_preference(&ctx, false, true);
    finish_worker(&mut app);
    let fast = app
        .preflight
        .as_deref()
        .expect("reviewed Max-Space plan")
        .clone();
    assert_eq!(
        fast.release_recommendation,
        Some(arcsafe_core::ReleaseRecommendation::LessCheckpointWork)
    );
    assert!(fast.can_start());
    assert!(!app.checked);
    let renders_consent = |app: &mut App| {
        [Language::Arabic, Language::English].into_iter().all(|lang| {
            app.language = lang;
            let confirm = lang.text(
                "I agree to free disk space during extraction and permanently delete the archive and any remaining parts after verification",
                "أوافق على تحرير مساحة القرص أثناء الاستخراج، وحذف الأرشيف وأي أجزاء متبقية نهائيًا\nبعد التحقق من الملفات المستخرجة",
            );
            let labels = render(&ctx, lang, |ui| app.confirmation(ui, &ctx));
            !app.checked && labels.iter().any(|(s, _)| s == &confirm)
        })
    };
    assert!(renders_consent(&mut app));
    app.start(&ctx, false);
    assert!(app.messages.is_none());
    assert!(!request.output.exists() && !fast.journal.exists());
    assert_eq!(fs::read(&request.archive)?, original);

    // Stop the generated archive just after its first recorded release.
    let error = arcsafe_core::extract_checked(&request, &fast, true, None, |event| {
        anyhow::ensure!(
            !matches!(event, Event::Released { .. }),
            "P10 test interruption"
        );
        Ok(())
    })
    .unwrap_err();
    assert!(format!("{error:#}").contains("P10 test interruption"));
    let checkpoint = fs::read(&fast.journal)?;
    let remaining = fs::read(&request.archive)?;
    assert_ne!(remaining, original);

    app.reset_report();
    app.recovery = Some(arcsafe_core::journal_status(&fast.journal)?);
    assert!(renders_consent(&mut app));
    app.start(&ctx, true);
    assert!(app.messages.is_none());
    assert_eq!(fs::read(&fast.journal)?, checkpoint);
    assert_eq!(fs::read(&request.archive)?, remaining);
    app.checked = true;
    app.start(&ctx, true);
    assert!(!app.checked);
    finish_worker(&mut app);
    assert!(app.completed_output.is_some(), "{}", app.status);
    assert_eq!(fs::read(request.output.join("data.bin"))?, data);
    assert!(!request.archive.exists());
    Ok(())
}

#[test]
fn progress_burst_keeps_the_terminal_result_in_both_languages() {
    use crate::{JobFailure, Message};

    let ctx = Context::default();
    let _logo = appearance::setup(&ctx, crate::Theme::Obsidian);
    for lang in [Language::Arabic, Language::English] {
        for success in [true, false] {
            let (tx, rx) = std::sync::mpsc::channel();
            let mut app = App {
                language: lang,
                messages: Some(rx),
                ..App::default()
            };
            let at = Instant::now();
            let send = |message| assert!(tx.send(message).is_ok());
            send(Message::Progress(
                Event::File {
                    path: "ملف.bin".into(),
                    index: 1,
                    total: 1,
                    bytes: 2048,
                },
                at,
            ));
            for _ in 0..2048 {
                send(Message::Progress(Event::Written(1), at));
            }
            let detail = "Source checksum mismatch";
            let expected = if success {
                send(Message::Progress(Event::Published("ملف.bin".into()), at));
                send(Message::Progress(Event::Finished, at));
                send(Message::Stopped(Ok("output".into())));
                "Extraction complete"
            } else {
                send(Message::Stopped(Err(JobFailure {
                    detail: detail.into(),
                    kind: None,
                })));
                detail
            };
            drop(tx);
            app.receive(&ctx);
            assert!(app.messages.is_none());
            assert_eq!(app.status, expected);
            assert_eq!(app.completed_output.is_some(), success);
            assert_eq!(app.bytes, (2048, 2048));
            assert_eq!(app.files, (usize::from(success), 1));
            let rows = render(&ctx, lang, |ui| app.progress(ui));
            assert!(rows.iter().any(|(s, _)| *s == lang.status(expected)));
            let open = lang.text("Open output folder", "افتح مجلد الإخراج");
            assert_eq!(rows.iter().any(|(s, _)| *s == open), success);
        }
    }
}
