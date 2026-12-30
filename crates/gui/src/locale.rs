use std::{borrow::Cow, path::Path};
use unicode_bidi::{BidiClass, BidiInfo, Level, bidi_class};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Deserialize, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Language {
    #[default]
    English,
    Arabic,
    Spanish,
    French,
}

// Only translated literals enter this cache. File names, user input and
// diagnostics still go through the uncached shaping functions below.
fn arabic_label(label: &'static str) -> String {
    thread_local! {
        static LABELS: std::cell::RefCell<std::collections::HashMap<&'static str, String>> =
            std::cell::RefCell::default();
    }
    LABELS.with_borrow_mut(|labels| {
        labels
            .entry(label)
            .or_insert_with(|| {
                label
                    .lines()
                    .map(visual_arabic)
                    .collect::<Vec<_>>()
                    .join("\n")
            })
            .clone()
    })
}

impl Language {
    pub const ALL: [Self; 4] = [Self::English, Self::Arabic, Self::Spanish, Self::French];

    pub fn name(self) -> Cow<'static, str> {
        match self {
            Self::English => Cow::Borrowed("English"),
            Self::Arabic => self.text("", "العربية"),
            Self::Spanish => Cow::Borrowed("Español"),
            Self::French => Cow::Borrowed("Français"),
        }
    }

    pub fn arabic(self) -> bool {
        self == Self::Arabic
    }

    #[cfg(windows)]
    pub fn logical<'a>(self, en: &'a str, ar: &'a str) -> &'a str {
        if self.arabic() {
            ar
        } else {
            crate::translations::translate(self, en)
        }
    }

    pub fn text<'a>(self, en: &'a str, ar: &'static str) -> Cow<'a, str> {
        if self.arabic() {
            Cow::Owned(arabic_label(ar))
        } else {
            Cow::Borrowed(crate::translations::translate(self, en))
        }
    }

    pub fn status(self, message: &str) -> Cow<'_, str> {
        let arabic = match message {
            crate::explorer::INVALID_SELECTION => "اختر أرشيفًا واحدًا بمسار كامل من المستكشف.",
            "Reading archive metadata and checking free space…" => {
                "جارٍ فحص الأرشيف والمساحة المتاحة…"
            }
            "Reading archive contents…" => "جارٍ قراءة محتويات الأرشيف…",
            "Scanning archive…" => "جارٍ فحص الأرشيف…",
            "Recovering verified files…" => "جارٍ إنقاذ الملفات التي اجتازت التحقق…",
            "Preparing selection to drag…" => "جارٍ تجهيز الملفات المحددة للسحب…",
            "Selection copied." => "نُسخت الملفات المحددة.",
            "Drop the selection into an Explorer folder." => {
                "أفلت الملفات المحددة داخل مجلد في مستكشف ويندوز."
            }
            "Checking archive integrity…" => "جارٍ فحص سلامة الأرشيف…",
            "The ZIP requires a password" => "أدخل كلمة مرور الأرشيف لإكمال الفحص.",
            "The archive was readable, but independent checksums could not cover all payload data" => {
                "أمكن قراءة الأرشيف، لكن بصمات التحقق المتاحة لا تغطي جميع بياناته."
            }
            "Selection changed. Check archive and disk space again." => {
                "تغيّر التحديد. أعد فحص الأرشيف والمساحة."
            }
            "The archive changed since preview. Preview its contents again" => {
                "تغيّر الأرشيف منذ المعاينة. أعد فتح محتوياته."
            }
            "Checking journal…" => "جارٍ فحص سجل الاستئناف…",
            "Checking the checkpoint and cleaning staging…" => {
                "جارٍ فحص نقطة التوقف وتنظيف الملفات المؤقتة…"
            }
            "Validating the source and journal…" => "جارٍ التحقق من المصدر والسجل…",
            "Verifying checksums…" => "جارٍ التحقق من البصمات…",
            "Continuing after verification…" => "جارٍ المتابعة بعد التحقق…",
            "Verifying archive checksums…" => "جارٍ التحقق من بصمات الأرشيف…",
            "Verifying extracted files before deleting the archive…" => {
                "جارٍ التحقق من الملفات المستخرجة قبل حذف الأرشيف…"
            }
            "Source checksum mismatch" => "بصمة الأرشيف لا تطابق البصمة المتوقعة",
            "Extracting…" => "جارٍ الاستخراج…",
            "Waiting for disk space…" => "في انتظار توفر مساحة كافية على القرص…",
            crate::STOPPED_MESSAGE => "توقفت العملية بأمان. اضغط على «استئناف الاستخراج» للمتابعة.",
            "The journal does not match this recent extraction" => {
                "السجل لا يطابق عملية الاستخراج المحددة."
            }
            "The journal was replaced. Open it again before resuming" => {
                "استُبدل السجل. افتحه مجددًا قبل الاستئناف."
            }
            "The worker exited. Check the journal before continuing." => {
                "توقفت العملية. افحص السجل قبل المتابعة."
            }
            "Extraction complete" => "اكتمل الاستخراج",
            "Stopping at the next checkpoint…" => "سيتوقف الاستخراج عند نقطة الحفظ التالية…",
            other => return diagnostic(other),
        };
        self.text(message, arabic)
    }
}

