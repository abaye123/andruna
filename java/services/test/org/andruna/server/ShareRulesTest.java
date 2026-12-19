package org.andruna.server;

import java.util.Arrays;
import java.util.Collections;
import java.util.List;
import java.util.Objects;

/**
 * Host test of {@link ShareRules}. Run by {@code python
 * java/services/build.py --test}; exits 1 on a failure.
 */
public final class ShareRulesTest {
    private static int sFailures;

    private static void check(Object got, Object want, String what) {
        if (!Objects.equals(want, got)) {
            sFailures++;
            System.out.println("FAIL " + what + ": " + got + ", want " + want);
        }
    }

    public static void main(String[] args) {
        check(ShareRules.shares("android.intent.action.SEND"), true, "SEND");
        check(ShareRules.shares("android.intent.action.SEND_MULTIPLE"), true, "SEND_MULTIPLE");
        check(ShareRules.shares("android.intent.action.SENDTO"), false, "SENDTO");
        check(ShareRules.shares(null), false, "no action");

        check(ShareRules.text(Arrays.asList("a", null, "", "b")), "a\nb", "several texts");
        check(ShareRules.text(List.of()), "", "no text");

        check(ShareRules.streams(Arrays.asList("content://x/1", null, "content://x/2",
                "content://x/1")), List.of("content://x/1", "content://x/2"), "each once");
        check(ShareRules.streams(List.of("content://x/1", "file:///data/secret")), null,
                "a file address refuses the whole share");
        check(ShareRules.streams(List.of("contents://x")), null, "another scheme");
        String[] many = new String[ShareRules.MAX_FILES + 1];
        Arrays.setAll(many, i -> "content://x/" + i);
        check(ShareRules.streams(Arrays.asList(many)), null, "too many");
        check(ShareRules.streams(Collections.emptyList()), List.of(), "none");

        check(ShareRules.type("image/png", "image/*"), "image/png", "the provider's type");
        check(ShareRules.type(null, "text/plain"), "text/plain", "the intent's type");
        check(ShareRules.type("*/*", "image/*"), "", "no single type");

        check(ShareRules.name("holiday.png", "17"), "holiday.png", "the provider's name");
        check(ShareRules.name(" ", "dir/a.txt"), "a.txt", "the address's last part");
        check(ShareRules.name(null, null), "", "no name");

        if (sFailures > 0) {
            System.exit(1);
        }
        System.out.println("ShareRulesTest: ok");
    }
}
