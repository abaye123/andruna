//! The user's languages (ADR 0139): Windows' preferred UI languages
//! (Settings > Time & language > Language), in the user's order, as
//! Android locale tags.
//!
//! The list is the system locale list of the guest: the system server's
//! default locale list, and with it every app's `Configuration` locales,
//! `LocaleList.getDefault()`, `Locale.getDefault()` and resource selection.
//! It reaches the guest as two properties of every framework process:
//! [`LIST_PROPERTY`] (the whole list, which the system server makes its
//! default locale list) and `persist.sys.locale` (the first locale, which
//! the runtime's start-up passes to the VM as its default locale, as on a
//! phone). Andruna's own UI speaks the first language of the list that it
//! has strings for ([`crate::l10n::Lang::current`]).
//!
//! A change of Windows' languages while the framework runs ([`watch`])
//! reaches the system server as a `locales` control line ([`line`]): it
//! becomes the new default locale list, and running apps get it as a
//! configuration change.
//!
//! Development and tests can fix the list ([`TEST_ENV`], honored only with
//! a development or test data root): scripted app runs then see the same
//! locales on every PC. The fixed list goes into the guest the same way.

/// The property holding the comma-separated list (`LocaleList` syntax).
pub const LIST_PROPERTY: &str = "ro.andruna.locales";
/// The property the runtime reads its default locale from
/// (`AndroidRuntime`'s `readLocale`).
pub const DEFAULT_PROPERTY: &str = "persist.sys.locale";
/// The list when Windows names no language.
pub const FALLBACK: &str = "en-US";

/// Development and tests only: a comma-separated list of locales (for
/// example `en-US`) used in place of Windows' languages. sysd reads it at
/// start, and only with a development or test data root (`--root`); the
/// product always follows Windows.
pub const TEST_ENV: &str = "ANDRUNA_TEST_LOCALES";

/// The list [`set_fixed`] fixed for this process.
static FIXED: std::sync::OnceLock<Vec<String>> = std::sync::OnceLock::new();

/// The tags of a fixed list (`EN-us, iw` is `en-US, he`), made canonical
/// as Windows' languages are; `None` when it names no locale.
pub fn fixed_tags(list: &str) -> Option<Vec<String>> {
    let given: Vec<String> = list.split(',').map(|t| t.trim().to_string()).collect();
    if given.iter().all(|t| parts(t).is_none()) {
        return None;
    }
    Some(android_tags(&given, ""))
}

/// Fixes this sysd's locale list to `list` ([`fixed_tags`]) in place of
/// Windows' languages, for a development or test data root only
/// ([`TEST_ENV`]); the list fixed, or `None` when `list` names no locale
/// or a list was fixed already.
pub fn set_fixed(list: &str) -> Option<Vec<String>> {
    let tags = fixed_tags(list)?;
    FIXED.set(tags.clone()).ok()?;
    Some(tags)
}

/// The user's languages now, as Android locale tags (the fixed list in a
/// development or test sysd that has one, [`TEST_ENV`]).
pub fn current() -> Vec<String> {
    if let Some(fixed) = FIXED.get() {
        return fixed.clone();
    }
    android_tags(
        &crate::sys::preferred_ui_languages(),
        &crate::sys::user_locale_name(),
    )
}

/// The first of the user's languages: the locale of app labels.
pub fn first() -> String {
    current().swap_remove(0)
}

/// The properties that carry `tags` into a framework process.
pub fn properties(tags: &[String]) -> Vec<String> {
    let first = tags.first().map_or(FALLBACK, String::as_str);
    vec![
        format!("{LIST_PROPERTY}={}", tags.join(",")),
        format!("{DEFAULT_PROPERTY}={first}"),
    ]
}

/// The control line that carries `tags` into a running system server.
pub fn line(tags: &[String]) -> String {
    format!("locales {}\n", tags.join(","))
}

