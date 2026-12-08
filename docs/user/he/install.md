<div dir="rtl">

# התקנה והסרה של Andruna

[English](../en/install.md) | [המדריך למשתמש](README.md)

## התקנה

1. הורידו את `Andruna-0.1.0-alpha.3-setup-arm64-x64.exe` מעמוד הגרסה. אותו קובץ
   מתאים גם למחשבי x64 וגם למחשבי ARM64.
2. לא חובה, אבל מומלץ: השוו את ה-SHA-256 של הקובץ לזה שמופיע בעמוד
   הגרסה. ב-PowerShell:
   `Get-FileHash .\Andruna-0.1.0-alpha.3-setup-arm64-x64.exe`
3. הפעילו את הקובץ. ייתכן ש-Windows תציג "Windows הגנה על המחשב שלך" או
   תציין מפרסם לא ידוע: Andruna חתומה באישור של הפרויקט עצמו,
   ש-Windows עדיין לא מזהה. אם ה-SHA-256 תאם, בחרו "מידע נוסף" ואז "הפעל
   בכל זאת".
4. תוכנית ההתקנה לא מבקשת הרשאות מנהל. היא מתקינה לתוך
   `%LOCALAPPDATA%\Programs\Andruna` ומציגה "מכינים את סביבת ההרצה של
   Android...": בשלב הזה Andruna מכינה את סביבת ההרצה של Android למחשב
   שלכם, וזה לוקח כמה שניות. אם השלב הזה נכשל, ההתקנה עדיין מסתיימת,
   ו-Andruna חוזרת עליו בפעם הבאה שהיא מופעלת.
5. בעמוד האחרון, "פתיחת Andruna" מפעילה את האפליקציה Andruna. אפשר למצוא
   אותה גם בתפריט התחל בשם "Andruna".

תוכנית ההתקנה גם משייכת ל-Andruna את קובצי החבילות של Android (`.apk`,
`.apks`, `.xapk`, `.apkm`); ראו [התקנת אפליקציית Android](installing-apps.md).

למנהלי מערכת: `/S` מתקין בלי ממשק.

## עדכון לגרסה חדשה

הפעילו את תוכנית ההתקנה של הגרסה החדשה. היא סוגרת את Andruna ואת
האפליקציות שרצות בה, מחליפה את קובצי התוכנה ושומרת את האפליקציות שהתקנתם
ואת הנתונים שלהן. הגרסה הזו לא מתעדכנת מעצמה.

## הסרה

1. פתחו את ההגדרות של Windows, אפליקציות, אפליקציות מותקנות.
2. מצאו את **Andruna**, פתחו את התפריט שלה (...) ובחרו "הסר התקנה".
3. Andruna שואלת: "להסיר גם את אפליקציות Android שהתקנתם עם Andruna ואת
   הנתונים שלהן?"
   - **לא** (ברירת המחדל) שומר את האפליקציות ואת הנתונים שלהן ב-
     `%LOCALAPPDATA%\Andruna`, להתקנה הבאה של Andruna.
   - **כן** מסיר גם אותן, יחד עם המפתחות שהאפליקציות שמרו במאגר המפתחות של
     Android (ב-TPM ובמאגר המפתחות של Windows).

ההסרה סוגרת את התהליכים של Andruna ומסירה את תיקיית התוכנה, את הקיצור
בתפריט התחל, את שיוך הקבצים, את הרישום להתראות, ואת הקיצורים בתפריט התחל
והרשומות ב"אפליקציות מותקנות" של אפליקציות Android (בלי Andruna הן לא
יכולות לפעול). הסרה בלי ממשק (`/S`) שומרת את האפליקציות ואת הנתונים שלהן.

בעיה ידועה: אם שמרתם את האפליקציות והתקנתם את Andruna שוב, הקיצורים שלהן
בתפריט התחל לא נוצרים מחדש. הן עדיין מופיעות בספרייה של Andruna.

<!-- Sources: installer/README.md "What the installer does" and "The runtime";
installer/lang/he-IL.nsh (FinishRun, PreparingRuntime, RemoveDataQuestion);
installer/andruna.nsi (default keeps data); docs/plan/phase4/e2e.md steps 1,
7, 8 and "Not done / not verified". The SmartScreen button names are
Windows' own Hebrew labels as the maintainer should verify on a Hebrew
Windows. The SHA-256 on the release page is an item of
docs/release/preview-checklist.md. -->

</div>
