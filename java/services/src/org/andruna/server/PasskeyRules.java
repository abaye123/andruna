package org.andruna.server;

/**
 * The rules of the {@code credential} service (ADR 0177) that need no
 * framework: which requests are passkeys, the bundle keys androidx.credentials
 * uses, and the error type an app gets for each answer of sysd. Tested on
 * the host (PasskeyRulesTest).
 */
final class PasskeyRules {
    private PasskeyRules() {}

    /** androidx.credentials' type of passkey requests and credentials. */
    static final String TYPE_PUBLIC_KEY = "androidx.credentials.TYPE_PUBLIC_KEY_CREDENTIAL";
    /** The request JSON in a request's credential data. */
    static final String KEY_REQUEST_JSON = "androidx.credentials.BUNDLE_KEY_REQUEST_JSON";
    /** The response JSON of a registration and of an assertion. */
    static final String KEY_REGISTRATION_JSON =
            "androidx.credentials.BUNDLE_KEY_REGISTRATION_RESPONSE_JSON";
    static final String KEY_AUTHENTICATION_JSON =
            "androidx.credentials.BUNDLE_KEY_AUTHENTICATION_RESPONSE_JSON";

    /** The framework's CreateCredentialException and GetCredentialException types. */
    static final String CREATE_USER_CANCELED =
            "android.credentials.CreateCredentialException.TYPE_USER_CANCELED";
    static final String CREATE_NO_OPTIONS =
            "android.credentials.CreateCredentialException.TYPE_NO_CREATE_OPTIONS";
    static final String CREATE_INTERRUPTED =
            "android.credentials.CreateCredentialException.TYPE_INTERRUPTED";
    static final String GET_USER_CANCELED =
            "android.credentials.GetCredentialException.TYPE_USER_CANCELED";
    static final String GET_NO_CREDENTIAL =
            "android.credentials.GetCredentialException.TYPE_NO_CREDENTIAL";
    static final String GET_INTERRUPTED =
            "android.credentials.GetCredentialException.TYPE_INTERRUPTED";

    /** androidx's WebAuthn DOM exception types, prefixed per operation. */
    static final String CREATE_DOM_PREFIX =
            "androidx.credentials.TYPE_CREATE_PUBLIC_KEY_CREDENTIAL_DOM_EXCEPTION/";
    static final String GET_DOM_PREFIX =
            "androidx.credentials.TYPE_GET_PUBLIC_KEY_CREDENTIAL_DOM_EXCEPTION/";

    /** Whether {@code type} is a passkey request. */
    static boolean isPasskey(String type) {
        return TYPE_PUBLIC_KEY.equals(type);
    }

    /**
     * A DOM error name ("NotAllowedError") as androidx's type
     * ("androidx.credentials.TYPE_NOT_ALLOWED_ERROR").
     */
    static String domType(String name) {
        StringBuilder b = new StringBuilder("androidx.credentials.TYPE_");
        for (int i = 0; i < name.length(); i++) {
            char c = name.charAt(i);
            if (Character.isUpperCase(c) && i > 0) {
                b.append('_');
            }
            b.append(Character.toUpperCase(c));
        }
        return b.toString();
    }

    /**
     * The error type the app gets for sysd's error {@code error}
     * (andruna_ipc::broker::passkey's names) of a registration
     * ({@code create}) or an assertion.
     */
    static String errorType(boolean create, String error) {
        switch (error) {
            case "UserCanceled":
                return create ? CREATE_USER_CANCELED : GET_USER_CANCELED;
            case "NoCredential":
                return create ? CREATE_NO_OPTIONS : GET_NO_CREDENTIAL;
            case "Interrupted":
                return create ? CREATE_INTERRUPTED : GET_INTERRUPTED;
            default:
                String name = error.endsWith("Error") ? error : "UnknownError";
                return (create ? CREATE_DOM_PREFIX : GET_DOM_PREFIX) + domType(name);
        }
    }

    /** The message of an error, for the app's exception. */
    static String errorMessage(String error) {
        switch (error) {
            case "UserCanceled":
                return "The user closed Windows' passkey dialog";
            case "NoCredential":
                return "No passkey of this relying party on this PC";
            case "SecurityError":
                return "The relying party's Digital Asset Links do not name this app";
            case "Interrupted":
                return "The request could not reach Windows";
            default:
                return error;
        }
    }
}
