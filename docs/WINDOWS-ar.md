# تشغيل ArcSafe على ويندوز x64

فك ضغط الحزمة في مجلد محلي. افتح `arcsafe-gui.exe` للواجهة أو افتح PowerShell في مجلد البرنامج. لا تحتاج النسخة المحمولة إلى تثبيت Rust أو صلاحيات مسؤول. الواجهة تتطلب برنامج تشغيل يدعم OpenGL. تعمل النسخة محليًا وبدون تليمترية.

واجهة ArcSafe تستخدم ثيم أوبسيديان وشعار قوس الأرشيف. اضغط **العربية** أو **English** أعلى النافذة لتبديل اللغة. افتح شاشة **الاستئناف** أو **Resume** للوصول إلى سجل العملية.

## استخراج بوضع Safe

اختر الأرشيف واسم مجلد إخراج جديدًا، ثم اضغط **Check archive and disk space** و **Extract**. وضع Safe هو الافتراضي ويحتفظ بالأرشيف الأصلي. يمكنك تنفيذ الفحص والاستخراج من PowerShell أيضًا.

```powershell
.\arcsafe.exe plan .\sample.zip -o .\out
.\arcsafe.exe extract .\sample.zip -o .\out
```

## استخراج بوضع Max-Space

يقص هذا الوضع الأرشيف الأصلي نهائيًا على دفعات. احتفظ بنسخة احتياطية إذا احتجت إلى الأرشيف كاملًا. اختر أرشيف ZIP أو ZIP64 غير مشفّر وغير مقسّم، بإدخالات Stored أو Deflate. ضع الأرشيف والإخراج والـjournal على وحدة NTFS محلية ثابتة واحدة. استخدم مجلدات يملك حسابك صلاحية الكتابة والمزامنة عليها وعلى المجلدات الآباء. في الواجهة اختر **Max-Space** وراجع الفحص المسبق ثم أكّد القص. في PowerShell شغّل الفحص أولًا.

```powershell
.\arcsafe.exe plan .\sample.zip -o .\reclaimed --mode max-space --details
.\arcsafe.exe extract .\sample.zip -o .\reclaimed --mode max-space --yes
```

عند توقف العملية، احتفظ بالأرشيف والإخراج والـjournal في مساراتها. في الواجهة افتح الـjournal ثم اختر **Resume extraction**. للتحقق والاستئناف من PowerShell استخدم السجل الذي أنشأته العملية. يتطلب استئناف Max-Space تأكيد `--yes`.

```powershell
.\arcsafe.exe status .\reclaimed.arcsafe-journal --verify-json
.\arcsafe.exe resume .\reclaimed.arcsafe-journal --yes
```

الملفان التنفيذيان غير موقّعين. يحوي `SHA256SUMS.txt` بصمتيهما. لعرض البصمتين بعد فك الضغط شغّل `Get-FileHash .\arcsafe.exe, .\arcsafe-gui.exe`.
