; Hebrew installer strings. Keep the keys in step with en-US.nsh.
; A string that starts with a Latin word (Andruna) starts with U+200F, the
; right-to-left mark, so Windows lays it out right to left.
LangString FinishRun ${LANG_HEBREW} "פתיחת Andruna"
LangString NeedsWindows11 ${LANG_HEBREW} "${U+200F}Andruna דורשת Windows 11. עדכנו את Windows והפעילו שוב את תוכנית ההתקנה."
LangString NoBuildForThisPC ${LANG_HEBREW} "תוכנית ההתקנה הזו לא כוללת את Andruna למעבד של המחשב הזה. הורידו את תוכנית ההתקנה המתאימה למחשב שלכם מאתר Andruna."
LangString PackageFileType ${LANG_HEBREW} "חבילת אפליקציית Android"
LangString InstallVerb ${LANG_HEBREW} "התקנה עם Andruna"
LangString RemoveDataQuestion ${LANG_HEBREW} "להסיר גם את אפליקציות Android שהתקנתם עם Andruna ואת הנתונים שלהן?$\r$\n$\r$\nבחרו 'לא' כדי לשמור אותן להתקנה הבאה של Andruna."
LangString PreparingRuntime ${LANG_HEBREW} "מכינים את סביבת ההרצה של Android..."
LangString PrepareRuntimeFailed ${LANG_HEBREW} "לא הצלחנו להכין עכשיו את סביבת ההרצה של Android. Andruna תכין אותה שוב כשהיא תופעל."
; $R0: MiB needed, $R1: the drive, $R2: MiB free.
LangString NotEnoughSpace ${LANG_HEBREW} "אין מספיק מקום פנוי בכונן $R1 כדי להתקין את Andruna: צריך בערך $R0 MB, ופנויים $R2 MB. שום דבר לא שונה.$\r$\n$\r$\nפנו מקום בכונן והפעילו שוב את תוכנית ההתקנה."
LangString InstallerRunning ${LANG_HEBREW} "תוכנית ההתקנה של Andruna כבר פועלת. המתינו שתסתיים, ואם צריך, הפעילו את זו שוב."
LangString RuntimeNoSpace ${LANG_HEBREW} "${U+200F}Andruna הותקנה, אבל הדיסק מלא מדי כדי להכין את סביבת ההרצה של Android, ולכן אפליקציות יפעלו לאט.$\r$\n$\r$\nפנו בערך 2 GB בכונן ופתחו את Andruna: היא תכין את סביבת ההרצה שוב. הפרטים נמצאים בקובץ %LOCALAPPDATA%\Andruna\logs\sysd.log."
LangString RuntimeNoMemory ${LANG_HEBREW} "${U+200F}Andruna הותקנה, אבל אין עכשיו מספיק זיכרון פנוי כדי להכין את סביבת ההרצה של Android, ולכן אפליקציות יפעלו לאט.$\r$\n$\r$\nסגרו כמה תוכניות ופתחו את Andruna: היא תכין את סביבת ההרצה שוב. הפרטים נמצאים בקובץ %LOCALAPPDATA%\Andruna\logs\sysd.log."
LangString FilesInUse ${LANG_HEBREW} "חלק מהקבצים של Andruna נמצאים בשימוש, ולכן היא לא עודכנה. הגרסה הקיימת ממשיכה לפעול.$\r$\n$\r$\nסגרו את Andruna ואת האפליקציות שלה ונסו שוב."
LangString TermsTitle ${LANG_HEBREW} "תנאי שימוש"
; The window title of the terms page (NSIS says "License Agreement" by default).
LangString ^LicenseSubCaption ${LANG_HEBREW} ": תנאי שימוש"
LangString TermsSubtitle ${LANG_HEBREW} "כדאי לקרוא מה Andruna שולחת לפני שמתקינים אותה."
LangString TermsTop ${LANG_HEBREW} "${U+200F}מה ש-Andruna, ו-microG שהיא מפעילה כברירת מחדל, שולחות באופן אוטומטי:"
LangString TermsBottom ${LANG_HEBREW} "אם אתם מסכימים לתנאים, בחרו 'אני מסכים' כדי להתקין את Andruna. אפשר לקרוא אותם שוב באפליקציה Andruna, בהגדרות, תחת 'אודות'."