/// Calls `f` with the user's languages after each change of them in
/// Windows' settings (from the first call on; never with a fixed list).
/// They are registry values: the language list and the region's format
/// below `International`, the display language's order in `Desktop`.
pub fn watch(f: impl Fn(&[String]) + Send + 'static) {
    use windows::Win32::System::Registry::HKEY_CURRENT_USER;
    if FIXED.get().is_some() {
        return;
    }
    let mut last = current();
    if let Err(e) = crate::regwatch::watch(
        "locale-watch",
        &[
            (HKEY_CURRENT_USER, r"Control Panel\International"),
            (HKEY_CURRENT_USER, r"Control Panel\Desktop"),
        ],
        std::time::Duration::from_millis(500),
        move || {
            // Most changes of these keys are of other settings.
            if let Some(now) = changed(&mut last, current()) {
                f(now);
            }
        },
    ) {
        crate::warn!("locale_watch_failed", error = e);
    }
}

/// Takes the list read now; the list when it is not the last one.
fn changed(last: &mut Vec<String>, now: Vec<String>) -> Option<&[String]> {
    if *last == now {
        return None;
    }
    *last = now;
    Some(last)
}

/// A tag's parts: language, script and region (each canonical case, empty
/// when absent); `None` for a tag without a language.
fn parts(tag: &str) -> Option<(String, String, String)> {
    // A Windows locale name may carry a sort order (`de-DE_phoneb`).
    let tag = tag.split('_').next().unwrap_or("").trim();
    let mut sub = tag.split('-').filter(|s| !s.is_empty());
    let lang = sub.next()?.to_ascii_lowercase();
    if !(2..=8).contains(&lang.len()) || !lang.bytes().all(|b| b.is_ascii_alphabetic()) {
        return None;
    }
    // The legacy codes Java and Android resources still use.
    let lang = match lang.as_str() {
        "iw" => "he".to_string(),
        "in" => "id".to_string(),
        "ji" => "yi".to_string(),
        _ => lang,
    };
    let mut script = String::new();
    let mut region = String::new();
    for s in sub {
        if s.len() == 4 && script.is_empty() && region.is_empty() {
            let mut c = s.to_ascii_lowercase();
            c[..1].make_ascii_uppercase();
            script = c;
        } else if region.is_empty()
            && ((s.len() == 2 && s.bytes().all(|b| b.is_ascii_alphabetic()))
                || (s.len() == 3 && s.bytes().all(|b| b.is_ascii_digit())))
        {
            region = s.to_ascii_uppercase();
        }
        // Variants and extensions are dropped.
    }
    Some((lang, script, region))
}

/// Android locale tags for Windows' preferred UI languages `windows`, in
/// order. A language without a region takes the region of the user's
/// locale (`user_locale`, Settings > Region's format) when that locale is
/// in the same language: Windows lists Hebrew as `he`, a phone as `he-IL`.
/// Duplicates are dropped; an empty list is [`FALLBACK`].
pub fn android_tags(windows: &[String], user_locale: &str) -> Vec<String> {
    let user = parts(user_locale);
    let mut out: Vec<String> = Vec::new();
    for w in windows {
        let Some((lang, script, mut region)) = parts(w) else {
            continue;
        };
        if region.is_empty()
            && let Some((ul, us, ur)) = &user
            && *ul == lang
            && (script.is_empty() || us.is_empty() || *us == script)
        {
            region = ur.clone();
        }
        let mut tag = lang;
        for p in [&script, &region] {
            if !p.is_empty() {
                tag.push('-');
                tag.push_str(p);
            }
        }
        if !out.iter().any(|t| t.eq_ignore_ascii_case(&tag)) {
            out.push(tag);
        }
    }
    if out.is_empty() {
        out.push(FALLBACK.to_string());
    }
    out
}