pub fn preflight_warning(lang: Language, warning: &str) -> Cow<'_, str> {
    let (en, ar) = match warning {
        "Experimental ZIP AES: every member is authenticated before the first cut and again before publication. The password is required for resume." => {
            (
                "ZIP AES support is experimental. ArcSafe authenticates every item before removing archive data and again before saving the extracted files.\nYou need the password to resume.",
                "دعم ZIP AES تجريبي. يتحقق ArcSafe من أصالة كل عنصر قبل إزالة بيانات الأرشيف، ومرة أخرى قبل حفظ الملفات المستخرجة.\nتحتاج إلى كلمة المرور للاستئناف.",
            )
        }
        "TAR contains no payload checksum. ArcSafe compares against a BLAKE3 baseline from preflight; damage already present at preflight cannot be detected." => {
            (
                "TAR has no checksum for file data. ArcSafe compares against a BLAKE3 checksum calculated during the initial check.\nThis cannot detect damage that was already present.",
                "لا يحتوي TAR على بصمة تحقق لبيانات الملفات. يستخدم ArcSafe بصمة BLAKE3 يحسبها أثناء الفحص الأولي.\nلا يكشف هذا الإجراء التلف الذي كان موجودًا قبل الفحص.",
            )
        }
        "This container has no independently verified payload checksum. ArcSafe compares against a BLAKE3 baseline from preflight; damage already present at preflight may not be detected." => {
            (
                "This archive has no independently verified checksum for file data. ArcSafe compares against a BLAKE3 checksum calculated during the initial check.\nDamage that was already present may go undetected.",
                "لا توجد بصمة تحقق مستقلة لبيانات الملفات في هذا الأرشيف. يستخدم ArcSafe بصمة BLAKE3 يحسبها أثناء الفحص الأولي.\nقد يتعذر اكتشاف التلف الذي كان موجودًا قبل الفحص.",
            )
        }
        "Experimental compressed TAR release uses independently checksummed streams and complete TAR entry groups. A single stream needs all its output before release. Source EOF is preserved." => {
            (
                "Experimental compressed TAR extraction frees disk space after processing complete groups of entries. A single compression stream must finish before it can free space.\nThe archive file keeps its original length.",
                "يحرر وضع الاستخراج التجريبي لأرشيف TAR المضغوط مساحة القرص بعد معالجة مجموعات كاملة من عناصره.\nيجب إكمال فك ضغط كل تدفق قبل تحرير مساحته. يبقى طول ملف الأرشيف كما هو.",
            )
        }
        "7z streaming uses verified LZMA2 dictionary resets at member boundaries. Other blocks use whole-block release. Physical source lengths are preserved." => {
            (
                "7z can release space between files where the LZMA2 dictionary resets. Other blocks release space after the entire block is extracted.\nThe archive files keep their original lengths.",
                "يمكن تحرير مساحة بين ملفات 7z عند إعادة ضبط قاموس LZMA2. تتحرر مساحة الكتل الأخرى بعد استخراجها بالكامل.\nتبقى أطوال ملفات الأرشيف كما هي.",
            )
        }
        "Experimental single compressed file release uses independently checksummed compression units. A single unit needs its entire decoded output before release. Keep the verified staging file and journal for resume." => {
            (
                "Experimental extraction frees space after each compression unit is fully decoded and verified.\nKeep the verified temporary file and journal to resume.",
                "يحرر وضع الاستخراج التجريبي المساحة بعد فك كل وحدة ضغط بالكامل والتحقق منها.\nاحتفظ بالملف المؤقت الذي اجتاز التحقق وبسجل الاستئناف لتتمكن من المتابعة.",
            )
        }
        "Large split Stored RAR members release aligned source ranges after each verified staging checkpoint. Keep the staging file and journal for resume. Consumed volumes are deleted after the completed member is published." => {
            (
                "For large files stored without compression in split RAR archives, ArcSafe frees space at verified checkpoints.\nIt deletes consumed parts after saving the completed file. Keep the temporary file and the journal to resume.",
                "يحرر ArcSafe المساحة عند نقاط الحفظ التي اجتازت التحقق، للملفات الكبيرة المخزنة دون ضغط في أرشيف RAR مقسم.\nيحذف الأجزاء التي انتهت الحاجة إليها بعد حفظ الملف كاملًا. احتفظ بالملف المؤقت والسجل للاستئناف.",
            )
        }
        "Streaming preflight verified the payloads and indexed restartable checkpoints." => (
            "The check verified the archive data and identified points where extraction can resume.",
            "تحقق البرنامج من بيانات الأرشيف وحدد نقاط الحفظ التي يمكن الاستئناف منها.",
        ),
        "Streaming estimates credit conservative aligned release. Each batch checks actual available space before writing." => {
            (
                "The estimate uses a conservative amount of expected disk space recovery. ArcSafe checks the actual free space before writing each batch.",
                "يحتسب التقدير مقدارًا تحفظيًا للمساحة التي يمكن تحريرها. يتحقق ArcSafe من المساحة المتاحة فعليًا قبل كتابة كل دفعة.",
            )
        }
        "Sparse release preserves archive length and zeroes only aligned published payload ranges. Free-space budgeting does not credit future holes." => {
            (
                "ArcSafe frees disk space inside the archive after saving the corresponding extracted data. The archive file keeps its original length.\nThe estimate excludes space that could be freed later.",
                "يحرر ArcSafe مساحة داخل الأرشيف بعد حفظ البيانات المستخرجة المقابلة. يبقى طول ملف الأرشيف كما هو.\nلا يشمل التقدير أي مساحة قد تتحرر لاحقًا.",
            )
        }
        "The estimate gives no credit for released blocks on this filesystem or allocation layout." => {
            (
                "The estimate excludes potential space savings on this filesystem or archive allocation layout.",
                "لا يشمل التقدير أي مساحة يمكن تحريرها مع نظام الملفات هذا أو مع طريقة تخصيص مساحة الأرشيف الحالية.",
            )
        }
        other => return diagnostic(other),
    };
    lang.text(en, ar)
}

