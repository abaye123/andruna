package org.andruna.server;

import java.util.ArrayList;
import java.util.LinkedHashSet;
import java.util.List;
import java.util.Set;

/**
 * The content trigger of a job (JobInfo.addTriggerContentUri), as
 * Android's ContentObserverController and JobStatus decide it: the job
 * waits until one of its URIs changes and then for a pause in the changes
 * (the update delay), but no longer than the maximum delay after the first
 * one. The job is told what changed. What changes while it runs is kept
 * for the job that the app schedules in its place, which then runs at
 * once; that is how an app follows its content without missing a change.
 *
 * <p>Times are elapsed realtime in ms. {@code U} is the type of a URI. Not
 * thread-safe: the job scheduler calls it with its lock held.
 */
final class ContentTrigger<U> {
    private static final long DEFAULT_UPDATE_DELAY_MS = 10_000;
    private static final long MIN_UPDATE_DELAY_MS = 500;
    private static final long DEFAULT_MAX_DELAY_MS = 2 * 60_000;
    private static final long MIN_MAX_DELAY_MS = 1_000;
    /** More URIs are not reported (their authority is). */
    static final int MAX_URIS = 50;
    /** With so many changed URIs the job does not wait for a pause. */
    static final int URGENT_URIS = 40;

    private final long mUpdateDelay;
    private final long mMaxDelay;
    private Set<U> mUris = new LinkedHashSet<>();
    private Set<String> mAuthorities = new LinkedHashSet<>();
    /** What the run in progress was told. */
    private Set<U> mToldUris = new LinkedHashSet<>();
    private Set<String> mToldAuthorities = new LinkedHashSet<>();
    /** When the job may run; MAX_VALUE while nothing changed. */
    private long mDue = Long.MAX_VALUE;
    /** The end of the maximum delay; MAX_VALUE while no change waits. */
    private long mLatest = Long.MAX_VALUE;

    /** With JobInfo's delays; a negative one is the default. */
    ContentTrigger(long updateDelay, long maxDelay) {
        mUpdateDelay = updateDelay < 0 ? DEFAULT_UPDATE_DELAY_MS
                : Math.max(updateDelay, MIN_UPDATE_DELAY_MS);
        mMaxDelay = maxDelay < 0 ? DEFAULT_MAX_DELAY_MS : Math.max(maxDelay, MIN_MAX_DELAY_MS);
    }

    /** {@code uri} changed. */
    void changed(long now, U uri, String authority) {
        if (mUris.size() < MAX_URIS) {
            mUris.add(uri);
        }
        mAuthorities.add(authority);
        if (mDue <= now) {
            return; // it may run already
        }
        if (mLatest == Long.MAX_VALUE) {
            mLatest = now + mMaxDelay;
        }
        mDue = mUris.size() >= URGENT_URIS ? now : Math.min(now + mUpdateDelay, mLatest);
    }

    /** When the job may run; MAX_VALUE while nothing changed. */
    long due() {
        return mDue;
    }

    /** The job starts: it is told the changes so far, and waits for others from now on. */
    void started() {
        mToldUris = mUris;
        mToldAuthorities = mAuthorities;
        mUris = new LinkedHashSet<>();
        mAuthorities = new LinkedHashSet<>();
        mDue = Long.MAX_VALUE;
        mLatest = Long.MAX_VALUE;
    }

    /** The URIs the started job is told; null when none changed (its deadline came). */
    List<U> toldUris() {
        return mToldAuthorities.isEmpty() ? null : new ArrayList<>(mToldUris);
    }

    /** The authorities the started job is told; null when none changed. */
    List<String> toldAuthorities() {
        return mToldAuthorities.isEmpty() ? null : new ArrayList<>(mToldAuthorities);
    }

    /** The started job is to run again: it is told the same changes again, and those since. */
    void again(long now) {
        mToldUris.addAll(mUris);
        mToldAuthorities.addAll(mAuthorities);
        take(mToldUris, mToldAuthorities, now);
        mToldUris = new LinkedHashSet<>();
        mToldAuthorities = new LinkedHashSet<>();
    }

    /**
     * This job was scheduled in place of {@code last}'s: the changes that
     * one was not told are this one's, which then does not wait.
     */
    void replaces(ContentTrigger<U> last, long now) {
        take(last.mUris, last.mAuthorities, now);
    }

    private void take(Set<U> uris, Set<String> authorities, long now) {
        mUris = new LinkedHashSet<>(uris);
        mAuthorities = new LinkedHashSet<>(authorities);
        mDue = mAuthorities.isEmpty() ? Long.MAX_VALUE : now;
        mLatest = Long.MAX_VALUE;
    }
}
