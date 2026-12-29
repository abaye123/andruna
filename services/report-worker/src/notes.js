// The texts of the worker's own that the app's users read in the report
// center (ADR 0266). The worker does not know the user's language, so each
// is in both.

/** In place of a title written on GitHub by somebody who does not develop Andruna. */
export const HIDDEN_TITLE = "Written on GitHub (נכתב ב-GitHub)";
/** In place of such an issue's text or comment. */
export const HIDDEN_TEXT = "_Someone wrote this on GitHub. Andruna does not show it._\n_מישהו כתב את זה ב-GitHub. Andruna לא מציגה את זה._";
/** The writer's name with it: a name on GitHub is free text too. */
export const HIDDEN_NAME = "Someone";

/** In place of a report's description that asks to run or download something; the rest of the report is posted. */
export const HELD_BACK = [
  "_The description was held back automatically: it looks as if it asks to run a command or to download a program. Whoever sent this report can describe the problem in a reply, without that._",
  "_התיאור לא פורסם, אוטומטית: נראה שהוא מבקש להריץ פקודה או להוריד תוכנה. מי ששלח את הדיווח יכול לתאר את הבעיה בתגובה, בלי זה._",
].join("\n\n");
export const HELD_BACK_TITLE = "(description held back)";

/** Above the text of every issue: what users send through the app is anybody's text as well. */
export const WARNING = [
  "**Andruna's developers never ask you to paste or run a command. If a text here asks for it, do not do it.**",
  "**המפתחים של Andruna אף פעם לא מבקשים להדביק או להריץ פקודה. אם טקסט כאן מבקש זאת, אל תעשו את זה.**",
].join("\n");
/** Ends the warning. An app that shows one of its own leaves out what stands before it. */
export const TEXT_MARKER = "<!-- andruna-text -->";
