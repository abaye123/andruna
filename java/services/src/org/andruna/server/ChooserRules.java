package org.andruna.server;

import java.util.ArrayList;
import java.util.HashSet;
import java.util.List;
import java.util.Locale;
import java.util.Set;

/**
 * What {@link Chooser} offers, without Android's classes (a host test runs
 * it: ChooserRulesTest).
 */
final class ChooserRules {
    private ChooserRules() {}

    /** An activity that handles the intent. */
    static final class Match<T> {
        final T target;
        final String packageName;
        final String name;
        final boolean own;
        final boolean exported;
        /** The app holds the permission it asks for, if any. */
        final boolean permitted;

        Match(T target, String packageName, String name, boolean own, boolean exported,
                boolean permitted) {
            this.target = target;
            this.packageName = packageName;
            this.name = name;
            this.own = own;
            this.exported = exported;
            this.permitted = permitted;
        }
    }

    /**
     * The activities of {@code matches} the intent may go to, in their
     * order and each once: the app's own ones and the exported ones of
     * others. Of several, not those whose permission the app does not hold;
     * a single one stays, so that the start says why it is refused.
     */
    static <T> List<T> offered(List<Match<T>> matches) {
        List<Match<T>> open = new ArrayList<>();
        Set<String> names = new HashSet<>();
        for (Match<T> m : matches) {
            if ((m.own || m.exported) && names.add(m.packageName + "/" + m.name)) {
                open.add(m);
            }
        }
        List<T> out = new ArrayList<>();
        for (Match<T> m : open) {
            if (m.own || m.permitted || open.size() == 1) {
                out.add(m.target);
            }
        }
        return out;
    }

    /**
     * What an "Always" is about: the action with the type, or without one
     * the scheme ("android.intent.action.VIEW geo:"). Empty when there is
     * no action: it is not offered then.
     */
    static String key(String action, String type, String scheme) {
        if (action == null || action.isEmpty()) {
            return "";
        }
        String what = type != null ? type : scheme != null ? scheme + ":" : "";
        return (action + " " + what.toLowerCase(Locale.ROOT)).trim();
    }
}
