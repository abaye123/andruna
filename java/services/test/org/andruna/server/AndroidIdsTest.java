package org.andruna.server;

import java.io.File;
import java.nio.file.Files;
import java.util.List;

/**
 * Host test of {@link AndroidIds}: 64 bits in hex, the same for one
 * signing key, kept across restarts and a change of the signing key, the
 * same again after a reinstall, different between installations of Andruna.
 * Run by {@code python java/services/build.py --test}; exits 1 on a
 * failure.
 */
public final class AndroidIdsTest {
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
                : Files.createTempDirectory("android-ids").toFile();
        File file = new File(dir, "system/android-ids.txt");
        AndroidIds ids = new AndroidIds(file);

        String one = ids.get("com.example.one", List.of(CERT));
        check(one.matches("[0-9a-f]{16}"), "16 hex digits: " + one);
        check(one.equals(ids.get("com.example.one", List.of(CERT))), "stable");
        check(one.equals(ids.get("com.example.two", List.of(CERT))), "one per signing key");
        String three = ids.get("com.example.three", List.of(OTHER));
        check(!one.equals(three), "another signing key, another value");
        check(ids.get("com.example.ab", List.of(CERT, OTHER))
                .equals(ids.get("com.example.ba", List.of(OTHER, CERT))),
                "the order of the signers does not matter");
        check(!ids.get("com.example.u1", List.of()).equals(ids.get("com.example.u2", List.of())),
                "without a known signer, the package's own");

        written();
        AndroidIds again = new AndroidIds(file);
        check(one.equals(again.get("com.example.one", List.of(CERT))), "survives a restart");
        check(one.equals(again.get("com.example.one", List.of(OTHER))),
                "survives a change of the signing key");

        check(again.forgetPackage("com.example.one"), "uninstall forgets");
        check(!again.forgetPackage("com.example.one"), "nothing left to forget");
        written();
        check(one.equals(new AndroidIds(file).get("com.example.one", List.of(CERT))),
                "the same after a reinstall");
        written();
        check(new AndroidIds(file).forgetPackage("com.example.one"), "stored again");
        written();
        check(three.equals(new AndroidIds(file).get("com.example.one", List.of(OTHER))),
                "a reinstall signed with another key gets that key's value");

        AndroidIds elsewhere = new AndroidIds(new File(dir, "other/android-ids.txt"));
        check(!one.equals(elsewhere.get("com.example.one", List.of(CERT))),
                "another installation, another value");
        written();
        check(!new File(file.getPath() + ".new").exists(), "no temporary file left");

        // A value that cannot be stored is not given: it would change.
        Files.writeString(new File(dir, "blocked").toPath(), "a file, not a directory");
        boolean threw = false;
        try {
            new AndroidIds(new File(dir, "blocked/android-ids.txt"))
                    .get("com.example.one", List.of(CERT));
        } catch (java.io.IOException e) {
            threw = true;
        }
        check(threw, "an unstored value is an error");

        if (sFailures > 0) {
            System.exit(1);
        }
        System.out.println("AndroidIdsTest: ok");
    }
}
