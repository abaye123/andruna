package org.andruna.server;

import java.util.HashSet;
import java.util.Set;
import java.util.function.IntPredicate;

/**
 * Who muted the microphone (ADR 0273). It is muted for every app while a
 * process that muted it runs; any app turns it on again for all. A phone
 * keeps the mute of an app that ended; here nothing shows the user that the
 * microphone is muted, so it ends with that app. Plain Java, so it is tested
 * on the host (MicrophoneMuteTest).
 */
final class MicrophoneMute {
    private final IntPredicate mRuns;
    /** The process ids of those that muted it. */
    private final Set<Integer> mMuters = new HashSet<>();

    /** {@code runs}: whether an app process of that id runs, false before {@link #ended}. */
    MicrophoneMute(IntPredicate runs) {
        mRuns = runs;
    }

    synchronized boolean muted() {
        return !mMuters.isEmpty();
    }

    /** The process {@code pid} mutes it or turns it on; whether that changed it. */
    synchronized boolean set(int pid, boolean on) {
        boolean before = muted();
        if (!on) {
            mMuters.clear();
        } else if (mRuns.test(pid)) {
            // A call that is handled after its process ended would stay.
            mMuters.add(pid);
        }
        return muted() != before;
    }

    /** The process {@code pid} ended; whether that turned it on. */
    synchronized boolean ended(int pid) {
        return mMuters.remove(pid) && !muted();
    }
}
