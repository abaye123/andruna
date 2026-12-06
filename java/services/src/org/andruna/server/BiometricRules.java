package org.andruna.server;

/**
 * What Windows Hello's state means for Android's biometric APIs (ADR 0169).
 * Plain Java with Android's constants, so that a host test checks every
 * mapping ({@code BiometricRulesTest}).
 *
 * <p>Windows Hello's biometrics (face, fingerprint) are reported as
 * {@code BIOMETRIC_WEAK}, never {@code BIOMETRIC_STRONG}: Windows' dialog
 * always lets the user fall back to the PIN, and its result says nothing
 * about which factor was used, so no key can be bound to a biometric
 * alone. The PIN (or password) is the device credential.
 */
public final class BiometricRules {
    private BiometricRules() {}

    // BiometricManager.Authenticators.
    public static final int BIOMETRIC_STRONG = 0x000F;
    public static final int BIOMETRIC_WEAK = 0x00FF;
    public static final int DEVICE_CREDENTIAL = 1 << 15;
    /** The biometric strength bits of an authenticators value. */
    static final int STRENGTH_MASK = 0x7FFF;

    // BiometricManager.canAuthenticate results.
    public static final int SUCCESS = 0;
    public static final int ERROR_HW_UNAVAILABLE = 1;
    public static final int ERROR_NONE_ENROLLED = 11;
    public static final int ERROR_NO_HARDWARE = 12;

    // BiometricConstants errors of the prompt (onAuthenticationError).
    public static final int PROMPT_HW_UNAVAILABLE = 1;
    public static final int PROMPT_CANCELED = 5;
    public static final int PROMPT_LOCKOUT = 7;
    public static final int PROMPT_USER_CANCELED = 10;
    public static final int PROMPT_NO_BIOMETRICS = 11;
    public static final int PROMPT_HW_NOT_PRESENT = 12;
    public static final int PROMPT_NO_DEVICE_CREDENTIAL = 14;

    // BiometricPrompt.AUTHENTICATION_RESULT_TYPE_*.
    public static final int RESULT_DEVICE_CREDENTIAL = 1;
    public static final int RESULT_BIOMETRIC = 2;

    /** Windows Hello's state (the broker's HELLO_STATE). */
    public static final class State {
        public final int availability;
        public final int sensors;
        public final int enrolled;

        public State(int availability, int sensors, int enrolled) {
            this.availability = availability;
            this.sensors = sensors;
            this.enrolled = enrolled;
        }
    }

    /** Windows Hello can verify the user: a PIN or password is set up. */
    public static boolean credentialAvailable(State s) {
        return s.availability == BrokerCodec.HELLO_AVAILABLE;
    }

    /** Whether a Windows Hello verification could be refused for a reason that may pass. */
    private static boolean temporarilyUnavailable(State s) {
        return s.availability == BrokerCodec.HELLO_DISABLED_BY_POLICY
                || s.availability == BrokerCodec.HELLO_DEVICE_BUSY
                || s.availability == BrokerCodec.HELLO_UNKNOWN;
    }

    /**
     * The authenticators a prompt asks for, as the framework's service
     * reads PromptInfo: none given means BIOMETRIC_WEAK, or BIOMETRIC_WEAK
     * and the device credential with the legacy setDeviceCredentialAllowed.
     */
    public static int effectiveAuthenticators(int authenticators, boolean credentialAllowed) {
        if (authenticators != 0) {
            return authenticators;
        }
        return credentialAllowed ? (BIOMETRIC_WEAK | DEVICE_CREDENTIAL) : BIOMETRIC_WEAK;
    }

    /**
     * Whether Windows Hello's biometrics satisfy a request for these
     * strength bits: a weak sensor serves BIOMETRIC_WEAK and weaker
     * requests (its strength bits are within the requested ones), never
     * BIOMETRIC_STRONG.
     */
    static boolean weakSensorEligible(int authenticators) {
        int strength = authenticators & STRENGTH_MASK;
        return strength != 0 && (BIOMETRIC_WEAK & ~strength) == 0;
    }

    /** BiometricManager.canAuthenticate for these authenticators. */
    public static int canAuthenticate(int authenticators, State s) {
        boolean biometric = (authenticators & STRENGTH_MASK) != 0;
        boolean credential = (authenticators & DEVICE_CREDENTIAL) != 0;
        boolean eligible = biometric && weakSensorEligible(authenticators) && s.sensors != 0;
        boolean enrolled = eligible && s.enrolled != 0 && credentialAvailable(s);
        if (credential && credentialAvailable(s)) {
            return SUCCESS;
        }
        if (biometric && enrolled) {
            return SUCCESS;
        }
        if (temporarilyUnavailable(s)) {
            return ERROR_HW_UNAVAILABLE;
        }
        if (credential) {
            // No PIN, password or biometric set up in Windows Hello.
            return ERROR_NONE_ENROLLED;
        }
        if (!biometric) {
            return ERROR_NO_HARDWARE;
        }
        if (!eligible) {
            // No sensor, or a request for a strength Andruna does not offer.
            return ERROR_NO_HARDWARE;
        }
        return ERROR_NONE_ENROLLED;
    }

