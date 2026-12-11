package org.andruna.server;

import java.io.File;
import java.nio.file.Files;

/**
 * Host test of {@link AppLocales}: locales per package, the file surviving
 * a restart, forgetting a package, and the app's own locales placed before
 * the system's as Android's LocaleOverlayHelper does. Run by
 * {@code python java/services/build.py --test}; exits 1 on a failure.
 */
public final class AppLocalesTest {
    private static int sFailures;

    private static void check(boolean ok, String what) {
        if (!ok) {
            sFailures++;
            System.out.println("FAIL " + what);
        }
    }

    /** Has the writer bring the files up to date. */
    private static void written() {
        check(StateWriter.SYSTEM.flushFiles(30_000), "written");
    }

    public static void main(String[] args) throws Exception {
        File dir = args.length > 0 ? new File(args[0])
                : Files.createTempDirectory("app-locales").toFile();
        File file = new File(dir, "system/app-locales.txt");
        file.delete();
        AppLocales s = new AppLocales(file);
        check(s.get("a.b").isEmpty(), "none set");
        check(s.set("a.b", "he-IL"), "set changes");
        check(!s.set("a.b", "he-IL"), "same locales again");
        check(s.set("a.bc", "fr-FR,en-US"), "other package");
        check(s.get("a.b").equals("he-IL"), "kept");
        check(!s.set("a.c", ""), "clearing nothing changes nothing");
        boolean threw = false;
        try {
            s.set("a b", "he");
        } catch (IllegalArgumentException e) {
            threw = true;
        }
        check(threw, "a name with a space is refused");

        written();
        AppLocales again = new AppLocales(file);
        check(again.get("a.b").equals("he-IL"), "read back a.b");
        check(again.get("a.bc").equals("fr-FR,en-US"), "read back a list in order");
        check(again.set("a.b", ""), "empty restores the system's");
        check(again.get("a.b").isEmpty(), "none after clearing");
        check(again.forgetPackage("a.bc") == 1, "forgotten");
        check(again.forgetPackage("a.bc") == 0, "nothing left to forget");
        written();
        check(new AppLocales(file).get("a.bc").isEmpty(), "forgotten on disk");

        // The app's own first, then the system's without repeats.
        check(AppLocales.combine("he-IL", "en-US,he-IL,fr-FR").equals("he-IL,en-US,fr-FR"),
                "combine: " + AppLocales.combine("he-IL", "en-US,he-IL,fr-FR"));
        check(AppLocales.combine("", "en-US").equals("en-US"), "no own locales: the system's");
        check(AppLocales.normalize(" en-us , ,en-US").equals("en-US"), "normalized tags");

        if (sFailures > 0) {
            System.out.println(sFailures + " failure(s)");
            System.exit(1);
        }
        System.out.println("AppLocalesTest: ok");
    }
}
