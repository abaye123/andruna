package org.andruna.server;

import java.util.Collection;
import java.util.List;
import java.util.Locale;

/**
 * Android's rules for verified site links (ADR 0249), as
 * DomainVerificationService decides them: an app takes a web link of
 * another app only when the site named it, and the user did not turn its
 * links off.
 *
 * <p>Plain Java, so the host tests run it.
 */
final class DomainRules {
    /** What sysd found for a package; a package without one has nothing verified. */
    static final class Links {
        final boolean allowed;
        final long installedMs;
        final List<String> verified;

        Links(boolean allowed, long installedMs, List<String> verified) {
            this.allowed = allowed;
            this.installedMs = installedMs;
            this.verified = verified;
        }
    }

    /** An activity that matches a link, in the manifest's order. */
    static final class Match<T> {
        final T activity;
        final String packageName;

        Match(T activity, String packageName) {
            this.activity = activity;
            this.packageName = packageName;
        }
    }

    private DomainRules() {}

    /**
     * Whether one of the {@code verified} hosts covers {@code host}: the
     * same host, or for {@code *.example.com} that domain and what is below
     * it, never {@code badexample.com}.
     */
    static boolean covers(Collection<String> verified, String host) {
        if (host == null || host.isEmpty()) {
            return false;
        }
        String h = host.toLowerCase(Locale.ROOT);
        for (String v : verified) {
            if (v.startsWith("*.") ? h.endsWith(v.substring(1)) || h.equals(v.substring(2))
                    : h.equals(v)) {
                return true;
            }
        }
        return false;
    }

    /** Whether links to {@code host} open in the app that has {@code links}. */
    static boolean approved(Links links, String host) {
        return links != null && links.allowed && covers(links.verified, host);
    }

    /**
     * Which of the {@code matches} opens a link to {@code host}, or null for
     * the browser: of the approved apps the one installed last, and of its
     * activities the one declared last.
     */
    static <T> T choose(List<Match<T>> matches, String host,
            java.util.function.Function<String, Links> links) {
        String app = null;
        long latest = Long.MIN_VALUE;
        T chosen = null;
        for (Match<T> m : matches) {
            Links l = links.apply(m.packageName);
            if (!approved(l, host)) {
                continue;
            }
            if (m.packageName.equals(app) || l.installedMs > latest) {
                app = m.packageName;
                latest = l.installedMs;
                chosen = m.activity;
            }
        }
        return chosen;
    }
}
