# تجربة ArcSafe على Ubuntu 24.04 ‏x86_64

تخص هذه التعليمات بناء P17 المحلي من ArcSafe ‏1.0.0. الحزمة التجريبية غير موقعة. جُرّبت على Ubuntu 24.04.5 LTS مع ext4 محلي ونافذة X11 افتراضية. ابدأ بـSafe، وهو الوضع الافتراضي الذي يحتفظ بالأرشيف. استخدم حسابًا عاديًا لتشغيل البرنامج والاختبار.

## تشغيل الحزمة المحلية

تحتاج الواجهة إلى جلسة رسومية وOpenGL. لتوفير مكتبات التشغيل وأدوات الاختبار على Ubuntu، استخدم أوامر التهيئة التالية عند الحاجة.

```bash
sudo apt-get update
sudo apt-get install -y libgl1 libegl1 libgl1-mesa-dri libx11-6 libx11-xcb1 \
  libxkbcommon0 libxkbcommon-x11-0 libxi6 libxcursor1 libxrandr2 libwayland-client0 \
  fonts-dejavu-core python3 util-linux xvfb xauth x11-utils
```

ضع ملف الحزمة وملف بصمتها في مجلد جديد. شغّل الأوامر من هذا المجلد. تكشف قائمة البصمات اختلاف البايتات، ويجب أن تحصل عليها من مصدر تثق به.

```bash
sha256sum --check ArcSafe-P17-linux-x86_64.tar.gz.sha256
tar -xzf ArcSafe-P17-linux-x86_64.tar.gz
cd ArcSafe-P17-linux-x86_64
sha256sum --check SHA256SUMS
./arcsafe version
findmnt -n -o FSTYPE -T .
TMPDIR="$PWD" xvfb-run -a python3 linux_smoke.py . --require-ext4
```

يتطلب الاختبار الكامل مجلدًا محليًا على ext4 وفيه أكثر من 128 MiB متاحة. يولّد عينات ZIP داخل مجلد مؤقت ويحذف مجلد الاختبار عند الخروج. يتحقق من Safe والاختيار والاستئناف. يختبر القص على نسخ مؤقتة فقط، مع موافقة مستقلة للبدء والاستئناف. يُنهي عمليتَي اختبار تابعتين عند حدّين للقص. إذا حذفت `--require-ext4` على نظام ملفات آخر، يتجاوز اختبار القص ويطبع ذلك صراحة.

لفتح النافذة في جلسة سطح مكتب، شغّل `./arcsafe-gui` من مجلد الحزمة وأدخل مساري الأرشيف والإخراج في حقلي النص. تحقّق الاختبار الآلي من ظهور النافذة عبر Xvfb مع الرسم البرمجي. لم يشمل التفاعل اليدوي أو Wayland.

## تجربة Safe على ملف تختاره

استبدل مسار العينة بمسار ZIP موجود واختر مجلد إخراج وسجلًا جديدين. تعرض الخطة معلومات المساحة دون استخراج. يتيح `--select 'نصوص/'` حصر الاستخراج في مجلد داخل الأرشيف إذا وُجد.

```bash
archive="$HOME/Downloads/أرشيف.zip"
./arcsafe list "$archive" --json
./arcsafe plan "$archive" -o ./output --journal ./safe.journal
./arcsafe extract "$archive" -o ./output --journal ./safe.journal
./arcsafe status ./safe.journal --verify-json
```

إذا انقطع الاستخراج، اترك المصدر والناتج والسجل في أماكنها ثم استخدم `./arcsafe resume ./safe.journal`. قد يستهلك Max-Space المصدر نهائيًا. اختبار P17 يخصّ القص من النهاية على ext4 لملفات ZIP من نوع Stored وDeflate، مع رابط صلب واحد للمصدر ووحدة واحدة للمصدر والوجهة والسجل. لا تستخدم النسخة الوحيدة في تجارب القص. لا يشمل هذا التأهيل XFS أو Btrfs أو تفريغ نطاقات sparse.

## البناء من شجرة المشروع

من الجذر الذي يحتوي على `Cargo.lock`، وبعد توفير rustup وحزم التشغيل أعلاه، نفّذ ما يلي. يحتاج تنزيل الأدوات والاعتماديات إلى الشبكة في البناء الأول.

```bash
sudo apt-get install -y build-essential pkg-config libgl1-mesa-dev libx11-dev libxkbcommon-dev libwayland-dev
rustup toolchain install 1.100.0 --profile minimal
cargo +1.100.0 build --locked --release --workspace
TMPDIR="$PWD/target" xvfb-run -a python3 .github/scripts/linux_smoke.py target/release --require-ext4
```

يتوفر الملفان في `target/release/arcsafe` و`target/release/arcsafe-gui`. تُسجَّل إصدارات الاعتماديات ونتائج التحقق في `docs/arcsafe-progress/P17.md` ضمن المشروع.
