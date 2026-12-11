package org.andruna.faults;

import android.app.Activity;
import android.app.ActivityManager;
import android.graphics.Bitmap;
import android.os.Bundle;
import android.os.Handler;
import android.os.ParcelFileDescriptor;
import android.system.Os;
import android.util.Log;
import android.view.PixelCopy;

import java.io.File;
import java.io.FileDescriptor;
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
                // A copy of the window's picture, as session recorders make
                // it: it fails (Andruna's window keeps no frame) and closes
                // no descriptor it does not own (issue 81).
                PixelCopy.request(getWindow(), Bitmap.createBitmap(64, 64,
                        Bitmap.Config.ARGB_8888), result -> {
                    try {
                        Log.w("FaultTest", "faults: copy " + result + " input "
                                + Os.readlink("/proc/self/fd/0"));
                        descriptors();
                    } catch (Exception e) {
                        Log.e("FaultTest", "faults: " + e);
                    }
                }, new Handler());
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

    private void descriptors() throws Exception {
        // Descriptor 0 is /dev/null; somebody closes it, and neither
        // an open nor a socket gets its number.
        String input = Os.readlink("/proc/self/fd/0") + " read "
                + Os.read(FileDescriptor.in, new byte[4], 0, 4);
        ParcelFileDescriptor.adoptFd(0).close();
        ParcelFileDescriptor file = ParcelFileDescriptor.open(
                new File(getPackageCodePath()), ParcelFileDescriptor.MODE_READ_ONLY);
        ParcelFileDescriptor socket = ParcelFileDescriptor.createSocketPair()[0];
        Log.w("FaultTest", "faults: input " + input + " file " + (file.getFd() > 2)
                + " socket " + (socket.getFd() > 2));
        // Somebody puts a file there after all, and two owners adopt
        // it: fdsan ends the process.
        Os.dup2(file.getFileDescriptor(), 0);
        ParcelFileDescriptor.adoptFd(0);
        ParcelFileDescriptor.adoptFd(0);
    }
}
