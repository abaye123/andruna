package org.andruna.server;

import java.util.List;

/**
 * Host test of {@link ChooserRules}. Run by {@code python
 * java/services/build.py --test}; exits 1 on a failure.
 */
public final class ChooserRulesTest {
    private static int sFailures;

    private static void check(Object got, Object want, String what) {
        if (!want.equals(got)) {
            sFailures++;
            System.out.println("FAIL " + what + ": " + got + ", want " + want);
        }
    }

    private static ChooserRules.Match<String> match(String name, boolean own, boolean exported,
            boolean permitted) {
        return new ChooserRules.Match<>(name, "com.example", name, own, exported, permitted);
    }

    public static void main(String[] args) {
        check(ChooserRules.offered(List.of()), List.of(), "nothing matches");
        check(ChooserRules.offered(List.of(match("a", false, true, true),
                match("hidden", false, false, true), match("mine", true, false, true),
                match("a", false, true, true))), List.of("a", "mine"),
                "own and exported ones, each once");
        check(ChooserRules.offered(List.of(match("guarded", false, true, false),
                match("b", false, true, true))), List.of("b"),
                "of several, not what the app may not start");
        check(ChooserRules.offered(List.of(match("guarded", false, true, false))),
                List.of("guarded"), "a single one is refused by the start");

        check(ChooserRules.key("VIEW", null, "GEO"), "VIEW geo:", "a scheme");
        check(ChooserRules.key("VIEW", "Image/PNG", "content"), "VIEW image/png",
                "a type goes before the scheme");
        check(ChooserRules.key("SYNC", null, null), "SYNC", "only an action");
        check(ChooserRules.key(null, "text/plain", null), "", "no action");

        System.out.println(sFailures == 0 ? "chooser rules: all passed"
                : "chooser rules: " + sFailures + " failures");
        System.exit(sFailures == 0 ? 0 : 1);
    }
}
