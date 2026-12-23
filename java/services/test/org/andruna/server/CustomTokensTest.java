package org.andruna.server;

/**
 * Host test of {@link CustomTokens}: a token goes only to the app it was
 * issued for, until its time. The tokens are made up.
 */
public final class CustomTokensTest {
    private static int sFailures;

    private static void check(boolean ok, String what) {
        if (!ok) {
            sFailures++;
            System.out.println("FAIL " + what);
        }
    }

    private static String get(CustomTokens t, AccountWire.Account a, String type, int uid,
            long now) {
        CustomTokens.Token k = t.get(a, type, uid, now);
        return k == null ? null : k.token;
    }

    public static void main(String[] args) {
        AccountWire.Account dana = new AccountWire.Account("dana", "org.example");
        AccountWire.Account noa = new AccountWire.Account("noa", "org.example");
        CustomTokens t = new CustomTokens();
        check(t.get(dana, "read", 1, 0) == null, "none at first");
        t.put(dana, "read", 1, "T1", 100);
        t.put(dana, "read", 2, "T2", 100);
        t.put(noa, "read", 1, "T3", 100);
        check("T1".equals(get(t, dana, "read", 1, 99)), "the app's own token");
        check("T2".equals(get(t, dana, "read", 2, 99)), "another app has another one");
        check("T3".equals(get(t, noa, "read", 1, 99)), "another account has another one");
        check(get(t, dana, "write", 1, 99) == null, "another type has none");
        check(get(t, dana, "read", 3, 99) == null, "an app without one gets none");
        t.put(dana, "read", 1, "T4", 200);
        check("T4".equals(get(t, dana, "read", 1, 99)), "the newer one replaces it");
        check(get(t, dana, "read", 2, 100) == null, "none after its time");
        t.invalidate("org.other", "T4");
        check("T4".equals(get(t, dana, "read", 1, 99)), "invalidated for another type");
        t.invalidate("org.example", "T4");
        check(get(t, dana, "read", 1, 99) == null, "invalidated");
        check("T3".equals(get(t, noa, "read", 1, 99)), "the others stay");
        t.clear();
        check(get(t, noa, "read", 1, 99) == null, "cleared");

        String big = "x".repeat(CustomTokens.MAX_SIZE / 4);
        for (int uid = 0; uid < 10; uid++) {
            t.put(dana, "read", uid, big, 100);
        }
        check(get(t, dana, "read", 0, 0) == null, "the oldest goes when it is full");
        check(big.equals(get(t, dana, "read", 9, 0)), "the newest stays");
        t.put(dana, "read", 9, big + big + big + big, 100);
        check(get(t, dana, "read", 9, 0) == null, "one that is too long is not kept");
        t.put(dana, "read", 1, "SECRET", 100);
        check(!String.valueOf(t.get(dana, "read", 1, 0)).contains("SECRET")
                && !t.toString().contains("SECRET"), "never in text");
        if (sFailures > 0) {
            System.exit(1);
        }
        System.out.println("CustomTokensTest: ok");
    }
}
