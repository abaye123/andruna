package org.andruna.server;

import android.content.pm.SystemFeaturesCache;
import android.util.Slog;

import com.android.internal.os.ApplicationSharedMemory;

import java.lang.reflect.Field;
import java.util.Arrays;

import libcore.io.Memory;

/**
 * The system features in the memory every app maps, which a process copies
 * when it is bound. Android writes them once; here the user may turn Vulkan
 * off or on while Android runs (ADR 0265), and the next process gets the
 * new ones.
 */
final class SharedFeatures {
    private static final String TAG = "AndrunaSharedFeatures";

    /**
     * Where SharedMemory in com_android_internal_os_ApplicationSharedMemory.cpp
     * holds the versions: its static_assert fixes the offset. Checked against
     * what the memory says before anything is written.
     */
    private static final int OFFSET = 16;

    private final ApplicationSharedMemory mMemory;
    private int[] mWritten;

    SharedFeatures(ApplicationSharedMemory memory) {
        mMemory = memory;
        mWritten = current();
        memory.writeSystemFeaturesCache(mWritten);
    }

    private static int[] current() {
        return new SystemFeaturesCache(SystemFeatures.declared()).getSdkFeatureVersions();
    }

    /** Before a process is bound: the features as they are now. */
    synchronized void update() {
        int[] now = current();
        if (Arrays.equals(now, mWritten)) {
            return;
        }
        try {
            Field f = ApplicationSharedMemory.class.getDeclaredField("mPtr");
            f.setAccessible(true);
            long at = f.getLong(mMemory) + OFFSET;
            int[] there = new int[now.length];
            Memory.peekIntArray(at, there, 0, there.length, false);
            if (!Arrays.equals(there, mWritten)) {
                throw new IllegalStateException("the features are not where they are expected");
            }
            Memory.pokeIntArray(at, now, 0, now.length, false);
            mWritten = now;
            Slog.i(TAG, "the system features changed");
        } catch (ReflectiveOperationException | IllegalStateException e) {
            // Processes keep the features of the start.
            Slog.e(TAG, "cannot change the system features", e);
        }
    }
}
