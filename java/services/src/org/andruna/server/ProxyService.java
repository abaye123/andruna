package org.andruna.server;

import android.util.Slog;

import com.android.net.IProxyService;

import java.util.HashMap;
import java.util.Map;

/**
 * {@code com.android.net.IProxyService}: the PAC resolver Android's
 * {@code PacProxySelector} asks when the proxy is a PAC script (ADR 0148).
 * Windows evaluates the script, or finds one by automatic detection: the
 * service asks sysd ({@code proxy-resolve <token> <url>}), which answers
 * {@code proxy-answer <token> <answer>} with Android's answer format
 * ({@code PROXY host:port; DIRECT}). Without an answer in time: null, so
 * the selector connects directly, as Android does without the service.
 *
 * <p>setPacFile: ignored (the script is Windows', not set by Android).
 */
public final class ProxyService extends IProxyService.Stub {
    public static final String NAME = "com.android.net.IProxyService";
    private static final String TAG = "AndrunaProxy";
    /** WPAD and a script fetch may take a few seconds. */
    private static final long TIMEOUT_MS = 30_000;

    private static final Object LOCK = new Object();
    private static final Map<Long, String> sAnswers = new HashMap<>();
    private static final java.util.Set<Long> sWaiting = new java.util.HashSet<>();
    private static long sNextToken = 1;

    /** A {@code proxy-answer} line's token and answer. */
    static void onAnswer(long token, String answer) {
        synchronized (LOCK) {
            if (sWaiting.contains(token)) {
                sAnswers.put(token, answer);
                LOCK.notifyAll();
            }
        }
    }

    @Override
    public String resolvePacFile(String host, String url) {
        if (url == null || url.isEmpty() || url.indexOf(' ') >= 0 || url.indexOf('\n') >= 0) {
            return null;
        }
        long token;
        synchronized (LOCK) {
            token = sNextToken++;
            sWaiting.add(token);
        }
        Control.reply("proxy-resolve " + token + " " + url);
        long end = System.currentTimeMillis() + TIMEOUT_MS;
        synchronized (LOCK) {
            try {
                while (!sAnswers.containsKey(token)) {
                    long left = end - System.currentTimeMillis();
                    if (left <= 0) {
                        Slog.w(TAG, "no PAC answer in " + TIMEOUT_MS + " ms");
                        return null;
                    }
                    try {
                        LOCK.wait(left);
                    } catch (InterruptedException e) {
                        return null;
                    }
                }
                return sAnswers.remove(token);
            } finally {
                sWaiting.remove(token);
                sAnswers.remove(token);
            }
        }
    }

    @Override
    public void setPacFile(String scriptContents) {
        // Windows evaluates its own script.
    }
}
