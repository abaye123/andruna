package org.andruna.server;

/**
 * When a download that did not end starts again, and on which network
 * (ADR 0220): the rules of Android's DownloadInfo and DownloadThread.
 * sysd decides whether an attempt that failed is followed by another one
 * (crates/andruna-sysd downloads/resume.rs). Plain Java, so the host tests
 * run it.
 */
public final class DownloadRetry {
    /** Constants.RETRY_FIRST_DELAY: before the second attempt; it doubles from there. */
    static final long FIRST_DELAY_MS = 30_000;
    /** DownloadManager.Request.NETWORK_WIFI. */
    private static final int NETWORK_WIFI = 2;

    private DownloadRetry() {}

    /** Whether {@code r} may only use a network that is not metered. */
    static boolean unmeteredOnly(DownloadRows.Row r) {
        return !r.allowMetered || r.allowedNetworkTypes == NETWORK_WIFI;
    }

    /** Whether {@code r} may use {@code n}, the PC's network now; null for none. */
    static boolean allows(DownloadRows.Row r, NetworkState n) {
        return n != null && !(unmeteredOnly(r) && n.metered) && !(!r.allowRoaming && n.roaming);
    }

    /**
     * The status {@code r} waits with when sysd says {@code status}: a
     * retry needs no delay but a network when there is none now, and one
     * that needs an unmetered network says so.
     */
    static int waiting(DownloadRows.Row r, int status, boolean connected) {
        int s = status;
        if (s == DownloadRows.STATUS_WAITING_TO_RETRY && !connected) {
            s = DownloadRows.STATUS_WAITING_FOR_NETWORK;
        }
        if (s == DownloadRows.STATUS_WAITING_FOR_NETWORK && unmeteredOnly(r)) {
            s = DownloadRows.STATUS_QUEUED_FOR_WIFI;
        }
        return s;
    }

    /**
     * The milliseconds until {@code r} may start again at the wall clock's
     * {@code now}: from its last change, what a 503 asked, else 30 s
     * doubled for each failure, and up to half more by {@code random} (0 to
     * 1). Never more than that whole delay, also when the clock was set
     * back.
     */
    static long latency(DownloadRows.Row r, long now, double random) {
        if (r.status != DownloadRows.STATUS_WAITING_TO_RETRY || r.failed <= 0) {
            return 0;
        }
        long delay = r.retryAfter > 0 ? r.retryAfter * 1000L
                : FIRST_DELAY_MS << Math.min(r.failed - 1, 10);
        delay += (long) (random * (delay / 2));
        return Math.max(0, Math.min(delay, r.lastModified + delay - now));
    }
}
