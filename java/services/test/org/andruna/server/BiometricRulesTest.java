package org.andruna.server;

import static org.andruna.server.BiometricRules.*;

/**
 * Host test of {@link BiometricRules} (ADR 0169): canAuthenticate for each
 * Windows Hello state and authenticator set, the prompt's errors and result
 * types. With an argument, the state Windows reports on this machine
 * ({@code availability,sensors,enrolled}, as printed by sysd's
 * {@code hello} test), it also checks the mapping of that real state. Run
 * by {@code python java/services/build.py --test}; exits 1 on a failure.
 */
public final class BiometricRulesTest {
    private static int sFailures;
    private static int sChecks;

    private static void check(boolean ok, String what) {
        sChecks++;
        if (!ok) {
            sFailures++;
            System.out.println("FAIL " + what);
        }
    }

    private static void expect(int authenticators, State s, int want, String what) {
        int got = canAuthenticate(authenticators, s);
        check(got == want, what + ": canAuthenticate(" + Integer.toHexString(authenticators)
                + ") = " + got + ", want " + want);
    }

    private static final int CRED = DEVICE_CREDENTIAL;
    private static final int FACE = BrokerCodec.HELLO_FACE;
    private static final int FP = BrokerCodec.HELLO_FINGERPRINT;
    private static final int CONVENIENCE = 0x0FFF;

