use crate::{bytes, locale::Language};
use arcsafe_core::{MaxSpaceReport, RefusalKind, SpaceEstimate};
use eframe::egui;

pub fn report(
    ui: &mut egui::Ui,
    lang: Language,
    estimate: Option<SpaceEstimate>,
    measured: Option<MaxSpaceReport>,
) {
    ui.label(egui::RichText::new(lang.text("Max-Space report", "تقرير مساحة Max-Space")).strong());
    if let Some(choice) = estimate.and_then(|value| value.adaptive) {
        ui.label(if choice.sparse_selected {
            lang.text(
                "Adaptive strategy: Hole Punching",
                "الآلية التلقائية: تحرير النطاقات الداخلية",
            )
        } else {
            lang.text(
                "Adaptive strategy: Truncation",
                "الآلية التلقائية: قص نهاية الأرشيف",
            )
        });
        amount(
            ui,
            lang,
            "Truncation estimate",
            "تقدير القص",
            choice.truncation_required,
        );
        amount(
            ui,
            lang,
            "Sparse streaming estimate",
            "تقدير البث وتحرير النطاقات",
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
            "حجم كتلة 7z الأعلى احتياجًا للمساحة بعد فك الضغط",
            Some(block.unpacked_bytes),
        );
        amount(
            ui,
            lang,
            "Free space needed before this block can release space (estimate)",
            "المساحة الحرة المقدّرة قبل أن تتمكن هذه الكتلة من تحرير مساحة",
            Some(block.required_bytes),
        );
    }
    amount(
        ui,
        lang,
        "Expected source allocation release",
        "المتوقع تحريره من تخصيص الأرشيف",
        estimate.and_then(|value| value.expected_allocated_release),
    );
    amount(
        ui,
        lang,
        "Expected logical bytes released",
        "البايتات المنطقية المتوقع تحريرها",
        estimate.and_then(|value| value.expected_logical_release),
    );
    amount(
        ui,
        lang,
        "Measured source allocation freed",
        "المحرر فعليًا من تخصيص الأرشيف",
        measured.and_then(|value| value.allocated_released_bytes),
    );
    if let Some(measured) = measured {
        amount(
            ui,
            lang,
            "Recorded logical bytes released",
            "البايتات المنطقية المحررة المسجلة",
            Some(measured.logical_released_bytes),
        );
    }
}

pub fn refusal(ui: &mut egui::Ui, lang: Language, kind: Option<RefusalKind>, details: &str) {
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
            "Windows Max-Space needs a supported unencrypted ZIP, ZIP64, 7z, RAR or plain TAR layout.",
            "يتطلب Max-Space على ويندوز بنية مدعومة من ZIP أو ZIP64 أو 7z أو RAR غير المشفّرة أو TAR عادي.",
        ),
        Some(UnsupportedCompression) => (
            "This ZIP compression method is unavailable for Max-Space on this platform.",
            "طريقة ضغط ZIP هذه غير متاحة لوضع Max-Space على هذه المنصة.",
        ),
        Some(UnsupportedFormat | UnsupportedLayout) => (
            "The archive layout could not be verified for safe truncation.",
            "تعذر التحقق من بنية الأرشيف للقص الآمن.",
        ),
        Some(UnsupportedPlatform) => (
            "Max-Space is disabled on this platform or build.",
            "وضع Max-Space معطّل في هذه النسخة أو على هذا النظام.",
        ),
        Some(Filesystem) => (
            "The storage does not have a qualified release protocol.",
            "لا توجد آلية تحرير مؤهلة لنظام الملفات هذا.",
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
            "يتطلب Max-Space ملفًا عاديًا.\nضغط نظام الملفات والملفات المتناثرة وتشفير EFS غير مدعومة.",
        ),
        Some(HardLinks) => (
            "The archive has more than one hard link.",
            "للأرشيف أكثر من رابط ثابت.",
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
            "The output folder already exists. Choose a new folder or resume the journal.",
            "مجلد الإخراج موجود. اختر مجلدًا جديدًا أو استأنف بالسجل.",
        ),
        Some(JournalExists) => (
            "The journal already exists. Resume it or choose a new journal and output.",
            "سجل الاستئناف موجود. استأنف به أو اختر سجلًا ووجهة جديدين.",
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
        lang.text("Max-Space refused", "رُفض تشغيل Max-Space"),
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
        amount(
            ui,
            lang,
            "Space shortfall",
            "المساحة الناقصة",
            Some(required.saturating_sub(available)),
        );
    }
    if !details.is_empty() {
        ui.collapsing(
            lang.text("Technical details", "التفاصيل الفنية"),
            |ui| {
                ui.label(crate::locale::diagnostic(details));
            },
        );
    }
}

fn amount(ui: &mut egui::Ui, lang: Language, en: &str, ar: &str, value: Option<u64>) {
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
