# اختبار انقطاع طاقة ضيف ويندوز على NTFS

## المرحلة 30 — اختبار الملفات المضغوطة المفردة محليًا

نجحت 76/76 حالة Release مولّدة لـGZ وXZ وZST وBZ2 على NTFS، منها 64 حالة قتل عملية واستئناف وأربع حالات نقص المساحة المحجوزة. توجد البصمات والسجلات وقياسات أول تحرير في [نتائج المرحلة 30](results/stage30-single-compressed-ntfs/README.md)، و[اختبارات الوحدة الواحدة والمساحة](results/stage30-single-compressed-supplement/summary.json). نجحت متابعة فصل طاقة ضيف Hyper-V في 64/64 حالة بحساب عادي، 16 لكل صيغة، مع مطابقة 128 سجلًا والبصمات وقياسات التخصيص بعد الإقلاع والاستئناف. [نتائج فصل الطاقة](results/stage30-powerloss-d2c40ed42b8b45f28bec67a0ab72f0d8/README.md) · [جدول كل إقلاع](results/stage30-powerloss-d2c40ed42b8b45f28bec67a0ab72f0d8/boot-hashes.csv)

```powershell
python lab/ntfs/single_compressed.py target/x86_64-pc-windows-msvc/release/arcsafe.exe target/stage30-lab
python lab/ntfs/single_compressed.py target/x86_64-pc-windows-msvc/release/arcsafe.exe target/stage30-lab-supplement --supplement
```

يشغّل المختبر نسخة Release المحمولة من `arcsafe.exe` عبر مدخل الاستخراج في المحرك المشترك، ويتحقق من تطابق بصمة الملف التنفيذي على المضيف وفي الضيف قبل بدء الحالات. يجهّز المسؤول ضيف Hyper‑V، وقرص NTFS، وحسابًا محليًا عاديًا باسم `ArcSafeWorker`. يعمل الاستخراج ومزامنة المجلدات والـjournal والقص والفحص والاستئناف بحساب الاختبار. يتحقق المشغّل من هوية الحساب ومجموعاته وامتيازاته ويسجّلها مع الأدلة.

