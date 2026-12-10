package org.andruna.faults;

import android.app.Activity;
import android.app.ActivityManager;
import android.os.Bundle;
import android.os.Handler;
import android.os.ParcelFileDescriptor;
import android.util.Log;

import java.io.File;
import java.lang.reflect.Field;

/**
 * Crashes in native code (crates/andruna-sysd/tests/exit_records.rs), a
 * different way on each start, by the number of its exit records.
 */
public class MainActivity extends Activity {
    @Override
    protected void onCreate(Bundle state) {
        super.onCreate(state);
        int step = getSystemService(ActivityManager.class)
                .getHistoricalProcessExitReasons(null, 0, 0).size();
        Log.w("FaultTest", "faults: run " + step);
        new Handler().postDelayed(() -> {
            try {
                run(step);
            } catch (Exception e) {
                Log.e("FaultTest", "faults: " + e);
            }
        }, 1_000);
    }

    private void run(int step) throws Exception {
        switch (step) {
            case 0:
                // Somebody closes descriptor 0, the next open gets it, and
                // two owners adopt it: fdsan ends the process.
                ParcelFileDescriptor.adoptFd(0).close();
                ParcelFileDescriptor first = ParcelFileDescriptor.open(
                        new File(getPackageCodePath()), ParcelFileDescriptor.MODE_READ_ONLY);
                Log.w("FaultTest", "faults: opened " + first.getFd());
                ParcelFileDescriptor.adoptFd(first.getFd());
                break;
            case 1:
                // A write to what Windows answers a system call made with
                // the app's own instruction.
                Class<?> c = Class.forName("sun.misc.Unsafe");
                Field f = c.getDeclaredField("theUnsafe");
                f.setAccessible(true);
                c.getMethod("putByte", long.class, byte.class)
                        .invoke(f.get(null), 0xffffffffc0000005L, (byte) 1);
                break;
            default:
                Log.w("FaultTest", "faults: waiting");
        }
    }
}
