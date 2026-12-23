package org.andruna.inuse;

import android.app.Activity;
import android.app.AppOpsManager;
import android.content.Context;
import android.content.Intent;
import android.content.pm.ServiceInfo;
import android.graphics.ImageFormat;
import android.hardware.camera2.CameraAccessException;
import android.hardware.camera2.CameraCaptureSession;
import android.hardware.camera2.CameraDevice;
import android.hardware.camera2.CameraManager;
import android.hardware.camera2.CaptureRequest;
import android.location.LocationManager;
import android.media.Image;
import android.media.ImageReader;
import android.os.Bundle;
import android.os.Handler;
import android.os.HandlerThread;
import android.os.Process;
import android.util.Log;

import java.util.List;
import java.util.concurrent.CountDownLatch;
import java.util.concurrent.TimeUnit;

/**
 * What an app gets of the camera, the microphone and the location while it
 * is in use and after, for crates/andruna-sysd/tests/while_in_use.rs. It
 * says whenever that changes ("inuse: now ..."), also without an activity:
 * its process goes on. The first activity shows the camera, starts a
 * foreground service of the microphone type and finishes; a while later the
 * service stops, and the app tries to start it again from the background.
 */
public class MainActivity extends Activity {
    private static boolean sWatches;
    private static Handler sCamera;

    static void say(String s) {
        Log.w("InUse", "inuse: " + s);
    }

    @Override
    protected void onCreate(Bundle state) {
        super.onCreate(state);
        say("activity");
        Context app = getApplicationContext();
        if (sWatches) {
            // The test brought it back: it stays.
            return;
        }
        sWatches = true;
        HandlerThread t = new HandlerThread("camera");
        t.start();
        sCamera = new Handler(t.getLooper());
        new Thread(() -> watch(app)).start();
        new Thread(() -> script(app)).start();
    }

    /** The activity's state was said once with everything allowed. */
    private static final CountDownLatch sHadAll = new CountDownLatch(1);

    private void script(Context app) {
        try {
            preview(app);
            startForegroundService(new Intent(app, Recorder.class).putExtra(Recorder.TYPE,
                    ServiceInfo.FOREGROUND_SERVICE_TYPE_MICROPHONE));
            // The service is in the foreground before the activity goes, and
            // the app had everything: Windows' first answer about the
            // location can take many seconds.
            Thread.sleep(3_000);
            if (!sHadAll.await(100, TimeUnit.SECONDS)) {
                say("failed: not everything in use");
            }
            say("finish");
            runOnUiThread(this::finish);
            Thread.sleep(12_000);
            app.stopService(new Intent(app, Recorder.class));
            say("stopped");
            Thread.sleep(8_000);
            app.startForegroundService(new Intent(app, Recorder.class).putExtra(Recorder.TYPE,
                    ServiceInfo.FOREGROUND_SERVICE_TYPE_MICROPHONE));
        } catch (Exception e) {
            say("failed " + e);
        }
    }

    /** Shows the camera until it is taken away. */
    private static void preview(Context app) throws Exception {
        CountDownLatch frames = new CountDownLatch(3);
        ImageReader reader = ImageReader.newInstance(640, 480, ImageFormat.YUV_420_888, 3);
        reader.setOnImageAvailableListener(r -> {
            try (Image i = r.acquireLatestImage()) {
                frames.countDown();
            }
        }, sCamera);
        CameraManager m = app.getSystemService(CameraManager.class);
        m.openCamera(m.getCameraIdList()[0], new CameraDevice.StateCallback() {
            @Override
            public void onOpened(CameraDevice d) {
                try {
                    d.createCaptureSession(List.of(reader.getSurface()),
                            new CameraCaptureSession.StateCallback() {
                                @Override
                                public void onConfigured(CameraCaptureSession s) {
                                    try {
                                        CaptureRequest.Builder b = d.createCaptureRequest(
                                                CameraDevice.TEMPLATE_PREVIEW);
                                        b.addTarget(reader.getSurface());
                                        s.setRepeatingRequest(b.build(), null, sCamera);
                                    } catch (CameraAccessException e) {
                                        say("failed " + e);
                                    }
                                }

                                @Override
                                public void onConfigureFailed(CameraCaptureSession s) {
                                    say("failed session");
                                }
                            }, sCamera);
                } catch (CameraAccessException e) {
                    say("failed " + e);
                }
            }

            @Override
            public void onDisconnected(CameraDevice d) {
                say("camera taken away");
                d.close();
            }

            @Override
            public void onError(CameraDevice d, int error) {
                say("camera error " + error);
                d.close();
            }
        }, sCamera);
        say(frames.await(60, TimeUnit.SECONDS) ? "camera shows" : "failed: no frames");
    }

    private static void watch(Context app) {
        String said = "";
        app.getSystemService(AppOpsManager.class).startWatchingMode(
                AppOpsManager.OPSTR_CAMERA, null, AppOpsManager.WATCH_FOREGROUND_CHANGES,
                (op, pkg) -> say("told " + op + " " + pkg));
        while (true) {
            AppOpsManager ops = app.getSystemService(AppOpsManager.class);
            String now = "microphone=" + ops.checkOpNoThrow(AppOpsManager.OPSTR_RECORD_AUDIO,
                    Process.myUid(), app.getPackageName())
                    + " raw=" + ops.unsafeCheckOpRawNoThrow(AppOpsManager.OPSTR_RECORD_AUDIO,
                            Process.myUid(), app.getPackageName())
                    + " held=" + app.checkSelfPermission("android.permission.RECORD_AUDIO")
                    + " camera=" + ops.checkOpNoThrow(AppOpsManager.OPSTR_CAMERA,
                            Process.myUid(), app.getPackageName())
                    + " location=" + located(app);
            if (!now.equals(said)) {
                said = now;
                String open = open(app);
                say("now " + now + " open=" + open);
                if (now.endsWith("location=true") && open.equals("yes")) {
                    sHadAll.countDown();
                }
            }
            try {
                Thread.sleep(200);
            } catch (InterruptedException e) {
                return;
            }
        }
    }

    private static boolean located(Context app) {
        return app.getSystemService(LocationManager.class)
                .getLastKnownLocation(LocationManager.NETWORK_PROVIDER) != null;
    }

    /** What opening the second camera gives. */
    private static String open(Context app) {
        CountDownLatch done = new CountDownLatch(1);
        String[] r = {"nothing"};
        try {
            CameraManager m = app.getSystemService(CameraManager.class);
            m.openCamera(m.getCameraIdList()[1], new CameraDevice.StateCallback() {
                @Override
                public void onOpened(CameraDevice d) {
                    r[0] = "yes";
                    d.close();
                    done.countDown();
                }

                @Override
                public void onDisconnected(CameraDevice d) {
                    r[0] = "disconnected";
                    d.close();
                    done.countDown();
                }

                @Override
                public void onError(CameraDevice d, int error) {
                    r[0] = "error" + error;
                    done.countDown();
                }
            }, sCamera);
            done.await(20, TimeUnit.SECONDS);
        } catch (CameraAccessException e) {
            r[0] = "refused" + e.getReason();
        } catch (InterruptedException e) {
            r[0] = "interrupted";
        }
        return r[0];
    }
}
