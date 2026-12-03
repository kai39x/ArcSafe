<div dir="rtl" align="right">

<p align="center">
  <img src="crates/gui/assets/arc-obsidian.png" width="96" alt="شعار قوس الأرشيف">
</p>

<h1 align="center">ArcSafe</h1>

<p align="center">استخرج الأرشيفات محليًا، وافحص المساحة قبل البدء، واستأنف من نقطة الحفظ.</p>
<p align="center">
  <a href="README.md">English</a> ·
  <a href="https://github.com/kai39x/ArcSafe/releases/latest">تحميل ويندوز x64</a> ·
  <a href="LIMITATIONS.md">حدود الصيغ والمنصات</a>
</p>

![واجهة أوبسيديان بالعربية بعد نجاح فحص أرشيف ZIP بوضع Safe](docs/screenshots/preflight-ar.jpg)

واجهة أوبسيديان متاحة بالعربية والإنجليزية، وتستخدم محرك Rust نفسه الذي يستخدمه الـCLI. تبقى ملفاتك على جهازك، والبرنامج يعمل بدون تليمترية. [لقطة الواجهة الإنجليزية](docs/screenshots/preflight-en.jpg)

## التحميل والتشغيل

حمّل **ArcSafe-Windows-x64.zip** من [أحدث إصدار](https://github.com/kai39x/ArcSafe/releases/latest). فك الضغط وافتح **arcsafe-gui.exe** للواجهة، أو شغّل **arcsafe.exe** من PowerShell. تقدر تحمّل كل ملف تنفيذي لوحده من نفس الصفحة. الواجهة تحتاج برنامج عرض يدعم OpenGL، والملفات التنفيذية غير موقّعة.

أفلت الأرشيف في الواجهة أو أدخل مساره، واختر مجلد إخراج جديدًا، ثم اضغط **افحص الأرشيف والمساحة**. إذا اجتاز الفحص اضغط **استخراج**. لمتابعة عملية متوقفة، افتح تبويب **الاستئناف** واختر سجلها. زر اللغة أعلى النافذة. [دليل ويندوز](docs/WINDOWS-ar.md)

## وضعي Safe وMax-Space

- **Safe** هو الافتراضي في الواجهة والـCLI. يفتح الأرشيف للقراءة فقط ويتحقق من الملفات قبل نشرها بدون استبدال ملفات موجودة.
- **Max-Space** يستخرج كل ملف ويتحقق منه وينشره، ثم يقص الجزء من الأرشيف الأصلي الذي انتهت الحاجة إليه. يتطلب تأكيدًا صريحًا. احتفظ بنسخة احتياطية إذا احتجت إلى الأصل كاملًا، وأبقِ مسارات الأرشيف والإخراج والسجل في أماكنها للاستئناف.
- على ويندوز، يعمل Max-Space مع ZIP وZIP64 غير مشفّرين وغير مقسّمين، بطريقة Stored أو Deflate وبفهرس يجتاز الفحص. يجب أن تكون المسارات على وحدة NTFS محلية ثابتة واحدة، وأن يقدر الحساب يكتب ويزامن المجلدات المطلوبة.
- على Linux، يدعم Max-Space أنظمة ملفات محلية محددة. على macOS يتوفر وضع Safe. [التفاصيل](LIMITATIONS.md)

## تشغيل الـCLI

</div>

```powershell
.\arcsafe.exe plan .\sample.zip -o .\unpacked
.\arcsafe.exe extract .\sample.zip -o .\unpacked
.\arcsafe.exe status .\unpacked.arcsafe-journal --verify-json
.\arcsafe.exe resume .\unpacked.arcsafe-journal
```

<div dir="rtl" align="right">

أضف `--mode max-space` للفحص والاستخراج عند اختيار هذا الوضع، و`--yes` للاستخراج والاستئناف لتأكيد القص. استخدم `arcsafe --help` لباقي الأوامر. للأرشيف المشفّر استخدم Safe وأعد إدخال كلمة المرور عند الاستئناف. يقرأ `--password-file` البايتات الموجودة في الملف حرفيًا.

## الصيغ المدعومة

| الصيغة | Safe | Max-Space |
| --- | --- | --- |
| ZIP وZIP64 غير المشفّرين | نعم، لطرق الضغط المدعومة | Stored وDeflate مع فهرس ونطاقات مستقلة يجتازان الفحص |
| ZIP مشفّر | يدعم AES وتشفير ZIP التقليدي | — |
| TAR عادي | ملفات ومجلدات عادية | Linux فقط، لفهرس متصل مع بصمات الملفات |
| tar.gz وtar.xz وtar.zst وtar.bz2 | نعم | — |
| 7z غير مشفّر وغير Solid | نعم | Linux فقط، لمسارات ضغط مستقلة ذات تحقق |
| 7z غير مشفّر من نوع Solid | نعم | — |
| RAR غير مشفّر | الأرشيف أحادي الوحدة حسب طريقة الضغط | — |
| الأرشيف المقسّم | يتعرّف على الأنماط الشائعة، والاستخراج غير متاح | — |

## البناء والتحقق

يتطلب Rust 1.92 أو أحدث. لبناء ويندوز x64 استخدم MSVC وأدوات C++ وWindows SDK.

</div>

```powershell
cargo test --locked --workspace
$env:RUSTFLAGS = '-C target-feature=+crt-static'
cargo build --locked --release --workspace --target x86_64-pc-windows-msvc
```

<div dir="rtl" align="right">

الملفات التنفيذية في `target\x86_64-pc-windows-msvc\release`. على Linux، تستخدم الواجهة X11 أو Wayland مع OpenGL.

اختبرنا Safe وMax-Space على ZIP وZIP64 مولّدين. وثّق مختبر NTFS عشرين حالة فصل طاقة ضيف واستئناف للـCLI، وحالة فصل واستئناف من الواجهة بعد أول قص لكل صيغة. اختُبرت واجهة أوبسيديان أيضًا على NTFS محلي للتحقق من المساحة بعد أول قص والاستئناف. [نتائج المختبر](lab/ntfs/README.md) · [بنية المشروع](ARCHITECTURE.md) · [الأمان](SECURITY.md)

الترخيص [MIT](LICENSE-MIT) أو [Apache-2.0](LICENSE-APACHE) حسب اختيارك.

</div>