pub fn technical_details(ui: &mut eframe::egui::Ui, lang: Language, details: &str) {
    if !details.is_empty() {
        ui.collapsing(
            lang.text("Technical details", "التفاصيل الفنية"),
            |ui| {
                ui.label(diagnostic(details));
            },
        );
    }
}

pub fn error(ui: &mut eframe::egui::Ui, lang: Language, en: &str, ar: &'static str, details: &str) {
    ui.colored_label(ui.visuals().error_fg_color, lang.text(en, ar));
    technical_details(ui, lang, details);
}

pub fn file_name(path: &Path) -> Cow<'_, str> {
    let label = path
        .file_name()
        .unwrap_or(path.as_os_str())
        .to_string_lossy();
    match label {
        Cow::Borrowed(label) => archive_name(label),
        Cow::Owned(label) => Cow::Owned(archive_name(&label).into_owned()),
    }
}

pub fn archive_name(label: &str) -> Cow<'_, str> {
    if label.chars().any(|ch| forms(ch)[0] != '\0') {
        Cow::Owned(visual_arabic(label))
    } else {
        Cow::Borrowed(label)
    }
}

pub fn diagnostic(message: &str) -> Cow<'_, str> {
    if message.chars().any(|ch| forms(ch)[0] != '\0') {
        Cow::Owned(
            message
                .lines()
                .map(|line| shape_line(line, None))
                .collect::<Vec<_>>()
                .join("\n"),
        )
    } else {
        Cow::Borrowed(message)
    }
}

// egui 0.33 draws glyphs in visual order without contextual Arabic joining.
// Shape display labels only. Editable paths, passwords and journal data stay logical.
fn visual_arabic(text: &str) -> String {
    shape_line(text, Some(Level::rtl()))
}