    public static void main(String[] args) {
        // A PIN and an enrolled face: weak biometrics and the credential.
        State hello = new State(BrokerCodec.HELLO_AVAILABLE, FACE | FP, FACE);
        expect(BIOMETRIC_WEAK, hello, SUCCESS, "face enrolled");
        expect(CONVENIENCE, hello, SUCCESS, "face enrolled, convenience");
        expect(CRED, hello, SUCCESS, "PIN");
        expect(BIOMETRIC_WEAK | CRED, hello, SUCCESS, "weak or PIN");
        expect(BIOMETRIC_STRONG | CRED, hello, SUCCESS, "strong or PIN: the PIN");
        // Never strong: Windows' dialog always offers the PIN.
        expect(BIOMETRIC_STRONG, hello, ERROR_NO_HARDWARE, "strong is never offered");

        // A PIN, sensors, nothing enrolled.
        State pinOnly = new State(BrokerCodec.HELLO_AVAILABLE, FP, 0);
        expect(BIOMETRIC_WEAK, pinOnly, ERROR_NONE_ENROLLED, "sensor without enrollment");
        expect(CRED, pinOnly, SUCCESS, "PIN without biometrics");
        expect(BIOMETRIC_WEAK | CRED, pinOnly, SUCCESS, "weak or PIN, PIN only");
        expect(BIOMETRIC_STRONG, pinOnly, ERROR_NO_HARDWARE, "strong, PIN only");

        // A PIN and no sensor at all.
        State noSensor = new State(BrokerCodec.HELLO_AVAILABLE, 0, 0);
        expect(BIOMETRIC_WEAK, noSensor, ERROR_NO_HARDWARE, "no sensor");
        expect(CRED, noSensor, SUCCESS, "no sensor, PIN");

        // Windows Hello not set up (no PIN): sensors exist, nothing is usable.
        State notSet = new State(BrokerCodec.HELLO_NOT_CONFIGURED, FACE, 0);
        expect(BIOMETRIC_WEAK, notSet, ERROR_NONE_ENROLLED, "not set up, weak");
        expect(CRED, notSet, ERROR_NONE_ENROLLED, "not set up, PIN");
        expect(BIOMETRIC_WEAK | CRED, notSet, ERROR_NONE_ENROLLED, "not set up, either");
        // Enrolled factors without Hello available do not count.
        State stale = new State(BrokerCodec.HELLO_NOT_CONFIGURED, FACE, FACE);
        expect(BIOMETRIC_WEAK, stale, ERROR_NONE_ENROLLED, "enrollment while not available");

        // No verifier on this PC.
        State absent = new State(BrokerCodec.HELLO_DEVICE_NOT_PRESENT, 0, 0);
        expect(BIOMETRIC_WEAK, absent, ERROR_NO_HARDWARE, "no verifier, weak");
        expect(CRED, absent, ERROR_NONE_ENROLLED, "no verifier, PIN");

        // Policy, busy and unknown: unavailable for now.
        for (int a : new int[] {BrokerCodec.HELLO_DISABLED_BY_POLICY,
                BrokerCodec.HELLO_DEVICE_BUSY, BrokerCodec.HELLO_UNKNOWN}) {
            State s = new State(a, FACE, FACE);
            expect(BIOMETRIC_WEAK, s, ERROR_HW_UNAVAILABLE, "availability " + a + ", weak");
            expect(CRED, s, ERROR_HW_UNAVAILABLE, "availability " + a + ", PIN");
            expect(BIOMETRIC_WEAK | CRED, s, ERROR_HW_UNAVAILABLE, "availability " + a);
        }

        // Prompt defaults, as the framework's service reads PromptInfo.
        check(effectiveAuthenticators(0, false) == BIOMETRIC_WEAK, "default: weak");
        check(effectiveAuthenticators(0, true) == (BIOMETRIC_WEAK | CRED),
                "legacy device credential allowed");
        check(effectiveAuthenticators(CRED, false) == CRED, "given authenticators kept");

        // Errors before a prompt shows.
        check(promptErrorFor(ERROR_NONE_ENROLLED, CRED) == PROMPT_NO_DEVICE_CREDENTIAL,
                "no credential");
        check(promptErrorFor(ERROR_NONE_ENROLLED, BIOMETRIC_WEAK) == PROMPT_NO_BIOMETRICS,
                "no biometrics");
        check(promptErrorFor(ERROR_NO_HARDWARE, BIOMETRIC_STRONG) == PROMPT_HW_NOT_PRESENT,
                "no hardware");
        check(promptErrorFor(ERROR_HW_UNAVAILABLE, BIOMETRIC_WEAK) == PROMPT_HW_UNAVAILABLE,
                "unavailable");

        // How a verification ends.
        check(promptError(BrokerCodec.HELLO_VERIFIED, CRED, false) == 0, "verified");
        check(promptError(BrokerCodec.HELLO_CANCELED, CRED, false) == PROMPT_USER_CANCELED,
                "the user closed the dialog");
        check(promptError(BrokerCodec.HELLO_CANCELED, CRED, true) == PROMPT_CANCELED,
                "the app canceled");
        check(promptError(BrokerCodec.HELLO_VERIFIED, CRED, true) == 0,
                "a verification that finished stays one");
        check(promptError(BrokerCodec.HELLO_RETRIES_EXHAUSTED, BIOMETRIC_WEAK, false)
                == PROMPT_LOCKOUT, "lockout");
        check(promptError(BrokerCodec.HELLO_NOT_CONFIGURED, CRED, false)
                == PROMPT_NO_DEVICE_CREDENTIAL, "not set up, credential");
        check(promptError(BrokerCodec.HELLO_NOT_CONFIGURED, BIOMETRIC_WEAK, false)
                == PROMPT_NO_BIOMETRICS, "not set up, biometric");
        check(promptError(BrokerCodec.HELLO_DEVICE_NOT_PRESENT, BIOMETRIC_WEAK, false)
                == PROMPT_HW_NOT_PRESENT, "no verifier");
        check(promptError(BrokerCodec.HELLO_NO_WINDOW, BIOMETRIC_WEAK, false) == PROMPT_CANCELED,
                "no window");
        for (int o : new int[] {BrokerCodec.HELLO_DISABLED_BY_POLICY,
                BrokerCodec.HELLO_DEVICE_BUSY, BrokerCodec.HELLO_BUSY, BrokerCodec.HELLO_FAILED}) {
            check(promptError(o, BIOMETRIC_WEAK, false) == PROMPT_HW_UNAVAILABLE,
                    "outcome " + o + " is unavailable");
        }
        // Never a success for anything but a verification.
        for (int o = 1; o <= BrokerCodec.HELLO_FAILED; o++) {
            check(promptError(o, BIOMETRIC_WEAK | CRED, false) != 0, "outcome " + o + " fails");
        }
        check(resultType(BIOMETRIC_WEAK | CRED) == RESULT_DEVICE_CREDENTIAL,
                "credential allowed: device credential");
        check(resultType(BIOMETRIC_WEAK) == RESULT_BIOMETRIC, "biometric only: biometric");

        // KeyguardManager.createConfirmDeviceCredentialIntent: its actions,
        // and RESULT_OK only for a verification.
        check(confirmsCredential("android.app.action.CONFIRM_DEVICE_CREDENTIAL"),
                "confirm credential action");
        check(confirmsCredential("android.app.action.CONFIRM_DEVICE_CREDENTIAL_WITH_USER"),
                "confirm credential with user action");
        check(!confirmsCredential("android.intent.action.VIEW") && !confirmsCredential(null),
                "other actions");
        check(confirmCredentialResult(BrokerCodec.HELLO_VERIFIED) == ACTIVITY_RESULT_OK,
                "verified: RESULT_OK");
        for (int o = 1; o <= BrokerCodec.HELLO_FAILED; o++) {
            check(confirmCredentialResult(o) == ACTIVITY_RESULT_CANCELED,
                    "outcome " + o + ": RESULT_CANCELED");
        }
        check(dialogText("Title", null, "", "Description").equals("Title\nDescription"),
                "dialog text");
        check(dialogText().isEmpty(), "empty dialog text");

        // The gatekeeper's secure user id: sysd's, the last known one only
        // while sysd cannot be asked, 0 without a Windows Hello PIN.
        check(secureUserId(BrokerCodec.HELLO_AVAILABLE, 7, 5) == 7, "sid: sysd's");
        check(secureUserId(BrokerCodec.HELLO_UNKNOWN, 0, 5) == 5, "sid: last known");
        check(secureUserId(BrokerCodec.HELLO_NOT_CONFIGURED, 0, 5) == 0, "sid: no PIN");
        check(secureUserId(BrokerCodec.HELLO_DEVICE_NOT_PRESENT, 0, 5) == 0, "sid: no device");

        // The real state of this machine, when given.
        if (args.length > 0) {
            String[] w = args[0].split(",");
            State real = new State(Integer.parseInt(w[0]), Integer.parseInt(w[1]),
                    Integer.parseInt(w[2]));
            boolean pin = real.availability == BrokerCodec.HELLO_AVAILABLE;
            boolean bio = pin && real.enrolled != 0;
            int weak = canAuthenticate(BIOMETRIC_WEAK, real);
            int cred = canAuthenticate(CRED, real);
            int strong = canAuthenticate(BIOMETRIC_STRONG, real);
            System.out.println("this machine: " + args[0] + " -> weak " + weak + ", credential "
                    + cred + ", strong " + strong);
            check((cred == SUCCESS) == pin, "this machine: credential follows availability");
            check((weak == SUCCESS) == bio, "this machine: weak follows enrollment");
            check(strong != SUCCESS, "this machine: never strong");
        }

        System.out.println("biometric rules: " + sChecks + " checks, " + sFailures + " failures");
        if (sFailures != 0) {
            System.exit(1);
        }
    }
}
