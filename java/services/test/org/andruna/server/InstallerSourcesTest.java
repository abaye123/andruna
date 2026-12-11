package org.andruna.server;

import java.io.File;
import java.nio.file.Files;
import java.util.List;

/**
 * Host test of {@link InstallerSources} (ADR 0174): the user's choice is
 * stored and survives a restart, the curated list applies only to the
 * certificate it names, the user's off wins over the list, and uninstall
 * forgets the choice. Run by {@code python java/services/build.py --test};
 * exits 1 on a failure.
 */
public final class InstallerSourcesTest {
    private static final String CERT = "ab".repeat(32);
    private static final String OTHER = "cd".repeat(32);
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
                : Files.createTempDirectory("installer-sources").toFile();
        File file = new File(dir, "system/installer-sources.txt");
        InstallerSources s = new InstallerSources(file);

        check(!s.applies("com.example.bank", List.of(CERT)), "off by default");
        check(s.choice("com.example.bank") == InstallerSources.FOLLOW_LIST, "no choice yet");
        check(s.set("com.example.bank", InstallerSources.ON), "turning on changes");
        check(!s.set("com.example.bank", InstallerSources.ON), "same choice again");
        check(s.applies("com.example.bank", List.of(CERT)), "on applies");
        check(s.applies("com.example.bank", List.of()), "the user's on needs no certificate");

        written();
        InstallerSources again = new InstallerSources(file);
        check(again.applies("com.example.bank", List.of(CERT)), "survives a restart");

        // The curated list: only for the certificate it names.
        check(again.addListEntry("com.example.shop", CERT.toUpperCase()), "list entry added");
        check(!again.addListEntry("shop", CERT), "a malformed package is refused");
        check(!again.addListEntry("com.example.x", "12"), "a malformed digest is refused");
        check(again.applies("com.example.shop", List.of(CERT)), "the list applies to its cert");
        check(!again.applies("com.example.shop", List.of(OTHER)),
                "the list is ignored for another certificate");
        check(!again.applies("com.example.shop", null), "and without a certificate");
        check(again.hasListEntry("com.example.shop"), "the entry is known");

        // The user can turn it off, also for an app on the list.
        check(again.set("com.example.shop", InstallerSources.OFF), "off over the list");
        check(!again.applies("com.example.shop", List.of(CERT)), "the user's off wins");
        written();
        InstallerSources third = new InstallerSources(file);
        third.addListEntry("com.example.shop", CERT);
        check(!third.applies("com.example.shop", List.of(CERT)), "off survives a restart");
        check(third.set("com.example.shop", InstallerSources.FOLLOW_LIST), "back to the list");
        check(third.applies("com.example.shop", List.of(CERT)), "the list again");

        // Uninstall forgets the choice.
        check(third.forgetPackage("com.example.bank"), "uninstall forgets");
        check(!third.forgetPackage("com.example.bank"), "nothing left to forget");
        written();
        check(!new InstallerSources(file).applies("com.example.bank", List.of(CERT)),
                "forgotten on disk");
        written();
        check(!new File(file.getPath() + ".new").exists(), "no temporary file left");

        boolean threw = false;
        try {
            third.set("com.example.bank", 7);
        } catch (IllegalArgumentException e) {
            threw = true;
        }
        check(threw, "an unknown choice is refused");

        written();
        Files.writeString(file.toPath(), "something else\ncom.example.x on\n");
        written();
        check(!new InstallerSources(file).applies("com.example.x", List.of()),
                "a file without the header is ignored");
        written();
        Files.writeString(file.toPath(),
                "andruna-installer-sources 1\nbad on\ncom.example.y maybe\ncom.example.z on\n");
        written();
        InstallerSources damaged = new InstallerSources(file);
        check(damaged.applies("com.example.z", List.of()), "good lines are kept");
        check(damaged.choice("com.example.y") == InstallerSources.FOLLOW_LIST,
                "bad lines are dropped");

        // The list file shipped in the repository is well formed.
        if (args.length > 1) {
            String json = Files.readString(new File(args[1]).toPath());
            InstallerSources shipped = new InstallerSources(null);
            int n = InstallerAllowlist.parse(json, shipped);
            check(n >= 0, "installer-allowlist.json parses");
        }

        // The parser: entries with a matching shape only.
        InstallerSources parsed = new InstallerSources(null);
        int n = InstallerAllowlist.parse("{\"version\":1,\"entries\":[{\"package\":"
                + "\"com.example.a\",\"cert_sha256\":\"" + CERT + "\",\"date\":\"2026-12-06\","
                + "\"issue\":12},{\"package\":\"bad\",\"cert_sha256\":\"" + CERT + "\"}]}", parsed);
        check(n == 1, "one well-formed entry");
        check(parsed.applies("com.example.a", List.of(CERT)), "parsed entry applies");
        check(InstallerAllowlist.parse("{\"version\":1,\"entries\":[]}", parsed) == 0,
                "an empty list");
        check(InstallerAllowlist.parse("not json", parsed) == -1, "malformed json");

        if (sFailures > 0) {
            System.exit(1);
        }
        System.out.println("InstallerSourcesTest: ok");
    }
}