fn shape_line(text: &str, direction: Option<Level>) -> String {
    let mut clusters: Vec<(char, String)> = Vec::new();
    for ch in text.chars() {
        if bidi_class(ch) == BidiClass::NSM
            && let Some((_, marks)) = clusters.last_mut()
        {
            marks.push(ch);
        } else {
            clusters.push((ch, String::new()));
        }
    }

    let mut shaped = String::with_capacity(text.len());
    let mut marks_by_glyph = Vec::with_capacity(clusters.len());
    let mut i = 0;
    while let Some(&(ch, _)) = clusters.get(i) {
        let cell = forms(ch);
        let previous = i > 0 && forms(clusters[i - 1].0)[2] != '\0' && cell[1] != '\0';
        if ch == 'ل' {
            let ligature = match clusters.get(i + 1).map(|next| next.0) {
                Some('آ') => Some(['ﻵ', 'ﻶ']),
                Some('أ') => Some(['ﻷ', 'ﻸ']),
                Some('إ') => Some(['ﻹ', 'ﻺ']),
                Some('ا') => Some(['ﻻ', 'ﻼ']),
                _ => None,
            };
            if let Some(ligature) = ligature {
                shaped.push(ligature[usize::from(previous)]);
                let mut marks = std::mem::take(&mut clusters[i].1);
                marks.push_str(&clusters[i + 1].1);
                marks_by_glyph.push(marks);
                i += 2;
                continue;
            }
        }
        let following = cell[2] != '\0'
            && clusters
                .get(i + 1)
                .is_some_and(|next| forms(next.0)[1] != '\0');
        let form = cell[usize::from(previous) + 2 * usize::from(following)];
        shaped.push(if form == '\0' { ch } else { form });
        marks_by_glyph.push(std::mem::take(&mut clusters[i].1));
        i += 1;
    }

    let bidi = BidiInfo::new(&shaped, direction);
    bidi.paragraphs.first().map_or_else(String::new, |para| {
        // egui draws visual order. Keep marks attached to their base letter
        // and mirror common RTL brackets (UAX #9 L3 and L4).
        let levels = bidi.reordered_levels_per_char(para, para.range.clone());
        let glyphs: Vec<_> = shaped.chars().collect();
        let mut line = String::with_capacity(text.len());
        for i in BidiInfo::reorder_visual(&levels) {
            if glyphs[i] == '\u{200e}' {
                continue;
            }
            line.push(match (levels[i].is_rtl(), glyphs[i]) {
                (true, '(') => ')',
                (true, ')') => '(',
                (true, '[') => ']',
                (true, ']') => '[',
                (_, ch) => ch,
            });
            line.push_str(&marks_by_glyph[i]);
        }
        line
    })
}

