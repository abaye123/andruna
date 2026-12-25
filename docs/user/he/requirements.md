<div dir="rtl">

# דרישות מערכת

[English](../en/requirements.md) | [המדריך למשתמש](README.md)

| | דרישה |
| --- | --- |
| Windows | Windows 11 (גרסת build 22000 ומעלה). Windows 10 לא נתמכת; בגרסה ישנה יותר תוכנית ההתקנה נעצרת עם הודעה. |
| מעבד | 64 ביט: x64 (Intel או AMD) או ARM64. תוכנית התקנה אחת כוללת את שתיהן ומתקינה את מה שמתאים למעבד שלכם. מעבד x64 צריך את הוראות FSGSBASE, שיש בכל מעבד ש-Windows 11 תומכת בו; במחשב ישן יותר שהותקנה בו Windows 11 בכל זאת, ייתכן שאפליקציות לא ייפתחו. |
| חשבון | חשבון משתמש רגיל. לא צריך הרשאות מנהל; Andruna מותקנת רק למשתמש שלכם. |
| מקום בדיסק | כ-459 MB להורדת תוכנית ההתקנה, וכ-1 GB אחרי ההתקנה (x64: ‏1019 MB; ARM64 דומה, לא נמדד), רובם סביבת הריצה והמסגרת של Android שמוכנות למחשב שלכם בזמן ההתקנה. כל אפליקציה צריכה מקום לחבילה שלה ולקוד המהודר שלה, לעיתים קרובות פי שניים או שלושה מגודל ה-APK. תוכנית ההתקנה בודקת מראש שיש כ-2 GB פנויים. |
| זיכרון | לפחות 8 GB של RAM; מומלץ 16 GB אם רוצים להריץ כמה אפליקציות לצד תוכנות אחרות. מדידה על מחשב x64 עם אפליקציות בחלונות שלהן: השירות של Andruna יחד עם שירותי המערכת של Android השתמשו בכ-180 MB של זיכרון פרטי, וכל אפליקציה עם החלון שלה בעוד כ-200 עד 500 MB. כל תהליך של אפליקציה מקצה (commit) כ-300 עד 350 MB של זיכרון וירטואלי, שנספר מול ה-RAM יחד עם קובץ ההחלפה. זיכרון גרפי לא נכלל. |
| גרפיקה | מעבד גרפי עם Direct3D 11. אפליקציות Android מציירות דרך Direct3D 11 בחלונות שלהן. |
| דפי אינטרנט באפליקציות | Microsoft Edge WebView2 Runtime, שהוא חלק מ-Windows 11. |
| מיקרופון | לא חובה. אפליקציות מקליטות רק אחרי שאישרתם, ב-Andruna ובהגדרות הפרטיות של Windows. |
| אינטרנט | Andruna עצמה לא צריכה חיבור. אפליקציות שתתקינו אולי כן. |
| שפות | עברית ואנגלית. Andruna מתאימה את עצמה לשפת התצוגה של Windows, או לשפה שבוחרים בהגדרות. |

שום חלק של Andruna לא רץ עד שפותחים את Andruna או אפליקציה. אחרי שסוגרים
את אפליקציית Android האחרונה ואת האפליקציה Andruna, ואף אפליקציה לא עובדת
ברקע (למשל משמיעה מוזיקה), השירות של Andruna
ושירותי המערכת של Android ממשיכים לרוץ 45 שניות, כדי שאפליקציה שתיפתח
שוב תעלה מהר, ואז נעצרים מעצמם. כשמגיע זמן של התראת שעון או תזכורת
של אפליקציה, Windows מפעיל אותם שוב, לזמן שהאפליקציה צריכה.

<!-- Windows 11 check: installer/andruna.nsi (${AtLeastBuild} 22000).
Processor: installer/README.md; docs/spec/00-overview.md non-goals.
Per user: installer/README.md. Sizes: the signed installer of 0.1.0-alpha.6
from 64484c97 (installer 437.5 MiB,
x64 installed 971.5 MiB; ARM64 not
measured); app example Binary Eye (e2e.md "Times"). 2 GB: the installer's check, 655 + 1344 MB,
not a measurement. Commit charge: ADR 0143 and the 9909fbd candidate, as in the English page; quality-debt.md "Commit charge of
the managed heap". Memory: docs/plan/phase4/memory.md "Apps with a window" (2026-12-02,
x64, one app 345 to 377 MiB private working set in all). Earlier:
(2026-12-01, x64, one app without a window); 8 GB and 16 GB are proposals
from it. Graphics: ADR 0029, 0085. Background: ADR 0132 (45 s after the last app
and client; the system server stops with sysd); alarms: ADR 0234. -->

</div>
