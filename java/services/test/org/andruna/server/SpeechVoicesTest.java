package org.andruna.server;

import java.nio.charset.StandardCharsets;
import java.nio.file.Files;
import java.nio.file.Path;
import java.util.ArrayList;
import java.util.Arrays;
import java.util.HashMap;
import java.util.HexFormat;
import java.util.List;
import java.util.Locale;
import java.util.Map;
import java.util.Objects;

/**
 * Host test of {@link SpeechWire} against andruna-ipc's golden bytes
 * (crates/andruna-ipc/tests/golden/v1-speech-broker.txt), and of
 * {@link SpeechVoices} with no, one and several voices. Run by {@code python
 * java/services/build.py --test}; exits 1 on a failure.
 */
public final class SpeechVoicesTest {
    private static int sFailures;

    private static void check(boolean ok, String what) {
        if (!ok) {
            sFailures++;
            System.out.println("FAIL " + what);
        }
    }

    private static void same(Object want, Object have, String what) {
        check(Objects.equals(want, have), what + ": " + have + ", not " + want);
    }

    private static void refused(byte[] b, String what) {
        try {
            SpeechWire.decodeResponse(b);
            check(false, what);
        } catch (SpeechWire.DecodeException expected) {
            // Refused.
        }
    }

    private static void wire(Path golden) throws Exception {
        HexFormat hex = HexFormat.of();
        Map<String, byte[]> g = new HashMap<>();
        for (String line : Files.readAllLines(golden, StandardCharsets.UTF_8)) {
            if (!line.isBlank() && !line.startsWith("#")) {
                String[] w = line.trim().split(" ");
                g.put(w[0], hex.parseHex(w[1]));
            }
        }
        check(Arrays.equals(g.get("request.voices"), SpeechWire.voices()), "request.voices");
        check(Arrays.equals(g.get("request.speak"),
                SpeechWire.speak("voice-1", "\u05e9\u05dc\u05d5\u05dd world", 150, 80)),
                "request.speak");
        SpeechWire.Response r = SpeechWire.decodeResponse(g.get("response.voices"));
        check(r.kind == SpeechWire.VOICES && r.defaultVoice.equals("voice-2")
                && r.voices.size() == 2 && r.voices.get(0).name.equals("Microsoft David")
                && r.voices.get(1).id.equals("voice-2")
                && r.voices.get(1).language.equals("he-IL"), "response.voices");
        byte[] b = g.get("response.voices");
        for (int n = 0; n < b.length; n++) {
            refused(Arrays.copyOf(b, n), n + " bytes of response.voices");
        }
        refused(Arrays.copyOf(b, b.length + 1), "trailing bytes");
        r = SpeechWire.decodeResponse(g.get("response.no_voices"));
        check(r.voices.isEmpty() && r.defaultVoice.isEmpty(), "response.no_voices");
        r = SpeechWire.decodeResponse(g.get("response.speaking"));
        check(r.kind == SpeechWire.SPEAKING && r.handle == 0x010203040506L, "response.speaking");
        same(SpeechWire.NO_VOICE, SpeechWire.decodeResponse(g.get("response.no_voice")).kind,
                "response.no_voice");
        same(SpeechWire.BUSY, SpeechWire.decodeResponse(g.get("response.busy")).kind,
                "response.busy");
        same(SpeechWire.UNAVAILABLE,
                SpeechWire.decodeResponse(g.get("response.unavailable")).kind,
                "response.unavailable");
    }

    /** Voices from "name language" pairs; ids "0", "1"... */
    private static SpeechVoices of(int def, String... voices) {
        List<SpeechWire.Voice> l = new ArrayList<>();
        for (int i = 0; i < voices.length; i++) {
            String[] w = voices[i].split(" ");
            l.add(new SpeechWire.Voice("" + i, w[0], w[1]));
        }
        return new SpeechVoices(l, "" + def);
    }

    private static int available(SpeechVoices v, Locale l) {
        return v.availability(l.getISO3Language(), l.getISO3Country());
    }

    private static String voice(SpeechVoices v, Locale l, Locale system) {
        SpeechVoices.Voice f = v.forLanguage(l.getISO3Language(), l.getISO3Country(), system);
        return f == null ? null : f.name;
    }

