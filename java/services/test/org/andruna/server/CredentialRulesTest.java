package org.andruna.server;

import java.util.Arrays;
import java.util.List;
import java.util.Set;

/** Host test of {@link CredentialRules} (python java/services/build.py --test). */
public final class CredentialRulesTest {
    private static final String GOOGLE =
            "com.google.android.libraries.identity.googleid.TYPE_GOOGLE_ID_TOKEN_CREDENTIAL";
    private static int sFailures;

    private static void check(boolean ok, String what) {
        if (!ok) {
            sFailures++;
            System.out.println("FAIL " + what);
        }
    }

    public static void main(String[] args) {
        check(CredentialRules.next(0, false) == CredentialRules.Next.NONE, "nothing");
        check(CredentialRules.next(0, true) == CredentialRules.Next.PASSKEY, "passkey alone");
        check(CredentialRules.next(1, false) == CredentialRules.Next.ENTRY, "one entry");
        check(CredentialRules.next(1, true) == CredentialRules.Next.CHOOSE, "entry and passkey");
        check(CredentialRules.next(3, false) == CredentialRules.Next.CHOOSE, "several");

        check(CredentialRules.outcome(-1, false, true) == CredentialRules.Outcome.RESPONSE,
                "response");
        check(CredentialRules.outcome(-1, true, true) == CredentialRules.Outcome.EXCEPTION,
                "an exception goes first");
        check(CredentialRules.outcome(-1, false, false) == CredentialRules.Outcome.NONE,
                "ok without anything");
        check(CredentialRules.outcome(0, false, true) == CredentialRules.Outcome.CANCELED,
                "canceled, whatever it says");
        check(CredentialRules.outcome(1, false, true) == CredentialRules.Outcome.NONE,
                "another code");

        List<String> types = Arrays.asList(PasskeyRules.TYPE_PUBLIC_KEY, GOOGLE, null,
                "android.credentials.TYPE_PASSWORD_CREDENTIAL", GOOGLE);
        check(CredentialRules.served(types, Set.of(GOOGLE), i -> true).equals(List.of(1, 4)),
                "its types");
        check(CredentialRules.served(types, Set.of(GOOGLE), i -> i != 1).equals(List.of(4)),
                "an option for other providers");
        check(CredentialRules.served(types, Set.of(PasskeyRules.TYPE_PUBLIC_KEY), i -> true)
                .isEmpty(), "never a passkey");
        check(CredentialRules.served(types, Set.of(), i -> true).isEmpty(), "no capability");

        check(CredentialRules.title(null).isEmpty(), "no title");
        check(CredentialRules.title(" a\nb\u202ec ").equals("a b c"), "one line, no reordering");
        check(CredentialRules.title("x".repeat(5000)).length() == CredentialRules.MAX_TITLE,
                "short");
        System.out.println(sFailures == 0 ? "credential rules: all passed"
                : "credential rules: " + sFailures + " failed");
        System.exit(sFailures == 0 ? 0 : 1);
    }
}
