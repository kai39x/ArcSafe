use std::{borrow::Cow, path::Path};
use unicode_bidi::{BidiInfo, Level};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Deserialize, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Language {
    #[default]
    English,
    Arabic,
}

impl Language {
    pub fn arabic(self) -> bool {
        self == Self::Arabic
    }

    pub fn text<'a>(self, en: &'a str, ar: &str) -> Cow<'a, str> {
        if self.arabic() {
            Cow::Owned(ar.lines().map(visual_arabic).collect::<Vec<_>>().join("\n"))
        } else {
            Cow::Borrowed(en)
        }
    }

    pub fn status(self, message: &str) -> Cow<'_, str> {
        let arabic = match message {
            crate::explorer::INVALID_SELECTION => "اختر أرشيفًا واحدًا بمسار كامل من المستكشف.",
            "Reading archive metadata and checking free space…" => {
                "جار فحص الأرشيف والمساحة المتاحة…"
            }
            "Reading archive contents…" => "جار قراءة محتويات الأرشيف…",
            "Preparing selection to drag…" => "جار تجهيز الملفات المحددة للسحب…",
            "Selection copied." => "نُسخت الملفات المحددة.",
            "Drop the selection into an Explorer folder." => {
                "أفلت الملفات المحددة داخل مجلد في مستكشف ويندوز."
            }
            "Checking archive integrity…" => "جار فحص سلامة الأرشيف…",
            "The ZIP requires a password" => "أدخل كلمة مرور الأرشيف لإكمال الفحص.",
            "The archive was readable, but independent checksums could not cover all payload data" => {
                "تمت قراءة الأرشيف.\nمجاميع التحقق المتاحة لا تغطي كل البيانات."
            }
            "Selection changed. Check archive and disk space again." => {
                "تغيّر التحديد. أعد فحص الأرشيف والمساحة."
            }
            "The archive changed since preview. Preview its contents again" => {
                "تغيّر الأرشيف منذ المعاينة. أعد فتح محتوياته."
            }
            "Checking journal…" => "جار فحص سجل الاستئناف…",
            "Checking the checkpoint and cleaning staging…" => {
                "جار فحص نقطة التوقف وتنظيف الملفات المؤقتة…"
            }
            "Validating the source and journal…" => "جار التحقق من المصدر والسجل…",
            "Verifying archive checksums…" => "جار التحقق من بصمات الأرشيف…",
            "Source checksum mismatch" => "بصمة الأرشيف لا تطابق البصمة المتوقعة",
            "Extracting…" => "جار الاستخراج…",
            "Waiting for disk space…" => "في انتظار توفر مساحة القرص…",
            crate::STOPPED_MESSAGE => "توقفت العملية بأمان. اضغط استئناف للمتابعة.",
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
            other => return Cow::Borrowed(other),
        };
        self.text(message, arabic)
    }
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
    let chars: Vec<char> = text.chars().collect();
    let mut shaped = String::with_capacity(text.len());
    let mut i = 0;
    while let Some(&ch) = chars.get(i) {
        let cell = forms(ch);
        let previous = i > 0 && forms(chars[i - 1])[2] != '\0' && cell[1] != '\0';
        if ch == 'ل' {
            let ligature = match chars.get(i + 1) {
                Some('آ') => Some(['ﻵ', 'ﻶ']),
                Some('أ') => Some(['ﻷ', 'ﻸ']),
                Some('إ') => Some(['ﻹ', 'ﻺ']),
                Some('ا') => Some(['ﻻ', 'ﻼ']),
                _ => None,
            };
            if let Some(ligature) = ligature {
                shaped.push(ligature[usize::from(previous)]);
                i += 2;
                continue;
            }
        }
        let following =
            cell[2] != '\0' && chars.get(i + 1).is_some_and(|&next| forms(next)[1] != '\0');
        let form = cell[usize::from(previous) + 2 * usize::from(following)];
        shaped.push(if form == '\0' { ch } else { form });
        i += 1;
    }

    let bidi = BidiInfo::new(&shaped, direction);
    bidi.paragraphs.first().map_or_else(String::new, |para| {
        bidi.reorder_line(para, para.range.clone()).into_owned()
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
    fn shapes_arabic_and_keeps_latin_and_numbers_in_order() {
        assert_eq!(visual_arabic("سلام"), "ﻡﻼﺳ");
        let text = visual_arabic("تم فحص ZIP 123");
        assert!(text.starts_with("ZIP 123"));
        assert!(!text.contains("فحص"));
        assert_eq!(Language::English.text("Safe", "آمن"), "Safe");
    }
}