    public static void main(String[] args) throws Exception {
        wire(Path.of(args[0]));
        Locale hebrew = Locale.forLanguageTag("he-IL");
        Locale english = Locale.US;

        SpeechVoices none = new SpeechVoices(List.of(), "");
        same(SpeechVoices.LANG_MISSING_DATA, available(none, english), "no voices, en-US");
        same(SpeechVoices.LANG_MISSING_DATA, available(none, hebrew), "no voices, he-IL");
        same(SpeechVoices.LANG_NOT_SUPPORTED, available(none, new Locale("sw", "KE")),
                "no voices, sw-KE");
        same(null, voice(none, english, english), "no voice for en-US");
        same(List.of(), none.availableData(), "no data");
        check(none.unavailableData().contains("heb") && none.unavailableData().contains("zho-CHN"),
                "missing data " + none.unavailableData());

        SpeechVoices one = of(0, "Asaf he-IL");
        same(SpeechVoices.LANG_COUNTRY_AVAILABLE, available(one, hebrew), "he-IL");
        same(SpeechVoices.LANG_AVAILABLE, available(one, new Locale("iw")), "iw");
        same(SpeechVoices.LANG_AVAILABLE, one.availability("he", null), "two letters, no country");
        same(SpeechVoices.LANG_COUNTRY_AVAILABLE, one.availability("iw", "IL"), "two letters");
        // Never a voice of another language, though it is Windows' default.
        same(SpeechVoices.LANG_MISSING_DATA, available(one, english), "en-US with a Hebrew voice");
        same(null, voice(one, english, hebrew), "a voice for en-US");
        same("Asaf", voice(one, new Locale("iw", "US"), english), "Hebrew in another country");
        same(List.of("heb-ISR"), one.availableData(), "available data");
        check(!one.unavailableData().contains("heb"), "Hebrew is there");
        same(SpeechVoices.LANG_NOT_SUPPORTED, one.availability("", ""), "no language");
        same(SpeechVoices.LANG_NOT_SUPPORTED, one.availability(null, null), "null");
        same(SpeechVoices.LANG_NOT_SUPPORTED, one.availability("zz", "ZZ"), "unknown codes");

        SpeechVoices several = of(3, "David en-US", "Zira en-US", "Hazel en-GB", "Susan en-GB",
                "Huihui zh-CN", "Tracy zh-HK", "Jon nb-NO", "David en-IN", "Odd x-private");
        same(8, several.voices.size(), "a voice without a language is left out");
        same("David 2", several.voices.get(7).name, "names are unique");
        same("7", several.named("David 2").id, "found by its name");
        same(null, several.named("Nobody"), "an unknown name");
        same("David", voice(several, english, hebrew), "the first of the country");
        same("Susan", voice(several, Locale.UK, english), "Windows' default of the country");
        same("David", voice(several, Locale.ENGLISH, english), "the user's country");
        same("Susan", voice(several, Locale.ENGLISH, hebrew), "Windows' default");
        same("David 2", voice(several, new Locale("en", "IN"), english), "en-IN");
        same("David", voice(several, new Locale("en", "AU"), english),
                "a country without a voice");
        same(SpeechVoices.LANG_AVAILABLE, available(several, new Locale("en", "AU")), "en-AU");
        // Mandarin and Cantonese.
        same("Huihui", voice(several, Locale.CHINA, english), "zh-CN");
        same("Huihui", voice(several, Locale.TAIWAN, english), "zh-TW");
        same("Huihui", voice(several, Locale.CHINESE, english), "zh");
        same("Tracy", voice(several, new Locale("zh", "HK"), english), "zh-HK");
        same("Tracy", voice(several, new Locale("yue"), english), "yue");
        same(SpeechVoices.LANG_MISSING_DATA, available(of(0, "Tracy zh-HK"), Locale.CHINA),
                "a Cantonese voice does not speak Mandarin");
        // Norwegian.
        same("Jon", voice(several, new Locale("no", "NO"), english), "no-NO");
        same(SpeechVoices.LANG_COUNTRY_AVAILABLE, available(several, new Locale("nb", "NO")),
                "nb-NO");
        same(SpeechVoices.LANG_NOT_SUPPORTED, available(several, new Locale("nn", "NO")), "nn-NO");
        same("Huihui", several.forLanguage("chi", "", english).name, "a bibliographic code");
        same(List.of("eng-GBR", "eng-IND", "eng-USA", "nob-NOR", "zho-CHN", "zho-HKG"),
                several.availableData(), "available data of several");

        System.out.println(sFailures == 0 ? "SpeechVoicesTest: ok" : sFailures + " failures");
        System.exit(sFailures == 0 ? 0 : 1);
    }
}
