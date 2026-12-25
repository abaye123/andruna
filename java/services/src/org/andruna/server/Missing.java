package org.andruna.server;

import java.util.HashMap;
import java.util.List;
import java.util.Map;

/**
 * Missing-function counters of the system server's services
 * (docs/spec/03-components.md): calls of unimplemented methods per calling
 * package, sent to sysd as {@code @andruna missing <package> <name> <calls>}
 * once a second; sysd adds them to that package's counters.
 */
public final class Missing {
    private static final Map<String, Long> sPending = new HashMap<>();
    private static Control sControl;
    private static Thread sFlusher;

    private Missing() {}

    static synchronized void start(Control control) {
        sControl = control;
        if (sFlusher != null) {
            return;
        }
        sFlusher = new Thread(() -> {
            while (true) {
                try {
                    Thread.sleep(1000);
                } catch (InterruptedException e) {
                    return;
                }
                flush();
            }
        }, "andruna-missing");
        sFlusher.setDaemon(true);
        sFlusher.start();
    }

    /** Counts one call of {@code name} from {@code uid}. */
    public static void count(int uid, String name) {
        String pkg = packageFor(uid);
        synchronized (Missing.class) {
            sPending.merge(pkg + " " + name, 1L, Long::sum);
        }
    }

    private static String packageFor(int uid) {
        Control c;
        synchronized (Missing.class) {
            c = sControl;
        }
        if (c != null) {
            List<Control.Pkg> p = c.packagesForUid(uid);
            if (!p.isEmpty()) {
                return p.get(0).name;
            }
        }
        // Callers sysd did not announce: system processes (the system
        // server itself, servicemanager) and anything else, counted for
        // the framework package.
        return "android";
    }

    /** Held from taking the pending counts until they are sent. */
    private static final Object FLUSH = new Object();

    /**
     * Drops the pending counts of {@code packageName}, whose data was
     * cleared; none of before is sent after this returns.
     */
    static void forget(String packageName) {
        synchronized (FLUSH) {
            synchronized (Missing.class) {
                sPending.keySet().removeIf(k -> k.startsWith(packageName + " "));
            }
        }
    }

    /** Sends the pending counts. */
    public static void flush() {
        synchronized (FLUSH) {
            send();
        }
    }

    private static void send() {
        Map<String, Long> out;
        synchronized (Missing.class) {
            if (sPending.isEmpty()) {
                return;
            }
            out = new HashMap<>(sPending);
            sPending.clear();
        }
        for (Map.Entry<String, Long> e : out.entrySet()) {
            Control.reply("missing " + e.getKey() + " " + e.getValue());
        }
    }
}
