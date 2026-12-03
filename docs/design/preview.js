
"use strict";

const copy = {
  ar: {
    demo: "معاينة تفاعلية", extractTab: "الاستخراج", resumeTab: "الاستئناف",
    extractTitle: "استخراج أرشيف", extractHint: "افحص الأرشيف والمساحة المتاحة قبل بدء الاستخراج.",
    resumeTitle: "استئناف الاستخراج", resumeHint: "افتح سجل العملية وتحقّق من نقطة التوقف.",
    setup: "الإعداد", archive: "الأرشيف", output: "الإخراج", journal: "سجل الاستئناف",
    safeSub: "يحتفظ بالأرشيف الأصلي", maxSub: "يحرّر المساحة بقص المصدر",
    check: "افحص الأرشيف والمساحة", open: "افتح السجل", review: "نتيجة الفحص",
    peak: "المساحة المطلوبة", free: "المساحة المتاحة", released: "المساحة المتحررة",
    warning: "يُقص الأرشيف الأصلي نهائيًا. احتفظ بسجل الاستئناف.",
    confirm: "أؤكّد قص الأرشيف", extract: "استخراج", resume: "استئناف الاستخراج", stop: "إيقاف مؤقت",
    idle: "بانتظار الفحص", ready: "جاهز", running: "جارٍ الاستخراج", paused: "متوقف مؤقتًا", done: "اكتمل",
    error: "أدخل المسارات المطلوبة", idleHint: "ابدأ الفحص لعرض ملخص الأرشيف والمساحة.",
    safeHint: "اجتاز الفحص. سيبقى الأرشيف الأصلي على حاله.",
    maxHint: "أرشيف ZIP غير مشفّر على NTFS محلي.",
    resumeReady: "تم التحقّق من نقطة التوقف في سجل الاستئناف.",
    working: "يُتحقق من كل ملف قبل نشره.",
    pausedHint: "يمكنك متابعة الاستخراج من آخر نقطة.",
    doneHint: "اكتمل الاستخراج والتحقّق.",
    fileMeta: "24 ملفًا · حجم الأرشيف 3.2 GiB"
  },
  en: {
    demo: "Interactive preview", extractTab: "Extract", resumeTab: "Resume",
    extractTitle: "Extract an archive", extractHint: "Review the archive and disk space before starting.",
    resumeTitle: "Resume extraction", resumeHint: "Open the journal and verify the saved checkpoint.",
    setup: "Setup", archive: "Archive", output: "Output", journal: "Recovery journal",
    safeSub: "Keeps the source archive", maxSub: "Reclaims space by cutting the source",
    check: "Check archive and space", open: "Open journal", review: "Preflight",
    peak: "Peak extra space", free: "Free on volume", released: "Space released",
    warning: "Permanently cuts the source. Keep the recovery journal.",
    confirm: "I confirm permanent truncation", extract: "Extract", resume: "Resume extraction", stop: "Pause",
    idle: "Awaiting check", ready: "Ready", running: "Extracting", paused: "Paused", done: "Complete",
    error: "Enter the required paths", idleHint: "Run preflight to see archive and disk-space details.",
    safeHint: "Preflight passed. The source archive stays intact.",
    maxHint: "Unencrypted ZIP on a fixed local NTFS volume.",
    resumeReady: "Verified the saved journal checkpoint.",
    working: "Each file is verified before publication.",
    pausedHint: "Continue from the last checkpoint.",
    doneHint: "Extraction and verification complete.",
    fileMeta: "24 files · 3.2 GiB archive"
  }
};

const byId = id => document.getElementById(id);
const app = byId("app");
const query = new URLSearchParams(location.search);
const designLogos = { aurora: "arc", oled: "shield", studio: "stack" };
const total = 24;
let language = query.get("lang") === "en" ? "en" : "ar";
let view = "extract";
let mode = "safe";
let phase = "ready";
let count = 0;
let error = false;
let timer;
let customLogo;
let theme;

byId("archive").value = "D:\\Archives\\project-backup.zip";
byId("output").value = "D:\\Extracted\\project-backup";
byId("journal").value = "D:\\Extracted\\project-backup.arcsafe-journal";

function select(key, attribute) {
  document.querySelectorAll("button[data-" + attribute + "]").forEach(button => {
    button.setAttribute("aria-pressed", String(button.dataset[attribute] === key));
  });
}

