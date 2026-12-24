package org.andruna.camerandk;

import android.app.Activity;
import android.graphics.ImageFormat;
import android.hardware.camera2.CameraCharacteristics;
import android.hardware.camera2.CameraManager;
import android.media.ImageReader;
import android.os.Bundle;
import android.util.Log;
import android.view.Surface;

/**
 * The NDK's camera library beside CameraManager (src/jni/camerandk.c). Each
 * step is one line of the log; crates/andruna-sysd/tests/camera_ndk_app.rs
 * reads them.
 */
public class MainActivity extends Activity {
    static void report(String s) {
        Log.w("CameraNdk", "camerandk: " + s);
    }

    private interface Step {
        Object run() throws Exception;
    }

    static void step(String name, Step s) {
        try {
            report(name + ": " + s.run());
        } catch (Throwable e) {
            report(name + ": " + e);
        }
    }

    /** What the manager lists, and its answers about a camera it does not. */
    static native String cameras(String id);

    /** What the library reads of the characteristics Java has. */
    static native String metadata(CameraCharacteristics c);

    /** A null for an object that is no metadata. */
    static native boolean isMetadata(Object o);

    /** Outputs and targets for two windows. */
    static native String outputs(Surface a, Surface b);

    @Override
    protected void onCreate(Bundle state) {
        super.onCreate(state);
        new Thread(() -> {
            run();
            report("ready");
        }, "camerandk").start();
    }

    void run() {
        CameraManager m = getSystemService(CameraManager.class);
        step("load", () -> {
            System.loadLibrary("camerandk");
            return "ok";
        });
        step("java", () -> m.getCameraIdList().length + " of level "
                + m.getCameraCharacteristics("0")
                        .get(CameraCharacteristics.INFO_SUPPORTED_HARDWARE_LEVEL));
        step("ndk", () -> cameras(m.getCameraIdList()[0]));
        for (int i = 0; i < 2; i++) {
            String id = String.valueOf(i);
            step("metadata " + id, () -> metadata(m.getCameraCharacteristics(id)));
        }
        step("other object", () -> isMetadata(m));
        step("outputs", () -> {
            try (ImageReader a = ImageReader.newInstance(64, 64, ImageFormat.YUV_420_888, 1);
                    ImageReader b = ImageReader.newInstance(32, 32, ImageFormat.YUV_420_888, 1)) {
                return outputs(a.getSurface(), b.getSurface());
            }
        });
    }
}
