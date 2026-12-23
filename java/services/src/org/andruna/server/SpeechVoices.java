package org.andruna.server;

import java.util.ArrayList;
import java.util.HashSet;
import java.util.List;
import java.util.Locale;
import java.util.Map;
import java.util.MissingResourceException;
import java.util.Set;
import java.util.TreeSet;

/**
 * The voices installed in Windows as Android's text to speech sees them
 * (ADR 0239): their names, and which of them speaks a language an app asks
 * for by its ISO 639-2/T and ISO 3166 alpha-3 codes. Plain Java, tested on
 * the host.
 *
 * <p>A voice speaks its own language and nothing else: a language without a
 * voice is LANG_MISSING_DATA when Windows offers a voice for it that is not
 * installed, else LANG_NOT_SUPPORTED. Another region of the language is
 * LANG_AVAILABLE, as on Android; variants are never told apart.
 */
final class SpeechVoices {
    // TextToSpeech's constants.
    static final int LANG_COUNTRY_AVAILABLE = 1;
    static final int LANG_AVAILABLE = 0;
    static final int LANG_MISSING_DATA = -1;
    static final int LANG_NOT_SUPPORTED = -2;

    /**
     * The languages Windows has voices to install for ("Supported languages
     * and voices" of its support pages, read on 2026-12-23), as
     * {@link #spoken} names them.
     */
    private static final Set<String> OFFERED = Set.of("ara", "bul", "cat", "ces", "cmn", "dan",
            "deu", "ell", "eng", "fin", "fra", "heb", "hin", "hrv", "hun", "ind", "ita", "jpn",
            "kor", "msa", "nld", "nor", "pol", "por", "ron", "rus", "slk", "slv", "spa", "swe",
            "tam", "tha", "tur", "vie", "yue");

    /** The bibliographic codes of ISO 639-2, as old apps may use them. */
    private static final Map<String, String> BIBLIOGRAPHIC = Map.of("chi", "zho", "cze", "ces",
            "dut", "nld", "fre", "fra", "ger", "deu", "gre", "ell", "may", "msa", "rum", "ron",
            "slo", "slk");

    /** One voice. */
    static final class Voice {
        /** Windows' id, for sysd. */
        final String id;
        /** Unique among the voices: what apps know it by. */
        final String name;
        final Locale locale;
        private final String mSpoken;
        private final String mCountry;

        private Voice(String id, String name, Locale locale) {
            this.id = id;
            this.name = name;
            this.locale = locale;
            mCountry = country(locale);
            mSpoken = spoken(language(locale), mCountry);
        }
    }

    final List<Voice> voices;
    /** Windows' default voice; null when there is none. */
    private final Voice mDefault;

    SpeechVoices(List<SpeechWire.Voice> installed, String defaultId) {
        List<Voice> out = new ArrayList<>();
        Set<String> names = new HashSet<>();
        Voice def = null;
        for (SpeechWire.Voice v : installed) {
            Locale l = Locale.forLanguageTag(v.language);
            if (language(l).isEmpty()) {
                // No app could ask for it.
                continue;
            }
            String name = v.name;
            for (int n = 2; !names.add(name); n++) {
                name = v.name + " " + n;
            }
            Voice voice = new Voice(v.id, name, l);
            out.add(voice);
            if (v.id.equals(defaultId)) {
                def = voice;
            }
        }
        voices = List.copyOf(out);
        mDefault = def;
    }

    /** ISO 639-2/T, or an empty string. */
    private static String language(Locale l) {
        try {
            return l.getISO3Language();
        } catch (MissingResourceException e) {
            return "";
        }
    }

    /** ISO 3166 alpha-3, or an empty string. */
    private static String country(Locale l) {
        try {
            return l.getISO3Country();
        } catch (MissingResourceException e) {
            return "";
        }
    }

    /**
     * The language a voice speaks: Chinese is written alike and spoken
     * differently, so Cantonese (Hong Kong and Macau) is not Mandarin; "no"
     * and "nb" are both what Windows' Norwegian voice speaks.
     */
    private static String spoken(String lang, String country) {
        String l = BIBLIOGRAPHIC.getOrDefault(lang, lang);
        return switch (l) {
            case "zho" -> country.equals("HKG") || country.equals("MAC") ? "yue" : "cmn";
            case "nob" -> "nor";
            default -> l;
        };
    }

    /** ISO 639-2/T of what an app gave, which may be ISO 639-1 ("en", "iw"). */
    private static String iso3Language(String s) {
        String l = s == null ? "" : s.toLowerCase(Locale.ROOT);
        return l.length() == 2 ? language(Locale.forLanguageTag(l)) : l;
    }

    /** ISO 3166 alpha-3 of what an app gave, which may be alpha-2. */
    private static String iso3Country(String s) {
        String c = s == null ? "" : s.toUpperCase(Locale.ROOT);
        return c.length() == 2 ? country(new Locale("", c)) : c;
    }

    /** TextToSpeech's answer for a language. */
    int availability(String lang, String country) {
        String c = iso3Country(country);
        String s = spoken(iso3Language(lang), c);
        boolean found = false;
        for (Voice v : voices) {
            if (v.mSpoken.equals(s)) {
                if (!c.isEmpty() && v.mCountry.equals(c)) {
                    return LANG_COUNTRY_AVAILABLE;
                }
                found = true;
            }
        }
        return found ? LANG_AVAILABLE
                : OFFERED.contains(s) ? LANG_MISSING_DATA : LANG_NOT_SUPPORTED;
    }

    /**
     * The voice for a language, or null without one. Of several: those of
     * the country asked for, else those of {@code system}'s (the user's
     * locale); of these, Windows' default voice, else its first.
     */
    Voice forLanguage(String lang, String country, Locale system) {
        String c = iso3Country(country);
        String s = spoken(iso3Language(lang), c);
        List<Voice> same = new ArrayList<>();
        for (Voice v : voices) {
            if (v.mSpoken.equals(s)) {
                same.add(v);
            }
        }
        List<Voice> there = in(same, c);
        if (there.isEmpty() && spoken(language(system), country(system)).equals(s)) {
            there = in(same, country(system));
        }
        List<Voice> from = there.isEmpty() ? same : there;
        return from.contains(mDefault) ? mDefault : from.isEmpty() ? null : from.get(0);
    }

    private static List<Voice> in(List<Voice> voices, String country) {
        List<Voice> out = new ArrayList<>();
        for (Voice v : voices) {
            if (!country.isEmpty() && v.mCountry.equals(country)) {
                out.add(v);
            }
        }
        return out;
    }

    /** The voice of that name, or null. */
    Voice named(String name) {
        for (Voice v : voices) {
            if (v.name.equals(name)) {
                return v;
            }
        }
        return null;
    }

    /** What ACTION_CHECK_TTS_DATA lists as available: "eng-USA" and so on. */
    ArrayList<String> availableData() {
        Set<String> out = new TreeSet<>();
        for (Voice v : voices) {
            String l = language(v.locale);
            out.add(v.mCountry.isEmpty() ? l : l + "-" + v.mCountry);
        }
        return new ArrayList<>(out);
    }

    /** And as unavailable: the languages Windows could install a voice for. */
    ArrayList<String> unavailableData() {
        Set<String> out = new TreeSet<>(OFFERED);
        for (Voice v : voices) {
            out.remove(v.mSpoken);
        }
        // As apps name Mandarin.
        if (out.remove("cmn")) {
            out.add("zho-CHN");
        }
        if (out.remove("yue")) {
            out.add("zho-HKG");
        }
        return new ArrayList<>(new TreeSet<>(out));
    }
}