/// The language of an Android locale tag (`he` for `he-IL` and `iw`).
pub fn language(tag: &str) -> String {
    parts(tag).map(|p| p.0).unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tags(w: &[&str], user: &str) -> Vec<String> {
        android_tags(&w.iter().map(|s| s.to_string()).collect::<Vec<_>>(), user)
    }

    #[test]
    fn hebrew_takes_the_region_of_the_user_locale() {
        assert_eq!(tags(&["he-IL", "en-US"], "en-US"), ["he-IL", "en-US"]);
        // The maintainer's PC: Hebrew first, display language English, the
        // format Hebrew (Israel).
        assert_eq!(tags(&["he", "en-US"], "he-IL"), ["he-IL", "en-US"]);
    }

    #[test]
    fn a_region_from_another_language_is_not_taken() {
        assert_eq!(tags(&["he", "en-US"], "en-US"), ["he", "en-US"]);
        assert_eq!(tags(&["fr", "de-DE"], "en-GB"), ["fr", "de-DE"]);
    }

    #[test]
    fn tags_are_canonical() {
        assert_eq!(
            tags(&["EN-us", "zh-hans-cn", "sr-Latn-RS", "es-419"], ""),
            ["en-US", "zh-Hans-CN", "sr-Latn-RS", "es-419"]
        );
        // A sort order suffix and the legacy codes.
        assert_eq!(
            tags(&["de-DE_phoneb", "iw", "in-ID", "ji"], "he-IL"),
            ["de-DE", "he-IL", "id-ID", "yi"]
        );
        // Windows' pseudo-locale.
        assert_eq!(tags(&["qps-ploc"], ""), ["qps-Ploc"]);
    }

    #[test]
    fn scripts_must_agree_to_take_a_region() {
        assert_eq!(tags(&["zh-Hant"], "zh-Hans-CN"), ["zh-Hant"]);
        assert_eq!(tags(&["zh-Hans"], "zh-Hans-CN"), ["zh-Hans-CN"]);
        assert_eq!(tags(&["sr"], "sr-Latn-RS"), ["sr-RS"]);
    }

    #[test]
    fn duplicates_and_junk_are_dropped_and_empty_falls_back() {
        assert_eq!(tags(&["he", "he-IL", ""], "he-IL"), ["he-IL"]);
        assert_eq!(tags(&["", "1x", "-"], "he-IL"), [FALLBACK]);
        assert_eq!(tags(&[], ""), [FALLBACK]);
    }

    #[test]
    fn properties_carry_the_list_and_its_first_locale() {
        let p = properties(&["he-IL".into(), "en-US".into()]);
        assert_eq!(
            p,
            ["ro.andruna.locales=he-IL,en-US", "persist.sys.locale=he-IL"]
        );
        assert_eq!(properties(&[])[1], "persist.sys.locale=en-US");
    }

    #[test]
    fn a_change_is_told_once() {
        let list = |s: &str| s.split(',').map(str::to_string).collect::<Vec<_>>();
        let mut last = list("he-IL,en-US");
        assert_eq!(changed(&mut last, list("he-IL,en-US")), None);
        let now = list("en-US,he-IL");
        assert_eq!(changed(&mut last, now.clone()), Some(&now[..]));
        assert_eq!(changed(&mut last, now.clone()), None);
        assert_eq!(line(&now), "locales en-US,he-IL\n");
    }

    #[test]
    fn a_fixed_list_is_canonical() {
        assert_eq!(fixed_tags("EN-us, iw-IL").unwrap(), ["en-US", "he-IL"]);
        assert_eq!(fixed_tags("en-US").unwrap(), ["en-US"]);
        assert_eq!(fixed_tags(" , 1x"), None);
        assert_eq!(fixed_tags(""), None);
    }

    #[test]
    fn languages() {
        assert_eq!(language("he-IL"), "he");
        assert_eq!(language("iw"), "he");
        assert_eq!(language("en-US"), "en");
        assert_eq!(language(""), "");
    }
}