pub(crate) fn forms(ch: char) -> [char; 4] {
    // Unicode Arabic Presentation Forms-B, in isolated, final, initial, medial order.
    match ch {
        'ء' => ['ﺀ', '\0', '\0', '\0'],
        'آ' => ['ﺁ', 'ﺂ', '\0', '\0'],
        'أ' => ['ﺃ', 'ﺄ', '\0', '\0'],
        'ؤ' => ['ﺅ', 'ﺆ', '\0', '\0'],
        'إ' => ['ﺇ', 'ﺈ', '\0', '\0'],
        'ئ' => ['ﺉ', 'ﺊ', 'ﺋ', 'ﺌ'],
        'ا' => ['ﺍ', 'ﺎ', '\0', '\0'],
        'ب' => ['ﺏ', 'ﺐ', 'ﺑ', 'ﺒ'],
        'ة' => ['ﺓ', 'ﺔ', '\0', '\0'],
        'ت' => ['ﺕ', 'ﺖ', 'ﺗ', 'ﺘ'],
        'ث' => ['ﺙ', 'ﺚ', 'ﺛ', 'ﺜ'],
        'ج' => ['ﺝ', 'ﺞ', 'ﺟ', 'ﺠ'],
        'ح' => ['ﺡ', 'ﺢ', 'ﺣ', 'ﺤ'],
        'خ' => ['ﺥ', 'ﺦ', 'ﺧ', 'ﺨ'],
        'د' => ['ﺩ', 'ﺪ', '\0', '\0'],
        'ذ' => ['ﺫ', 'ﺬ', '\0', '\0'],
        'ر' => ['ﺭ', 'ﺮ', '\0', '\0'],
        'ز' => ['ﺯ', 'ﺰ', '\0', '\0'],
        'س' => ['ﺱ', 'ﺲ', 'ﺳ', 'ﺴ'],
        'ش' => ['ﺵ', 'ﺶ', 'ﺷ', 'ﺸ'],
        'ص' => ['ﺹ', 'ﺺ', 'ﺻ', 'ﺼ'],
        'ض' => ['ﺽ', 'ﺾ', 'ﺿ', 'ﻀ'],
        'ط' => ['ﻁ', 'ﻂ', 'ﻃ', 'ﻄ'],
        'ظ' => ['ﻅ', 'ﻆ', 'ﻇ', 'ﻈ'],
        'ع' => ['ﻉ', 'ﻊ', 'ﻋ', 'ﻌ'],
        'غ' => ['ﻍ', 'ﻎ', 'ﻏ', 'ﻐ'],
        'ف' => ['ﻑ', 'ﻒ', 'ﻓ', 'ﻔ'],
        'ق' => ['ﻕ', 'ﻖ', 'ﻗ', 'ﻘ'],
        'ك' => ['ﻙ', 'ﻚ', 'ﻛ', 'ﻜ'],
        'ل' => ['ﻝ', 'ﻞ', 'ﻟ', 'ﻠ'],
        'م' => ['ﻡ', 'ﻢ', 'ﻣ', 'ﻤ'],
        'ن' => ['ﻥ', 'ﻦ', 'ﻧ', 'ﻨ'],
        'ه' => ['ﻩ', 'ﻪ', 'ﻫ', 'ﻬ'],
        'و' => ['ﻭ', 'ﻮ', '\0', '\0'],
        'ى' => ['ﻯ', 'ﻰ', '\0', '\0'],
        'ي' => ['ﻱ', 'ﻲ', 'ﻳ', 'ﻴ'],
        'ـ' => ['ـ'; 4],
        'پ' => ['ﭖ', 'ﭗ', 'ﭘ', 'ﭙ'],
        'چ' => ['ﭺ', 'ﭻ', 'ﭼ', 'ﭽ'],
        'ژ' => ['ﮊ', 'ﮋ', '\0', '\0'],
        'گ' => ['ﮒ', 'ﮓ', 'ﮔ', 'ﮕ'],
        'ک' => ['ﮎ', 'ﮏ', 'ﮐ', 'ﮑ'],
        'ی' => ['ﯼ', 'ﯽ', 'ﯾ', 'ﯿ'],
        _ => ['\0'; 4],
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cached_labels_preserve_lines_and_distinguish_translations() {
        for _ in 0..2 {
            for label in ["ملف ZIP (2)\n\nتَمّ", "ملف ZIP (3)", "ملف ZIP (2)\n", ""] {
                let expected = label
                    .lines()
                    .map(visual_arabic)
                    .collect::<Vec<_>>()
                    .join("\n");
                assert_eq!(Language::Arabic.text("File", label), expected);
                assert_eq!(Language::English.text("File", label), "File");
            }
        }
    }

    #[test]
    fn mirrors_only_rtl_brackets_in_display_labels() {
        assert!(visual_arabic("السجل (اختياري)").starts_with('('));
        assert!(visual_arabic("الملف [ZIP]").starts_with("[ZIP]"));
        assert!(visual_arabic("الملف name (2).zip").contains("name (2).zip"));
    }

    #[test]
    fn shapes_arabic_and_keeps_latin_and_numbers_in_order() {
        assert_eq!(visual_arabic("سلام"), "ﻡﻼﺳ");
        let text = visual_arabic("تم فحص ZIP 123");
        assert!(text.starts_with("ZIP 123"));
        assert!(!text.contains("فحص"));
        let size = visual_arabic("هامش \u{200e}8 MiB");
        assert!(size.starts_with("8 MiB"));
        assert!(!size.contains('\u{200e}'));
        assert_eq!(Language::English.text("Safe", "آمن"), "Safe");
    }

    #[test]
    fn vowel_marks_preserve_joining_and_follow_their_letter() {
        assert_eq!(visual_arabic("بِسْم"), "ﻢﺴْﺑِ");
        assert_eq!(visual_arabic("سَلَام"), "ﻡﻼَﺳَ");
    }
}
