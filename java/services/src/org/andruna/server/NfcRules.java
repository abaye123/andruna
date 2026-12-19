package org.andruna.server;

import java.util.Arrays;
import java.util.List;

/**
 * Who gets a card, by Android's rules (ADR 0230): the technologies a card
 * has, whether a reader mode asked for it, and whether a foreground
 * dispatch's technology lists match it. No framework types, so the host
 * tests run it.
 */
public final class NfcRules {
    private NfcRules() {}

    /** {@code TagTechnology} numbers. */
    public static final int NFC_A = 1;
    public static final int NFC_B = 2;
    public static final int ISO_DEP = 3;

    /** {@code NfcAdapter.FLAG_READER_NFC_*}. */
    public static final int FLAG_READER_NFC_A = 1;
    public static final int FLAG_READER_NFC_B = 2;

    /** The technologies of a card; empty for a type that is not known. */
    public static int[] techs(int cardKind, boolean isoDep) {
        int type = cardKind == NfcWire.KIND_A ? NFC_A : cardKind == NfcWire.KIND_B ? NFC_B : 0;
        if (type == 0) {
            return new int[0];
        }
        return isoDep ? new int[] {ISO_DEP, type} : new int[] {type};
    }

    /** Whether a reader mode with {@code flags} polls for {@code cardKind}. */
    public static boolean readerWants(int flags, int cardKind) {
        return cardKind == NfcWire.KIND_A && (flags & FLAG_READER_NFC_A) != 0
                || cardKind == NfcWire.KIND_B && (flags & FLAG_READER_NFC_B) != 0;
    }

    /**
     * Whether a card of the technologies {@code tag} has every technology
     * of one of {@code lists} (an empty list matches nothing).
     */
    public static boolean techMatch(String[] tag, String[][] lists) {
        if (lists == null) {
            return false;
        }
        List<String> has = Arrays.asList(tag);
        for (String[] l : lists) {
            if (l != null && l.length > 0 && has.containsAll(Arrays.asList(l))) {
                return true;
            }
        }
        return false;
    }
}
