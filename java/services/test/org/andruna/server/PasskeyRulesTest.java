package org.andruna.server;

/** Host test of {@link PasskeyRules} (python java/services/build.py --test). */
public final class PasskeyRulesTest {
    private static int sFailures;

    private static void check(boolean ok, String what) {
        if (!ok) {
            sFailures++;
            System.out.println("FAIL " + what);
        }
    }

    public static void main(String[] args) {
        check(PasskeyRules.isPasskey("androidx.credentials.TYPE_PUBLIC_KEY_CREDENTIAL"),
                "passkey type");
        check(!PasskeyRules.isPasskey("android.credentials.TYPE_PASSWORD_CREDENTIAL")
                && !PasskeyRules.isPasskey(null), "other types");

        check(PasskeyRules.domType("NotAllowedError")
                .equals("androidx.credentials.TYPE_NOT_ALLOWED_ERROR"), "dom type");
        check(PasskeyRules.domType("InvalidStateError")
                .equals("androidx.credentials.TYPE_INVALID_STATE_ERROR"), "dom type 2");

        check(PasskeyRules.errorType(true, "SecurityError").equals(
                "androidx.credentials.TYPE_CREATE_PUBLIC_KEY_CREDENTIAL_DOM_EXCEPTION/"
                        + "androidx.credentials.TYPE_SECURITY_ERROR"), "create security");
        check(PasskeyRules.errorType(false, "AbortError").equals(
                "androidx.credentials.TYPE_GET_PUBLIC_KEY_CREDENTIAL_DOM_EXCEPTION/"
                        + "androidx.credentials.TYPE_ABORT_ERROR"), "get abort");
        check(PasskeyRules.errorType(false, "NoCredential")
                .equals(PasskeyRules.GET_NO_CREDENTIAL), "get no credential");
        check(PasskeyRules.errorType(true, "UserCanceled")
                .equals(PasskeyRules.CREATE_USER_CANCELED), "create canceled");
        check(PasskeyRules.errorType(false, "UserCanceled")
                .equals(PasskeyRules.GET_USER_CANCELED), "get canceled");
        check(PasskeyRules.errorType(true, "Interrupted")
                .equals(PasskeyRules.CREATE_INTERRUPTED), "create interrupted");
        // Anything else is an unknown DOM error, never a success.
        check(PasskeyRules.errorType(true, "whatever").endsWith("TYPE_UNKNOWN_ERROR"),
                "unknown");
        check(PasskeyRules.errorMessage("SecurityError").contains("Asset Links"), "message");

        System.out.println(sFailures == 0 ? "passkey rules: all passed"
                : "passkey rules: " + sFailures + " failed");
        if (sFailures != 0) {
            System.exit(1);
        }
    }
}