يقع كل اختبار داخل مجلد قابل للكتابة موجود منذ الإقلاع النظيف. يزامن العامل ملف الـjournal ثم المجلد الذي يحمل اسمه والمجلد الأب الذي يحمل اسم الحالة. بعد نقل الملف إلى اسمه النهائي، يزامن مجلد الوجهة ومجلد التجهيز ومجلد الإخراج ومجلد الحالة، ثم يسجل `Published` ويزامن الـjournal. يعيد مزامنة المجلدات قبل القص. تتناول مواصفة Microsoft مزامنة بنية المجلد في NTFS، وتوثّق واجهة Win32 فتح المجلد باستخدام `FILE_FLAG_BACKUP_SEMANTICS` مع تطبيق صلاحيات الحساب. هذه فرضية الاختبار لربط سلوك NTFS باستدعاء التطبيق. [مواصفة MS-FSA](https://learn.microsoft.com/en-us/openspecs/windows_protocols/ms-fsa/0de7dc40-9627-437e-a4df-c4696cdc3d02) · [فتح مقبض المجلد](https://learn.microsoft.com/en-us/windows/win32/api/fileapi/nf-fileapi-createfilew)

في الدورة المصححة يزامن العامل أيضًا مقبض الأرشيف عند البداية ثم يتحقق من بصمته قبل الاستخراج. هذه الخطوة موجودة في مدخل Max-Space للمحرك. يحتاجها المختبر لأن نسخة الأرشيف تُكتب داخل الضيف قبل كل حالة مباشرة، وقد تظل بياناتها في الذاكرة المؤقتة. يقرأ المراقب الإداري وقت إقلاع النظام عبر WMI، بينما يقرأ حساب العامل الملفات والـjournal ويحسب بصماتها. تمر أوامر العامل عبر اتصال محلي داخل الضيف المعزول.

## التشغيل

شغّل Windows PowerShell كمسؤول على مضيف Hyper-V محلي فيه Python 3 وRust MSVC. يلزم ملف VHDX مستقل، غير مركّب، لضيف Windows x64 من الجيل الثاني، بحساب مسؤول محلي وPowerShell Direct متاح. أدخل بيانات الضيف في نافذة الاعتماد. ينشئ المشغّل ضيفًا جديدًا بلا شبكة وقرص نظام تفاضليًا فوق الصورة، ويخصص له 3 GiB من الذاكرة وقرص بيانات VHDX فارغًا بسعة 4 GiB. يهيئ داخل الضيف القرص الجديد وحده بنظام NTFS ووحدة تخصيص 4096 بايت. [PowerShell Direct](https://learn.microsoft.com/en-us/virtualization/hyper-v-on-windows/user-guide/powershell-direct)

```powershell
.\lab\ntfs\run.ps1 -BaseVhdx 'D:\Lab\Windows-base.vhdx' -GuestCredential (Get-Credential)
```

لصورة التقييم الرسمية قبل إعداد حساب الضيف، يقبل المشغّل `-EvaluationFirstBoot` بدل بيانات الاعتماد. يختار جيل الضيف من جدول تقسيم القرص، ويجهّز كلمة مرور عشوائية خاصة بالتجربة داخل قرص النظام التفاضلي. إذا توقّف إعداد ويندوز عند اختيار اللغة أو عرض شروط التقييم، يفتح المشغّل نافذة الضيف لإكمال الشاشة. يحتفظ المضيف بالبصمات لكل إقلاع اجتاز الفحص في `boot-hashes.csv`، إلى جانب ملفات الأدلة الأصلية.

يُطبع مسار النتائج تحت `target\ArcSafe-<GUID>`. يحتفظ المشغّل بالضيف وأقراصه والنتائج للفحص. عند إخفاق التحقق بعد الإقلاع يحفظ البصمات المتاحة ويسجل الخطأ ويتجاوز استئناف تلك الحالة. تستمر الحالات المستقلة على نسخ جديدة، ويوقف خطأ في البنية التحتية مثل تغيّر هوية القرص تشغيل المختبر. يبقى القرص التفاضلي معتمدًا على صورة الأساس. لزيادة عدد الدورات، مرّر مثلًا `-Repetitions 3`.

## نقاط فصل الطاقة

قبل بدء الحالات، يغلق المشغّل ويندوز الضيف إغلاقًا عاديًا ويحفظ قرص النظام كأساس لكل إقلاع. يفصل Hyper-V الطاقة عن الضيف كله عند الإشارة. ولإقلاع الضيف مجددًا يربط قرص نظام تفاضليًا جديدًا من ذلك الأساس، ويبقي قرص بيانات NTFS نفسه متصلًا. تظل آثار الانقطاع على قرص البيانات متاحة لويندوز لإعادة تركيب الوحدة وفحص الملفات والـjournal.

يضبط المشغّل سياسة الأقراص في الضيف المعزول على `OnlineAll` ليتاح لويندوز استرداد سجل NTFS عند الإقلاع. ويتحقق من معرّفات القرص والقسم ومن الرقم التسلسلي للوحدة قبل استخدام `R:`. إذا تغيّر الحرف يعيده للقسم التجريبي. يضبط أيضًا `bootstatuspolicy` في سجل إقلاع الضيف على `IgnoreAllFailures` حتى يحاول ويندوز الإقلاع العادي بعد الفصل المتكرر. [توثيق سياسة الإقلاع](https://learn.microsoft.com/en-us/windows-hardware/drivers/devtest/bcdedit--set)

ينشئ المضيف ZIP وZIP64 غير مشفّرين. تتضمن عينة ZIP64 حقول أحجام وسجل نهاية ZIP64 حقيقيًا مع بيانات صغيرة. في كل عينة ملف Stored وملف Deflate، ولكل منهما عملية قص. يحفظ المضيف الأرشيف المرجعي وبصمات SHA-256 لكل ملف ولكل طول محتمل من مقدمة الأرشيف. يبدأ كل سيناريو بنسخة مستقلة.

| نقطة الإيقاف | الحالة المطلوبة بعد تشغيل الضيف مجددًا |
| --- | --- |
| `Published` | الملف باسمه النهائي وسجل النشر موجودان، وطول المصدر السابق قائم. |
| `BeforeTruncate` | الملف وسجل النشر موجودان بعد حاجز المزامنة وقبل القص. |
| `Truncated` | الملف وسجل النشر موجودان. يُقبل الطول السابق أو الجديد مع البصمة الموافقة لأن مزامنة المصدر لم تكتمل. |
| `CutSynced` | المصدر عند الطول الجديد وبصمته الصحيحة، والـjournal ما زال عند سجل النشر. |
| `CutRecorded` | البصمة والطول الجديدان صحيحان، والـjournal يتضمن سجل القص المتزامن. |

يوقف العامل تقدمه ويرسل إشارة من الذاكرة عبر PowerShell Direct. يطابق المضيف هوية التجربة ورقم القص والنقطة قبل تنفيذ `Stop-VM -TurnOff` على الضيف الذي أنشأه. تتكون الدورة من **20 فصلًا**. يجري التحقق بعد كل إقلاع من هوية الوحدة وتغيّر وقت الإقلاع وأسماء الملفات وبصماتها وبصمة المقدمة المتبقية. تسجَّل البصمات قبل فتح الـjournal للتحقق من سلسلة سجلاته. بعد نجاح التحقق فقط، يستأنف العامل بالمحرك المشترك ثم تُقارن النتائج النهائية مرة أخرى. [سلوك فصل طاقة الضيف لدى Microsoft](https://learn.microsoft.com/en-us/powershell/module/hyper-v/stop-vm)

## المساحة والنتائج

يجري المشغّل تجربتي القياس على ZIP وZIP64 قبل حالات فصل الطاقة. يقرأ طول الأرشيف وتخصيصه والمساحة الحرة على وحدة البيانات في ثلاث لحظات أثناء أول قص. يعلن الـCLI عن النقطة وينتظر الإذن بالمتابعة عبر قناتي الإدخال والإخراج في الذاكرة. يأخذ مراقب منفصل القياسات من خصائص الملف والوحدة.

| العينة في `*-space.json` | توقيت القياس |
| --- | --- |
| `before` | بعد نشر الملف الأول واكتمال المزامنة وقبل تقصير الأرشيف. |
| `afterEof` | بعد تقصير الأرشيف وقبل طلب خفض التخصيص. |
| `after` | بعد خفض التخصيص ومزامنة المصدر، وقبل تسجيل القص واستخراج الملف التالي. |

يستخدم المحرك المشترك `SetFileInformationByHandle(FileAllocationInfo)` لطلب تخصيص يساوي طول الأرشيف المقصوص، ويتحقق من بقاء الطول صحيحًا ومن مقدار التخصيص بوحدات 4096 بايت. يجري المحرك الطلب على مقبض المصدر المفتوح والمقفول نفسه. عند الاستئناف من قص سبق تسجيله في نظام الملفات وبقي سجلّه معلّقًا، يعيد العامل طلب خفض التخصيص قبل تسجيل القص. تتطلب حملة فصل الطاقة انخفاض تخصيص الملف وارتفاع المساحة الحرة في الصيغتين. [تحديد تخصيص الملف في Windows](https://learn.microsoft.com/en-us/windows/win32/api/winbase/ns-winbase-file_allocation_info)

يتضمن ملف القياس الفروق التالية بالبايت.

- `allocatedReleased` هو انخفاض `FILE_STANDARD_INFO.AllocationSize` للأرشيف على NTFS.
- `volumeFreeDelta` هو ارتفاع المساحة الحرة المرصودة على وحدة NTFS.
- `logicalReleased` هو انخفاض طول الأرشيف.

يخص قياس المساحة وحدة NTFS داخل الضيف. يُحفظ `*-cold.json` للمقارنة قبل الاستئناف، و`*-final.json` بعده. يُكتب `completed.json` بعد نجاح كل الحالات. عند فصل الضيف يبقى المضيف ومتحكم التخزين الفعلي عاملين. تسجّل كل حملة إصدار الضيف وبروتوكول المزامنة الذي اختبرته. [تعريف AllocationSize](https://learn.microsoft.com/en-us/windows/win32/api/winbase/ns-winbase-file_standard_info)

يمكن اختبار المقارنات محليًا باستخدام `python -B lab/ntfs/test_oracle.py`. هذا يفحص توقعات البصمات والسجلات فقط.
## ZIP وZIP64 المقسّمان على NTFS

يشغّل خيار `-SplitZip` نسخة Release من CLI بخاصية البناء `windows-ntfs-split-zip`. يولّد المختبر ZIP وZIP64 غير مشفّرين، كل منهما بثلاثة أجزاء، ويبدأ من `source.zip.002`. يمتد أحد الملفين عبر الجزأين الثاني والثالث. يستخدم المختبر نفس الحساب العادي وقرص البيانات المعزول.

```powershell
.\lab\ntfs\run-evaluation.ps1 -SplitZip
```

يفصل المضيف طاقة الضيف عند ست نقاط لكل قص من قصّين لكل صيغة. عند `Published` و`BeforeTruncate` يكون الملف منشورًا والـjournal متزامنًا، والمصدر عند طول القص السابق. عند `PartTruncated` قد يبقى طول أول جزء تأثر بالقص عند قيمته القديمة أو يظهر بالطول الجديد. عند `PartSynced` يكون تخصيصه الجديد مثبتًا، وباقي القص لم يبدأ. عند `CutSynced` تصل الأجزاء إلى أطوالها المستهدفة، ويظل سجل النشر معلّقًا. عند `CutRecorded` يسجّل الـjournal القص المثبت. بعد كل إقلاع يقارن المختبر طول كل جزء وتخصيصه وبصمته، والملفات المنشورة، وحالة الـjournal. يحفظ نسخة السجل التي طابقت بصمة العامل، ثم يستأنف ويقارن البصمات النهائية.

يقرأ المختبر تخصيص كل جزء والمساحة الحرة على وحدة NTFS قبل كل قص، وبعد تقصير أول جزء تأثر به، وبعد مزامنة القص كله وقبل متابعة الاستخراج. يسجّل القياسات بالبايت في `cut-space.csv` والقراءات لكل جزء في `*-space.json`. تظل صورة ويندوز الرسمية محفوظة ويبقى المضيف تحت الطاقة أثناء فصل الضيف.

### نتيجة المصفوفة الكاملة في 4 ديسمبر 2026

اجتاز ملف Release المضمّن في الحزمة المحمولة **24 حالة فصل طاقة** على Windows Server 2025 Evaluation. نفّذ حساب `ArcSafeWorker` العادي ست نقاط فصل لكل قص من قصّين لـZIP وست نقاط لكل قص من قصّين لـZIP64. بعد كل إقلاع طابقت أطوال الأجزاء وتخصيصها وبصماتها والملفات المنشورة القيم المسموح بها عند نقطة الفصل. قرأ المحرك الـJournal وتحقق من كل دفعة، وطابقت بصمة نسخة السجل المحفوظة قراءة العامل. نجح الاستئناف وتطابقت بصمتا المخرجين في الحالات كلها، وبقيت أسماء الأجزاء بأطوال وتخصيص صفريين بعد الاكتمال. تتضمن عينة ZIP64 سجلات وأحجام ZIP64 حقيقية مع ملفات صغيرة. [بصمات الإقلاعات](results/2026-12-04-split-zip-matrix/boot-hashes.csv) · [بصمة ملف Release](results/2026-12-04-split-zip-matrix/environment.json) · [الأدلة ونسخ Journal](results/2026-12-04-split-zip-matrix)

| الصيغة | القص | تخصيص الأجزاء قبل ← بعد | المساحة الحرة التي زادت داخل NTFS |
| --- | ---: | ---: | ---: |
| ZIP | 1 | 4,198,400 ← 2,101,248 بايت | 2,097,152 بايت |
| ZIP | 2 | 2,101,248 ← 0 بايت | 2,101,248 بايت |
| ZIP64 | 1 | 4,198,400 ← 2,101,248 بايت | 2,097,152 بايت |
| ZIP64 | 2 | 2,101,248 ← 0 بايت | 2,101,248 بايت |

أُخذت قراءات ما بعد القص قبل تسجيل القص ومتابعة الاستخراج. لم يخفض تغيير نهاية الملف وحده تخصيص الأجزاء في أي من القراءات الأربع. وفّر خفض التخصيص والمزامنة الزيادة المقاسة في المساحة الحرة. [القراءات لكل قص](results/2026-12-04-split-zip-matrix/cut-space.csv) · [بصمات ملفات الأدلة](results/2026-12-04-split-zip-matrix/SHA256SUMS)

### تشغيل الواجهة المحمولة عند القص الثاني

يفتح خيار `-GuiSplit` الحزمة المحمولة `target/portable-split-ntfs/ArcSafe-Windows-x64.zip` ويتحقق من بصمتي ملفيها التنفيذيين داخل الضيف. تتطلب شاشة الضيف ملفي Mesa المعزولين الموجودين في مختبر العرض السابق تحت `target/gui-hyperv/mesa/x64`. يبني الأمر التالي مراقب المختبر فقط من موجه MSVC ‏x64.

```powershell
New-Item -ItemType Directory -Force target/gui-split-tools | Out-Null
cl.exe /nologo /W4 /WX /O2 /MT /Fo:target/gui-split-tools/gui-breakpoint.obj /Fe:target/gui-split-tools/gui-breakpoint.exe lab/ntfs/gui-breakpoint.c /link /SUBSYSTEM:WINDOWS /ENTRY:wmainCRTStartup
.\lab\ntfs\run-evaluation.ps1 -GuiSplit
```

يبدأ الاستخراج من الواجهة في الجلسة الأساسية للضيف قبل إيقافه. يوقف مراقب ويندوز عملية الواجهة مؤقتًا عند طلب خفض تخصيص الجزء الثاني إلى صفر، بعد أن يصبح طول الجزء صفرًا ويظل تخصيصه قائمًا. يحتفظ المختبر بالـVHDX الخاص بالبيانات ويعيد إقلاع الضيف. يتحقق من البصمات وحالة السجل قبل فتح الواجهة لاستئناف العملية. تظهر خطوات كل حالة في `gui-state.json`، ويشير `target/ntfs-gui-split-last-run.txt` إلى مجلدها. [سلوك أحداث مصحّح ويندوز](https://learn.microsoft.com/en-us/windows/win32/debug/writing-the-debugger-s-main-loop)

### الجولة الأولية للقص الأول في 4 ديسمبر 2026

اجتاز مرشح Release النهائي حالات الفصل الأربع على Windows Server 2025 Evaluation بحساب `ArcSafeWorker` العادي. اختار المختبر الجزء الثاني من ZIP غير مشفّر مولّد. بعد كل إقلاع طابقت بصمة `sub/b.bin` وبصمات الأجزاء الثلاثة المراجع، وطابقت بصمة نسخة الـjournal قراءة العامل. فتح المحرك السجل وتحقق من حالته ومن الملفات، ثم استأنف الاستخراج وطابقت بصمتا الملفين النهائيين المراجع. انتهى كل سجل بحالة مكتملة وملفين من ملفين. ظلت الأجزاء الثلاثة موجودة بأطوال صفرية بعد الاستئناف. [بصمات كل إقلاع](results/2026-12-04-split-zip/boot-hashes.csv) · [الأدلة قبل الاستئناف وبعده ونسخ الـjournal](results/2026-12-04-split-zip/split-zip) · [بصمة بناء Release](results/2026-12-04-split-zip/environment.json)

| نقطة فصل الطاقة | `.001` | `.002` | `.003` | حالة الـjournal بعد الإقلاع |
| --- | ---: | ---: | ---: | --- |
| `PartTruncated` | 1,572,864 | 1,572,864 | 0 | سجل نشر معلّق |
| `PartSynced` | 1,572,864 | 1,572,864 | 0 | سجل نشر معلّق |
| `CutSynced` | 1,572,864 | 524,323 | 0 | سجل نشر معلّق |
| `CutRecorded` | 1,572,864 | 524,323 | 0 | الملف الأول مكتمل والقص مسجّل |

كل الأطوال بالبايت. انخفض مجموع تخصيص الأجزاء في القص الأول من **4,198,400** إلى **2,101,248** بايت وزادت المساحة الحرة المقاسة من **4,246,421,504** إلى **4,248,518,656** بايت. الفرقان **2,097,152** بايت، وأُخِذ القياس قبل استخراج الملف التالي. عند تقصير الجزء الأخير وقبل خفض تخصيصه بقي عدّا التخصيص والمساحة الحرة عند قيمتيهما قبل القص. نطاق الحملة هو القص الأول لعينة ZIP ذات ثلاثة أجزاء داخل Hyper‑V. [قياس المساحة](results/2026-12-04-split-zip/first-cut-space.csv) · [قراءات الأجزاء منفردة](results/2026-12-04-split-zip/split-zip/0-1-Measure-space.json) · [بصمات ملفات الأدلة](results/2026-12-04-split-zip/SHA256SUMS)

## ZIP وZIP64 بنمط PKWARE على NTFS

يشغّل خيار `-ZipDisks` مختبر Max-Space لنمط PKWARE. يولّد المختبر مجموعتين لكل منهما `.z01` و`.z02` وملف `.zip` أخير. تتضمن عينة ZIP64 محدد موقع ونهاية ZIP64 فعليين وحقولًا موسعة لإزاحة الرأس المحلي ورقم قرصه. يختار الحساب العادي `.z02` في كل حالة. يتطلب Max-Space وجود دليل الأرشيف وسجلات نهايته في ملف `.zip` الأخير.

```powershell
.\lab\ntfs\run-evaluation.ps1 -ZipDisks
```

يطبّق المختبر ست نقاط فصل عند كل قص، ويقارن الأطوال والتخصيص وبصمات SHA‑256 للملفات المنشورة والأجزاء المتبقية وحالة الـJournal بعد الإقلاع. يستأنف الاستخراج ويقارن المخرجات النهائية ويحفظ نسخ السجل. يقيس كل قص في تجربة مستقلة على نفس وحدة NTFS ويقارن انخفاض تخصيص ملفات المصدر بالزيادة المباشرة في المساحة الحرة. يحدد `target/ntfs-zip-disks-last-run.txt` مجلد الحملة.

لاختبار ملف Release جاهز، مرّر مساره صراحة إلى المختبر من PowerShell بصلاحيات مسؤول Hyper‑V. الاستخراج والتحقق والاستئناف داخل الضيف تعمل بحساب عادي.

```powershell
.\lab\ntfs\run.ps1 -EvaluationFirstBoot -ZipDisks -BaseVhdx $image -CliPath $releaseCli
```

### إعادة التحقق لبناء المرحلة 12 في 14 ديسمبر 2026

اجتاز بناء Release المرشح للـCLI 24 حالة فصل طاقة للضيف على Windows Server 2025 Evaluation. شمل الاختبار ZIP وZIP64، وقصّين لكل صيغة، وست نقاط فصل لكل قص. بعد كل إقلاع تحقق المختبر من بصمات الأجزاء الباقية والملفات المنشورة وحالة الـJournal. طابقت المخرجات النهائية المراجع بعد كل استئناف واكتمل السجل دون قص معلّق. ظلّ المضيف وقرصه الفعلي تحت الطاقة. بعد تفعيل ميزة البناء افتراضيًا، أُعيد بناء الحزمة المحمولة واجتاز ملف CLI فيها اختبار الاستخراج والاستئناف والتحقق على NTFS. [بصمات الإقلاعات](results/2026-12-14-stage12/boot-hashes.csv) · [بصمة بناء المختبر](results/2026-12-14-stage12/environment.json) · [عينات السجل وأدلة ZIP](results/2026-12-14-stage12/disk-zip) · [عينات السجل وأدلة ZIP64](results/2026-12-14-stage12/disk-zip64)

| الصيغة | زيادة المساحة الحرة بعد القص الأول | زيادة المساحة الحرة بعد القص الثاني |
| --- | ---: | ---: |
| PKWARE ZIP | 2,097,152 بايت | 2,101,248 بايت |
| PKWARE ZIP64 | 2,097,152 بايت | 2,101,248 بايت |

كانت زيادة المساحة الحرة مساوية لانخفاض التخصيص في كل قياس، وسبق القياس استخراج الملف التالي. بقي تغيير نهاية الملف وحده دون فرق في المساحة الحرة في هذه العينات. [قياسات التخصيص والمساحة الحرة](results/2026-12-14-stage12/cut-space.csv) · [بصمات ملفات الأدلة](results/2026-12-14-stage12/SHA256SUMS)

## تجربة 7z Solid في 14 ديسمبر 2026

أنشأ 7-Zip 26.06 عينة LZMA2 من أربع ملفات غير مشفّرة موزّعة على كتلتين Solid. اختبر Release CLI على Windows Server 2025 Evaluation بحساب عادي داخل Hyper-V. شملت الحالات نقطة بعد نشر أول ملف من الكتلة، ونقطة بعد نشر الملف الأخير، ونقاط ما قبل القص وبعد تقصير الملف وبعد مزامنة خفض التخصيص وبعد تسجيل القص. بعد كل إقلاع تحقق المختبر من بادئة 7z والملفات المنشورة والـJournal، ثم استأنف وطابق بصمات الملفات الأربعة. اجتازت الحالات الـ12. أعيدت حالة النشر الأول للكتلة الأولى بعد إصلاح خيار مفقود في أداة التحقق. طابقت أدلة الإقلاع في المحاولة الأولى، وأثبتت الإعادة الاستئناف أيضًا. ظلّ المضيف والتخزين الفعلي تحت الطاقة. [بصمات الإقلاعات](results/2026-12-14-stage13/boot-hashes.csv) · [نسخ الـJournal والتحقق منها](results/2026-12-14-stage13/solid-7z) · [بصمات ملفات الأدلة](results/2026-12-14-stage13/SHA256SUMS)

| القص | تخصيص المصدر قبله | التخصيص بعد المزامنة | زيادة المساحة الحرة |
| --- | ---: | ---: | ---: |
| بعد الكتلة الأخيرة في الأرشيف | 4,198,400 | 2,101,248 | 2,097,152 |
| بعد الكتلة الأولى في الأرشيف | 2,101,248 | 4,096 | 2,097,152 |

كل القيم بالبايت. بقي التخصيص عند قيمته السابقة بعد تقصير نهاية الملف وحدها. بعد طلب خفض التخصيص ومزامنته، زادت المساحة الحرة قبل بدء استخراج الكتلة التالية. وصل طول المصدر إلى 32 بايت بعد القص الثاني. [قياسات NTFS](results/2026-12-14-stage13/cut-space.csv)

لإعادة التجربة، مرّر مساري Release CLI و7-Zip للمختبر بصلاحيات مسؤول Hyper-V. يشتغل ArcSafe داخل الضيف بحساب عادي.

```powershell
.\lab\ntfs\run.ps1 -BaseVhdx $image -EvaluationFirstBoot -CliPath $releaseCli -SevenZipTool $sevenZip
```

## نتيجة إصدار ويندوز المحمول في 3 ديسمبر 2026

شغّل الحساب العادي `ArcSafeWorker` ملف Release الموزّع. طابقت بصمته في الضيف بصمته على المضيف. نجحت الإقلاعات العشرة لكل صيغة عبر نقطتي قص وخمس لحظات فصل لكل نقطة. تحقق المضيف من أسماء الملفات المنشورة وبصماتها ومقدمة الأرشيف بعد كل إقلاع، وفحص المحرك تسلسل الـjournal، ثم استأنف الـCLI بالطريقة العادية. تطابقت بصمات الملفات النهائية في الحالات العشرين. عند الحالة `Truncated` قد يعيد NTFS الطول السابق أو الجديد، وتقارن أداة الفحص البصمة بالمرجع الخاص بالطول المرصود. [بصمات الإقلاعات](results/2026-12-03-release/boot-hashes.csv) · [الأدلة الخام قبل الاستئناف وبعده](results/2026-12-03-release/evidence.zip)

| الصيغة | التخصيص قبل القص | بعد تقصير الملف فقط | بعد خفض التخصيص والمزامنة | الزيادة في المساحة الحرة |
| --- | ---: | ---: | ---: | ---: |
| ZIP | 4,198,400 | 4,198,400 | 2,101,248 | 2,097,152 |
| ZIP64 | 4,198,400 | 4,198,400 | 2,101,248 | 2,097,152 |

جميع القيم بالبايت، والقياس الأخير يسبق استخراج الملف التالي. فصل Hyper‑V طاقة الضيف مع بقاء المضيف ووسيط التخزين الفعلي تحت الطاقة. [قراءات المساحة الحرة والتخصيص](results/2026-12-03-release/first-cut-space.csv)

## فصل طاقة الضيف والاستئناف من الواجهة المحمولة في 3 ديسمبر 2026

شُغّل `arcsafe-gui.exe` من حزمة ويندوز المحمولة داخل ضيفي Hyper‑V معزولين بحساب `ArcSafeWorker`. تطابقت بصمة الملف التنفيذي في الضيفين مع الحزمة. استخدم الضيفان Mesa 26.2.8 للعرض البرمجي لأن برنامج العرض الافتراضي لم يوفر OpenGL 2.0. بدأ الاستخراج والاستئناف من الواجهة. فحص الـCLI حالة الـjournal من دون تعديلها، وقارن المضيف بصمات SHA-256 بالمراجع التي ولّدها قبل الاختبار.

لكل صيغة، فصل Hyper‑V طاقة الضيف بعد تسجيل القص الأول، والملف الثاني ما زال في مجلد التجهيز. بعد الإقلاع من قرص نظام تفاضلي جديد مع قرص بيانات NTFS نفسه، طابقت بصمتا `sub/b.bin` والجزء المتبقي من الأرشيف المرجع. تحقق المحرك من تسلسل الـjournal وسجّل 1 من 2 بلا قص معلّق. بعد الاستئناف من الواجهة، طابقت بصمتا الملفين المرجع، وأصبح السجل مكتملًا بطول نهائي للأرشيف صفر بايت.

| الصيغة | طول الأرشيف بعد الإقلاع | حالة السجل بعد الإقلاع | حالة السجل النهائية |
| --- | ---: | --- | --- |
| ZIP | 1,565,486 بايت | 1 من 2 | 2 من 2 |
| ZIP64 | 1,565,506 بايت | 1 من 2 | 2 من 2 |

حُفظت أوقات الفصل والإقلاع، والبصمات المرجعية والمرصودة، وبصمة الـjournal وحالته التي تحقق منها المحرك. الأدلة المحفوظة للـjournal هي البصمة والحالة المقروءة عند كل نقطة. بعد اكتمال التحقق من ZIP رفض Hyper‑V الإغلاق العادي، فأُجريت حالة ZIP64 في ضيف مستقل. بقي المضيف ووسيط التخزين الفعلي تحت الطاقة. [البصمات وحالات السجل](results/2026-12-03-gui/hashes-and-journal.csv) · [أدلة ZIP](results/2026-12-03-gui/zip) · [أدلة ZIP64](results/2026-12-03-gui/zip64) · [بصمات الحزمة والواجهة](results/2026-12-03-gui/release-sha256.txt)

## Max-Space في واجهة أوبسيديان على NTFS المحلي في 3 ديسمبر 2026

شغّل الاختبار ملف `arcsafe-gui.exe` من حزمة ويندوز المحمولة النهائية. أُجري الفحص والاستخراج والاستئناف على ZIP من الواجهة الإنجليزية وعلى ZIP64 من العربية. اختير Max-Space صراحة لكل عملية، وظهر Safe محددًا عند بدء الواجهة. لكل عينة ملف Stored وآخر Deflate. تشمل عينة ZIP64 سجلات ZIP64 فعلية مع بيانات صغيرة.

وُضع ملف تجريبي باسم الوجهة الثانية داخل مجلد الاختبار كي يتوقف الاستخراج بعد إتمام القص الأول. أظهر الـjournal ملفًا مكتملًا من اثنين وسجل `Staged` للملف الثاني. قبل الاستئناف، طابقت بصمتا SHA-256 للملف المنشور `sub/b.bin` وللجزء المتبقي من الأرشيف المرجع. بعد نقل ملف التعارض، استؤنف الاستخراج من الواجهة وطابقت بصمتا الملفين النهائيين المرجع. سجّل الـjournal اكتمال الملفين بلا سجل معلّق وبطول نهائي للأرشيف صفر بايت.

| الصيغة | طول المصدر بعد أول قص | تخصيص NTFS قبل القص ← بعده | الزيادة المرصودة في المساحة الحرة عند القص |
| --- | ---: | ---: | ---: |
| ZIP | 2,097,187 بايت | 4,198,400 ← 2,101,248 بايت | 2,097,152 بايت |
| ZIP64 | 2,097,207 بايت | 4,198,400 ← 2,101,248 بايت | 2,097,152 بايت |

انخفض تخصيص المصدر 2,097,152 بايت في كل عينة. قرأ المراقب تخصيص الملف وعدّاد المساحة الحرة في استدعاءين متتاليين، وتحرك عدّاد الوحدة المشتركة أيضًا بعد التوقف. يضم CSV القراءات قبل القص وعنده وبعد التوقف. غطّى هذا الاختبار التوقف عند تعارض وجهة والاستئناف على المضيف. نتائج فصل طاقة الضيف موثقة في القسم السابق. [قراءات المساحة](results/2026-12-03-obsidian/first-cut-space.csv) · [بصمات الإصدار](results/2026-12-03-obsidian/release-sha256.txt)

حُفظت نسختا الـjournal النهائيتان حرفيًا، واستُعيدت نسختا أول قص من بادئة السجلين النهائيين عند حدود سجل كاملة. طابقت بصمة كل نسخة مستعادة بصمة الـjournal المقاسة قبل الاستئناف. تحتوي السجلات على مسارات مجلد الاختبار الأصلية، ويضم كل مجلد أدلة حالات السجل وبصمات الملفات والأرشيف قبل الاستئناف وبعده. [أدلة ZIP](results/2026-12-03-obsidian/zip) · [أدلة ZIP64](results/2026-12-03-obsidian/zip64)

## نتائج 2 ديسمبر 2026

في دورة واحدة على Windows Server 2025 Evaluation، تطابقت بصمات الملفات المنشورة وبصمة الأرشيف المتبقي وحالة الـjournal في الإقلاعات العشرين. واكتمل الاستئناف في كل حالة. يتضمن السجل أدناه بصمة كل ملف منشور والجزء المتبقي والـjournal لكل إقلاع. [بصمات الإقلاعات](results/2026-12-02/boot-hashes.csv) · [الأدلة الخام والأرشيفان المرجعيان](results/2026-12-02/evidence.zip)

عند أول قص متزامن، نقص الطول المنطقي بمقدار 2,097,959 بايت لـ ZIP و2,098,103 بايت لـ ZIP64. بقي تخصيص NTFS عند 4,198,400 بايت لكل أرشيف وبقي فرق المساحة الحرة صفرًا. أُخذ القياس قبل كتابة سجل القص وأثناء بقاء مقبض الأرشيف مفتوحًا. بقي Max-Space معطّلًا في الإصدار العادي. [قياسات أول قص](results/2026-12-02/first-cut-space.csv)

### طلب خفض التخصيص بعد القص

في تجربة ثانية على Windows Server 2025 Evaluation، قسنا المساحة قبل بدء استخراج الملف التالي بينما ظلّ قفل الأرشيف قائمًا. بعد تغيير نهاية الملف وحدها، بقي التخصيص عند 4,198,400 بايت وبقيت المساحة الحرة عند قيمتها السابقة في الصيغتين. بعد طلب خفض التخصيص ومزامنة الملف، عادت 512 وحدة تخصيص بحجم 4096 بايت إلى المساحة الحرة في كل تجربة. يقيس العمود الأخير المساحة المتاحة للكتابة داخل وحدة NTFS في الضيف.

| الصيغة | الطول بعد أول قص بالبايت | التخصيص بعد طلب الخفض بالبايت | الزيادة في المساحة الحرة بالبايت |
| --- | ---: | ---: | ---: |
| ZIP | 2,097,187 | 2,101,248 | 2,097,152 |
| ZIP64 | 2,097,207 | 2,101,248 | 2,097,152 |

أعدنا الحالات العشرين بالطريقة الجديدة على قرص البيانات نفسه. في عشرة إقلاعات لكل صيغة، تطابقت أسماء الملفات المنشورة وبصماتها وبصمة مقدمة الأرشيف مع المراجع المحفوظة على المضيف. تحقق المحرك من حالة الـjournal قبل الاستئناف، واكتملت الملفات ببصماتها المتوقعة في الحالات العشرين. يسجل CSV بصمات كل إقلاع قبل الاستئناف، وتتضمن الحزمة القياسات الثلاث والأدلة النهائية لكل حالة. [قياس أول قص](results/2026-12-02-allocation/first-cut-space.csv) · [بصمات الإقلاعات العشرين](results/2026-12-02-allocation/boot-hashes.csv) · [الأدلة الخام](results/2026-12-02-allocation/evidence.zip)

## نتائج الحساب العادي في 3 ديسمبر 2026

في أول دورة كاملة تخطّى عامل المختبر مزامنة بيانات الأرشيف بعد نسخه إلى الضيف. اجتازت 14 حالة التحقق. في الحالات الست الباقية، بعد `Published` أو `BeforeTruncate` أو `Truncated` في القص الأول لكل صيغة، بقي اسم الملف المنشور وبصمته وظهر الـjournal، لكن بصمة المصدر بعد الإقلاع طابقت ملف أصفار بطول الأرشيف الأصلي. رفض المحرك الاستئناف في الحالات الست. تتضمن أدلة هذه الدورة البصمات وأوقات الإقلاع وأسباب الرفض. [أدلة الدورة الأولى](results/2026-12-03-standard-user/control-evidence.zip)

بعد مزامنة ملف المصدر بالحساب العادي، اجتازت الحالات العشر لكل صيغة التحقق بعد الإقلاع واكتمل استئنافها. طابقت الملفات المنشورة بأسمائها ومقدمة الأرشيف بصمات SHA-256 المرجعية في الحالات العشرين، وتحقق المحرك من سلسلة الـjournal وموضع القص. سجّلت الأدلة هوية `ArcSafeWorker` عند الفصل وبعد الإقلاع، وكانت امتيازاته `SeChangeNotifyPrivilege` و`SeIncreaseWorkingSetPrivilege`. [بصمات كل إقلاع](results/2026-12-03-standard-user/boot-hashes.csv) · [الأدلة الخام قبل الاستئناف وبعده](results/2026-12-03-standard-user/evidence.zip)

في تجربة أول قص لكل صيغة، انخفض تخصيص الأرشيف من 4,198,400 إلى 2,101,248 بايت، وزادت المساحة الحرة على NTFS بمقدار 2,097,152 بايت قبل استخراج الملف التالي. تنطبق نتيجة الثبات على قرص بيانات الضيف المحلي ومجلدات الاختبار القابلة للكتابة. [قياسات المساحة](results/2026-12-03-standard-user/first-cut-space.csv)

## Stage 27 — Advanced RAR

The local NTFS Release exercise covers generated RAR5 split Stored and compressed sets, multi-directory paths, sparse Stored RAR and fixed/adaptive streaming. It includes 29 process interruptions and a portable GUI Safe extraction. A follow-up passed 29 RAR5 hard-power-off cases in an offline Windows Server 2025 Hyper-V guest as ArcSafeWorker. All cold source and journal hashes and final output hashes were checked. Explicit opt-in remains in place for the stage 27 profiles; RAR4-specific guest tests remain pending. [Guest power-off results](results/stage27-powerloss-bb7abe94a15a47089958f1326a12fed8/README.md). [Results and reproduction](results/stage27-rar-ntfs-final/README.md)

## Stage 28 — Encrypted archives

The portable Release CLI passed 40 Hyper-V hard-power-off cases with generated AES-256 ZIP/ZIP64 archives, single and numbered split, containing Stored and Deflate members. Each layout reclaimed 3,100,672 source allocation bytes after the first recorded cut, 4,403,200 after the second and 5,603,328 after the third. The guest used an ordinary account. All cold and final journal and output hashes were verified, and wrong-password recovery was refused in the 36 cases with a remaining encrypted member. [Per-boot evidence and reproduction](results/stage28-powerloss-34b356f252064dad901427833efcebe1/README.md) · [Earlier process interruption evidence](results/stage28-encrypted-ntfs/README.md)

## Stage 29 — Compressed TAR

The local Release CLI passed all 52 generated cases of gzip, bzip2, XZ and Zstandard TAR using the experimental forward hole-punching profile, including 40 process terminations, torn journal recovery, source/output tamper refusals and restore. GUI preflight and Safe extraction also passed. A follow-up passed 44 real Hyper-V guest hard-power-off and resume cases with an ordinary account, covering multi-unit and single-unit archives. The first aligned range started at byte zero and the source allocation reclaimed after cold boot was 2,035,712 bytes for gzip, XZ and Zstandard and 2,064,384 bytes for bzip2. [Guest results and per-boot hashes](results/stage29-powerloss-5f96d01184ef46bea9be350c07557595/README.md) · [Local results and reproduction](results/stage29-compressed-tar-ntfs-release/README.md)


## Stage 32 — Windows filesystem qualification

The Release core has a separate ReFS EOF protocol, journal version 20 and full-width file identity. The eligible local ReFS profile passed 40 guest hard-offs for generated unencrypted single-volume ZIP and ZIP64, reverse extraction of one Deflate and one Stored regular member. The first synchronized cut released 4,194,304 source allocation bytes and the second released 4,198,400. ReFS volume reclamation can lag; planning grants no anticipated allocation credit. The default build retains Safe as default and refuses exFAT/FAT32 Max-Space because both lost the final published pathname across cold boot even after CutSynced and CutRecorded. The four additional diagnostics per FAT filesystem verified the retained prefix, staged payload and journal SHA-256. [Verification report](../../VERIFICATION_REPORT.md).

The harness uses the verified official local Windows Server evaluation VHDX and a fresh dedicated data VHD. Run the stage32 privileged wrapper from an elevated Windows PowerShell prompt with a generated 32-character run ID. Build the CLI with static CRT and the normal default features for ReFS. For FAT experimentation only, build with the explicit lab-fat-release feature and copy the resulting CLI to the corresponding lab candidate path. The FAT candidate must remain confined to generated fixtures and disposable disks. The wrapper records its tested binary SHA-256. The previous failed and corrected binaries were retained in target/stage32-refs-candidate, target/stage32-refs-recovery, target/stage32-fat-candidate and target/stage32-fat-recovery; generated records are linked below.

- [ReFS qualification index](results/stage32-powerloss-a0bd570f1c3d4eb79ac0834712cad97e/ReFS/boot-hashes.csv).
- [ReFS recorded cut measurements](results/stage32-powerloss-a0bd570f1c3d4eb79ac0834712cad97e/ReFS/recorded-cuts.csv).
- [exFAT failed cold boots](results/stage32-powerloss-9e95188d5fd7433b889fb6d77326617e/exFAT/cold-failures.csv).
- [FAT32 failed cold boots](results/stage32-powerloss-21916bbfd5974048867c7a0e5a15772f/FAT32/cold-failures.csv).
- [Normal portable CLI on host VHDs](results/stage32-filesystems-f1cbdf7613f2416eb6d22aa1a7390726/progress.json).
