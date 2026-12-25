package org.andruna.server;

import java.util.ArrayList;
import java.util.List;
import java.util.Set;

/**
 * The decisions about a request to credential providers (ADR 0282), without
 * Android's classes: the host tests run them.
 */
final class CredentialRules {
    /** What an activity's result means for the app that asked. */
    enum Outcome { RESPONSE, EXCEPTION, CANCELED, NONE }

    /** What the user sees once the providers answered. */
    enum Next {
        /** Nothing can answer. */
        NONE,
        /** Windows' passkey dialog. */
        PASSKEY,
        /** The screen of the only entry. */
        ENTRY,
        /** The user chooses. */
        CHOOSE
    }

    /** The longest title of an entry that is shown. */
    static final int MAX_TITLE = 100;

    private static final int RESULT_OK = -1;
    private static final int RESULT_CANCELED = 0;

    private CredentialRules() {}

    static Next next(int entries, boolean passkey) {
        if (entries == 0) {
            return passkey ? Next.PASSKEY : Next.NONE;
        }
        return entries == 1 && !passkey ? Next.ENTRY : Next.CHOOSE;
    }

    /** As Android's ProviderGetSession reads the final result; an exception goes first. */
    static Outcome outcome(int resultCode, boolean exception, boolean response) {
        if (resultCode == RESULT_CANCELED) {
            return Outcome.CANCELED;
        }
        if (resultCode != RESULT_OK) {
            return Outcome.NONE;
        }
        return exception ? Outcome.EXCEPTION : response ? Outcome.RESPONSE : Outcome.NONE;
    }

    /**
     * The options (by index) a provider with {@code capabilities} is asked
     * for: never a passkey. {@code allowed} says whether the option at an
     * index lets this provider answer.
     */
    static List<Integer> served(List<String> types, Set<String> capabilities,
            java.util.function.IntPredicate allowed) {
        List<Integer> out = new ArrayList<>();
        for (int i = 0; i < types.size(); i++) {
            String t = types.get(i);
            if (t != null && !PasskeyRules.isPasskey(t) && capabilities.contains(t)
                    && allowed.test(i)) {
                out.add(i);
            }
        }
        return out;
    }

    /** A provider's title as one short line; "" for none. */
    static String title(CharSequence text) {
        if (text == null) {
            return "";
        }
        StringBuilder b = new StringBuilder();
        for (int i = 0; i < text.length() && b.length() < MAX_TITLE; ) {
            int c = Character.codePointAt(text, i);
            i += Character.charCount(c);
            int kind = Character.getType(c);
            // Format characters could reorder what the user reads.
            boolean unseen = Character.isISOControl(c) || kind == Character.FORMAT
                    || kind == Character.LINE_SEPARATOR
                    || kind == Character.PARAGRAPH_SEPARATOR || kind == Character.SURROGATE;
            b.appendCodePoint(unseen ? ' ' : c);
        }
        return b.toString().trim();
    }
}