function showDesign(key) {
  theme = Object.hasOwn(designLogos, key) ? key : "aurora";
  app.dataset.theme = theme;
  select(theme, "design");
  const logo = customLogo || designLogos[theme];
  document.querySelectorAll(".brand-icon").forEach(icon => {
    icon.src = "assets/" + logo + ".png";
  });
  select(logo, "logo");
}

function reset(next = "idle") {
  clearInterval(timer);
  phase = next;
  count = 0;
  error = false;
  byId("confirm").checked = false;
  render();
}

function render() {
  const t = copy[language];
  const recovery = view === "resume";
  const ready = phase === "ready";
  const running = phase === "running";
  const paused = phase === "paused";
  const progress = running || paused || phase === "done";
  const destructive = mode === "max";
  // Only the example paths are supported by this design preview.
  const approved = destructive && ["ready", "paused"].includes(phase);

  app.lang = language;
  app.dir = language === "ar" ? "rtl" : "ltr";
  byId("language").textContent = language === "ar" ? "English UI" : "الواجهة بالعربي";
  app.querySelectorAll("[data-t]").forEach(node => { node.textContent = t[node.dataset.t]; });
  byId("extract-tab").setAttribute("aria-pressed", String(!recovery));
  byId("resume-tab").setAttribute("aria-pressed", String(recovery));
  byId("screen-title").textContent = t[recovery ? "resumeTitle" : "extractTitle"];
  byId("screen-hint").textContent = t[recovery ? "resumeHint" : "extractHint"];
  byId("paths").hidden = recovery;
  byId("journal-field").hidden = !recovery;
  byId("modes").hidden = recovery;
  select(mode, "mode");
  document.querySelectorAll("#modes button, .path input").forEach(control => { control.disabled = running; });

  byId("check").textContent = t[recovery ? "open" : "check"];
  byId("check").disabled = running;
  byId("status").textContent = t[error ? "error" : phase];
  byId("status").dataset.status = phase;
  byId("details").hidden = phase === "idle";
  byId("file-name").textContent = "project-backup.zip";
  byId("file-meta").textContent = t.fileMeta;
  byId("peak").textContent = destructive ? "2.8 GiB" : "5.1 GiB";
  byId("released").textContent = destructive ? (count * 3.2 / total).toFixed(1) + " GiB" : "0 B";
  byId("review-hint").textContent = t[progress
    ? { running: "working", paused: "pausedHint", done: "doneHint" }[phase]
    : phase === "idle" ? "idleHint" : recovery ? "resumeReady" : destructive ? "maxHint" : "safeHint"];
  byId("progress").hidden = !progress;
  byId("meter").value = count;
  byId("file-count").textContent = count + " / " + total;
  byId("confirm-box").hidden = !approved;
  byId("start").textContent = t[recovery || paused ? "resume" : "extract"];
  byId("start").disabled = !(ready || paused) || (approved && !byId("confirm").checked);
  byId("stop").hidden = !running;
}

function setView(next) {
  view = next;
  mode = next === "resume" ? "max" : "safe";
  reset();
}

byId("extract-tab").addEventListener("click", () => setView("extract"));
byId("resume-tab").addEventListener("click", () => setView("resume"));
byId("language").addEventListener("click", () => {
  language = language === "ar" ? "en" : "ar";
  render();
});
document.querySelectorAll("[data-design]").forEach(button => {
  button.addEventListener("click", () => showDesign(button.dataset.design));
});
document.querySelectorAll("[data-logo]").forEach(button => {
  button.addEventListener("click", () => {
    customLogo = button.dataset.logo;
    showDesign(theme);
  });
});
document.querySelectorAll("[data-mode]").forEach(button => {
  button.addEventListener("click", () => {
    mode = button.dataset.mode;
    reset();
  });
});
document.querySelectorAll(".path input").forEach(input => {
  input.addEventListener("input", () => reset());
});
byId("check").addEventListener("click", () => {
  const fields = view === "resume" ? ["journal"] : ["archive", "output"];
  if (fields.some(id => !byId(id).value.trim())) {
    error = true;
    render();
    return;
  }
  reset("ready");
  // Edited paths only change the preview. The check uses the supplied fixture data.
  if (view === "resume") count = total / 2;
  render();
});
byId("confirm").addEventListener("change", render);
byId("start").addEventListener("click", () => {
  phase = "running";
  render();
  timer = setInterval(() => {
    count += 1;
    if (count >= total) {
      clearInterval(timer);
      phase = "done";
    }
    render();
  }, 145);
});
byId("stop").addEventListener("click", () => {
  clearInterval(timer);
  phase = "paused";
  byId("confirm").checked = false;
  render();
});

showDesign(query.get("theme"));
render();