    /**
     * The prompt's error for a canAuthenticate result other than SUCCESS
     * (BiometricConstants), as the framework's service reports it to
     * onAuthenticationError before showing anything.
     */
    public static int promptErrorFor(int canAuthenticate, int authenticators) {
        boolean credential = (authenticators & DEVICE_CREDENTIAL) != 0;
        switch (canAuthenticate) {
            case ERROR_NONE_ENROLLED:
                return credential ? PROMPT_NO_DEVICE_CREDENTIAL : PROMPT_NO_BIOMETRICS;
            case ERROR_NO_HARDWARE:
                return PROMPT_HW_NOT_PRESENT;
            default:
                return PROMPT_HW_UNAVAILABLE;
        }
    }

    /**
     * How a Windows Hello verification ends for the app: 0 for success
     * ({@link #resultType}), else the error of onAuthenticationError.
     * {@code canceledByApp}: the app canceled (its CancellationSignal).
     */
    public static int promptError(int outcome, int authenticators, boolean canceledByApp) {
        boolean credential = (authenticators & DEVICE_CREDENTIAL) != 0;
        switch (outcome) {
            case BrokerCodec.HELLO_VERIFIED:
                return 0;
            case BrokerCodec.HELLO_CANCELED:
                return canceledByApp ? PROMPT_CANCELED : PROMPT_USER_CANCELED;
            case BrokerCodec.HELLO_RETRIES_EXHAUSTED:
                return PROMPT_LOCKOUT;
            case BrokerCodec.HELLO_NOT_CONFIGURED:
                return credential ? PROMPT_NO_DEVICE_CREDENTIAL : PROMPT_NO_BIOMETRICS;
            case BrokerCodec.HELLO_DEVICE_NOT_PRESENT:
                return PROMPT_HW_NOT_PRESENT;
            case BrokerCodec.HELLO_NO_WINDOW:
                // An app without a window on the desktop: Android cancels
                // the prompt of an app that is not in the foreground.
                return PROMPT_CANCELED;
            default:
                // Disabled by policy, busy, another prompt showing, failed.
                return PROMPT_HW_UNAVAILABLE;
        }
    }

    // Activity.RESULT_OK and RESULT_CANCELED.
    public static final int ACTIVITY_RESULT_OK = -1;
    public static final int ACTIVITY_RESULT_CANCELED = 0;

    /**
     * KeyguardManager's ACTION_CONFIRM_DEVICE_CREDENTIAL and its
     * per-user form, the intents createConfirmDeviceCredentialIntent makes.
     */
    static final String ACTION_CONFIRM_DEVICE_CREDENTIAL =
            "android.app.action.CONFIRM_DEVICE_CREDENTIAL";
    static final String ACTION_CONFIRM_DEVICE_CREDENTIAL_WITH_USER =
            "android.app.action.CONFIRM_DEVICE_CREDENTIAL_WITH_USER";
    /** KeyguardManager.EXTRA_TITLE and EXTRA_DESCRIPTION. */
    static final String EXTRA_TITLE = "android.app.extra.TITLE";
    static final String EXTRA_DESCRIPTION = "android.app.extra.DESCRIPTION";

    /** Whether an activity start with this action confirms the device credential. */
    public static boolean confirmsCredential(String action) {
        return ACTION_CONFIRM_DEVICE_CREDENTIAL.equals(action)
                || ACTION_CONFIRM_DEVICE_CREDENTIAL_WITH_USER.equals(action);
    }

    /**
     * The activity result of a confirmation of the device credential: OK
     * only when Windows Hello verified the user; anything else (the user
     * closed the dialog, no Windows Hello, an app without a window) is
     * RESULT_CANCELED, as the confirmation screen's result on Android.
     */
    public static int confirmCredentialResult(int outcome) {
        return outcome == BrokerCodec.HELLO_VERIFIED ? ACTIVITY_RESULT_OK
                : ACTIVITY_RESULT_CANCELED;
    }

    /** The text of Windows Hello's dialog: the non-empty parts, one per line. */
    public static String dialogText(CharSequence... parts) {
        StringBuilder sb = new StringBuilder();
        for (CharSequence c : parts) {
            if (c != null && c.length() > 0) {
                if (sb.length() > 0) {
                    sb.append('\n');
                }
                sb.append(c);
            }
        }
        return sb.toString();
    }

    /**
     * The user's secure id the gatekeeper serves: sysd's answer; when sysd
     * cannot be asked (UNKNOWN with no id), the last one it gave, so that
     * a moment without an answer never makes the framework take the
     * user's keys for invalidated (it does when the key's id is not the
     * gatekeeper's).
     */
    public static long secureUserId(int availability, long reported, long lastKnown) {
        if (reported != 0) {
            return reported;
        }
        return availability == BrokerCodec.HELLO_UNKNOWN ? lastKnown : 0;
    }

    /**
     * The result type of a successful verification. Windows does not say
     * whether the user used a biometric or the PIN; when the app allowed
     * the device credential it is reported as a device credential (the
     * weaker claim), else as a biometric (the only factor the app allowed,
     * which Windows Hello's dialog offers first).
     */
    public static int resultType(int authenticators) {
        return (authenticators & DEVICE_CREDENTIAL) != 0
                ? RESULT_DEVICE_CREDENTIAL : RESULT_BIOMETRIC;
    }
}
