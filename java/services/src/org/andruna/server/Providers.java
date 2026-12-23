package org.andruna.server;

import android.app.ContentProviderHolder;
import android.content.pm.ProviderInfo;
import android.os.Binder;
import android.os.IBinder;
import android.util.Slog;

import java.util.HashMap;
import java.util.List;
import java.util.Map;

/**
 * The content providers app processes published, and who gets them (ADR
 * 0196), as Android's ContentProviderHelper: a caller that may not use the
 * provider at all gets Android's SecurityException, and a provider whose
 * app does not run has its process started, without a window.
 */
final class Providers {
    private static final String TAG = "AndrunaProviders";
    /** How long a provider's process may take (ContentResolver's timeout). */
    static final long PUBLISH_TIMEOUT_MS = 20_000;

    /** Starts the process of a package; false when it did not come in time. */
    interface Starter {
        boolean start(ProcessKey process, long timeoutMs);
    }

    /** A provider and the process that published it. */
    private static final class Published {
        final ContentProviderHolder holder;
        final int pid;

        Published(ContentProviderHolder holder, int pid) {
            this.holder = holder;
            this.pid = pid;
        }
    }

    private final Packages mPackages;
    private final UriGrants mGrants;
    private final Starter mStarter;
    /** By authority; also the lock the waiting callers wait on. */
    private final Map<String, Published> mPublished = new HashMap<>();

    /** The uses of providers by other processes: work of the provider's process. */
    private final ProviderConnections mUses = new ProviderConnections();
    private final Runnable mUsesChanged;

    /** {@code usesChanged} runs when a process uses a provider that it did not, or no more. */
    Providers(Packages packages, UriGrants grants, Starter starter, Runnable usesChanged) {
        mPackages = packages;
        mGrants = grants;
        mStarter = starter;
        mUsesChanged = usesChanged;
    }

    /**
     * {@link #get} for an app process, which says when it no longer uses the
     * provider ({@link #ref}).
     */
    ContentProviderHolder connect(String authority, int uid, int pid, String callingPackage,
            boolean stable) {
        ContentProviderHolder h = get(authority, uid, pid, callingPackage);
        if (h == null || h.provider == null) {
            return h;
        }
        synchronized (mPublished) {
            Published p = mPublished.get(authority);
            if (p == null || p.holder != h || p.pid == pid) {
                // Its process just ended, or it is the caller's own.
                return h;
            }
            ContentProviderHolder counted = new ContentProviderHolder(h.info);
            counted.provider = h.provider;
            counted.connection = (IBinder) mUses.acquire(pid, p.pid, p, stable, Binder::new);
            counted.noReleaseNeeded = false;
            h = counted;
        }
        mUsesChanged.run();
        return h;
    }

    /** {@code pid} uses the provider of {@code connection} so much more or less. */
    boolean ref(int pid, IBinder connection, int stable, int unstable) {
        boolean known = mUses.ref(pid, connection, stable, unstable);
        mUsesChanged.run();
        return known;
    }

    /** Who uses the providers of the processes {@code facts}, by pid. */
    void addFacts(Map<Integer, ProcessRanking.Facts> facts) {
        mUses.addFacts(facts);
    }

    /** The provider of {@code authority} for a caller, or null when there is none. */
    ContentProviderHolder get(String authority, int uid, int pid, String callingPackage) {
        ProviderInfo pi = mGrants.provider(authority);
        if (pi == null) {
            return null;
        }
        String denied = mGrants.denial(pi, uid, pid, callingPackage);
        if (denied != null) {
            Slog.w(TAG, denied);
            throw new SecurityException(denied);
        }
        ContentProviderHolder h = published(authority);
        if (h != null) {
            return h;
        }
        if (pi.applicationInfo.uid == uid) {
            // Its own process has not installed it yet: it makes the
            // instance itself (ContentProviderRecord.canRunHere).
            return new ContentProviderHolder(pi);
        }
        if (!pi.applicationInfo.processName.equals(pi.processName)) {
            // An app has one process here; what is declared for another
            // one is never published.
            Slog.w(TAG, authority + " belongs to the process " + pi.processName
                    + ", which is not started");
            return null;
        }
        long end = System.currentTimeMillis() + PUBLISH_TIMEOUT_MS;
        if (!mStarter.start(new ProcessKey(pi.packageName, pi.processName), PUBLISH_TIMEOUT_MS)) {
            return null;
        }
        synchronized (mPublished) {
            Published p;
            while ((p = mPublished.get(authority)) == null) {
                long left = end - System.currentTimeMillis();
                if (left <= 0) {
                    Slog.w(TAG, "timeout waiting for provider " + authority);
                    return null;
                }
                try {
                    mPublished.wait(left);
                } catch (InterruptedException e) {
                    Thread.currentThread().interrupt();
                    return null;
                }
            }
            return p.holder;
        }
    }

    private ContentProviderHolder published(String authority) {
        synchronized (mPublished) {
            Published p = mPublished.get(authority);
            return p != null ? p.holder : null;
        }
    }

    /**
     * The process {@code pid} of {@code uid} installed its providers. Only
     * authorities its own package declares count, with what the system
     * knows of them, not what the process says.
     */
    void publish(List<ContentProviderHolder> providers, int uid, int pid) {
        if (providers == null) {
            return;
        }
        Map<String, Published> ok = new HashMap<>();
        for (ContentProviderHolder h : providers) {
            if (h == null || h.info == null || h.info.authority == null || h.provider == null) {
                continue;
            }
            for (String a : h.info.authority.split(";")) {
                ProviderInfo pi = mGrants.provider(a);
                if (pi == null || pi.applicationInfo.uid != uid) {
                    Slog.w(TAG, "uid " + uid + " published " + a
                            + ", which is not a provider of its package");
                    continue;
                }
                ContentProviderHolder own = new ContentProviderHolder(pi);
                own.provider = h.provider;
                own.connection = h.connection;
                own.noReleaseNeeded = h.noReleaseNeeded;
                ok.put(a, new Published(own, pid));
            }
        }
        synchronized (mPublished) {
            mPublished.putAll(ok);
            mPublished.notifyAll();
        }
    }

    void processDied(int pid) {
        synchronized (mPublished) {
            mPublished.values().removeIf(p -> p.pid == pid);
        }
        mUses.processDied(pid);
    }
}
