package org.andruna.server;

import java.util.Set;
import java.util.TreeSet;
import java.util.function.Consumer;
import java.util.function.Supplier;

/**
 * Tells sysd which apps get the location through another app (microG), for
 * the indicator on their windows (ADR 0145): at once when an app is served,
 * and again every renewal interval while an op for it is in progress. There
 * is no message for the end: sysd's indicator goes off by itself when the
 * renewals stop, also when the system server dies. Needs no framework.
 *
 * <p>The telling waits for sysd, so it has its own thread; a binder thread
 * only leaves a name here. Apps served often are told of at most once per
 * gap.
 */
final class ServedApps {
    private final Supplier<? extends Set<String>> mInProgress;
    private final Consumer<String> mTell;
    private final long mRenewMs;
    private final long mGapMs;
    private final Set<String> mServed = new TreeSet<>();
    private Thread mThread;

    /**
     * @param inProgress the apps an op is in progress for now
     * @param tell tells sysd that an app is served
     */
    ServedApps(Supplier<? extends Set<String>> inProgress, Consumer<String> tell, long renewMs,
            long gapMs) {
        mInProgress = inProgress;
        mTell = tell;
        mRenewMs = renewMs;
        mGapMs = gapMs;
    }

    /** {@code packageName} was served, or an op started for it. */
    synchronized void served(String packageName) {
        mServed.add(packageName);
        if (mThread == null) {
            mThread = new Thread(this::loop, "andruna-served-apps");
            mThread.setDaemon(true);
            mThread.start();
        }
        notifyAll();
    }

    private void loop() {
        boolean renew = false;
        try {
            while (true) {
                Set<String> tell;
                synchronized (this) {
                    if (mServed.isEmpty()) {
                        // An op in progress is told of again; else only news wake this.
                        wait(renew ? mRenewMs : 0);
                    }
                    tell = new TreeSet<>(mServed);
                    mServed.clear();
                }
                Set<String> inProgress = mInProgress.get();
                renew = !inProgress.isEmpty();
                tell.addAll(inProgress);
                tell.forEach(mTell);
                Thread.sleep(mGapMs);
            }
        } catch (InterruptedException e) {
            // The system server ends.
        }
    }
}
