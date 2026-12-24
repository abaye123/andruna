package org.andruna.platform;

import android.Manifest;
import android.app.Activity;
import android.content.ContentResolver;
import android.content.Intent;
import android.content.pm.PermissionGroupInfo;
import android.content.pm.PermissionInfo;
import android.content.pm.ResolveInfo;
import android.text.AndroidCharacter;
import android.text.TextUtils;

import dalvik.system.PathClassLoader;
import android.content.ContentValues;
import android.graphics.Bitmap;
import android.graphics.Color;
import android.net.Uri;
import android.content.pm.PackageInfo;
import android.content.pm.PackageManager;
import android.database.Cursor;
import android.media.MediaMetadata;
import android.media.session.MediaController;
import android.media.session.MediaSession;
import android.media.session.MediaSessionManager;
import android.media.session.PlaybackState;
import android.net.ConnectivityManager;
import android.net.Network;
import android.os.Bundle;
import android.os.FileUtils;
import android.os.Handler;
import android.os.Looper;
import android.os.ParcelFileDescriptor;
import android.os.storage.StorageManager;
import android.provider.MediaStore;
import android.system.Os;
import android.util.Log;

import java.io.ByteArrayOutputStream;
import java.io.File;
import java.io.FileInputStream;
import java.io.FileOutputStream;
import java.io.InputStream;
import java.io.OutputStream;
import java.io.RandomAccessFile;
import java.nio.file.Files;
import java.util.Arrays;
import java.util.List;
import java.util.Random;
import java.util.concurrent.CountDownLatch;
import java.util.concurrent.TimeUnit;

/**
 * The platform services test app (crates/andruna-sysd/tests/platform_services.rs):
 * what music, video and media apps ask of the platform at start (ADR 0128),
 * each step reported at warning level as "platform: <step> <result>", then
 * "platform: done". A failure reports the exception.
 */
public class MainActivity extends Activity {
    private static final String TAG = "PlatformTest";
    /** The permission and the group the app declares. */
    private static final String PROBE = "org.andruna.platform.PROBE";
    private static final String PROBE_GROUP = "org.andruna.platform.group.PROBE";

    static void report(String s) {
        Log.w(TAG, "platform: " + s);
    }

    private interface Step {
        void run() throws Exception;
    }

    private static void step(String name, Step s) {
        try {
            s.run();
        } catch (Throwable e) {
            report(name + " failed " + e);
        }
    }

    @Override
    protected void onCreate(Bundle state) {
        super.onCreate(state);
        new Thread(this::probe, "platform-probe").start();
    }

    private void probe() {
        // An image or media cache sized from the storage quota.
        step("quota", () -> {
            StorageManager sm = getSystemService(StorageManager.class);
            long q = sm.getCacheQuotaBytes(sm.getUuidForPath(getCacheDir()));
            report("quota " + q);
        });

        // ICU's character data through the framework (issue 154).
        step("characters", () -> {
            byte[] dirs = new byte[2];
            AndroidCharacter.getDirectionalities(new char[] {'a', '\u05d0'}, dirs, 2);
            report("characters mirror " + AndroidCharacter.getMirror('(')
                    + AndroidCharacter.getMirror('a') + " directions " + dirs[0] + " " + dirs[1]);
        });

        // A network callback, as image loaders and players register.
        step("callback", () -> {
            ConnectivityManager cm = getSystemService(ConnectivityManager.class);
            CountDownLatch available = new CountDownLatch(1);
            ConnectivityManager.NetworkCallback cb = new ConnectivityManager.NetworkCallback() {
                @Override
                public void onAvailable(Network network) {
                    available.countDown();
                }
            };
            cm.registerDefaultNetworkCallback(cb, new Handler(Looper.getMainLooper()));
            boolean got = available.await(10, TimeUnit.SECONDS);
            cm.unregisterNetworkCallback(cb);
            report("callback available " + got + " unregistered");
        });

        // The media store: audio files, and its version.
        step("mediastore", () -> {
            String[] cols = {MediaStore.Audio.Media._ID, MediaStore.Audio.Media.TITLE,
                    MediaStore.Audio.Media.ARTIST};
            try (Cursor c = getContentResolver().query(
                    MediaStore.Audio.Media.EXTERNAL_CONTENT_URI, cols, null, null, null)) {
                report("mediastore rows " + (c == null ? "null" : c.getCount())
                        + " columns " + (c == null ? 0 : c.getColumnCount()));
            }
            report("mediastore version " + !MediaStore.getVersion(this).isEmpty());
        });

        // A picture saved as apps save on Android 10 and later (ADR 0128):
        // a pending item, its file written, published, read back.
        step("mediastore image", () -> {
            Bitmap b = Bitmap.createBitmap(32, 24, Bitmap.Config.ARGB_8888);
            b.eraseColor(Color.rgb(200, 120, 40));
            ByteArrayOutputStream jpeg = new ByteArrayOutputStream();
            b.compress(Bitmap.CompressFormat.JPEG, 90, jpeg);
            byte[] want = jpeg.toByteArray();
            ContentResolver cr = getContentResolver();
            Uri images = MediaStore.Images.Media.getContentUri(
                    MediaStore.VOLUME_EXTERNAL_PRIMARY);
            ContentValues v = new ContentValues();
            v.put(MediaStore.MediaColumns.DISPLAY_NAME, "probe");
            v.put(MediaStore.MediaColumns.MIME_TYPE, "image/jpeg");
            v.put(MediaStore.MediaColumns.RELATIVE_PATH, "Pictures/Probe");
            v.put(MediaStore.MediaColumns.IS_PENDING, 1);
            Uri item = cr.insert(images, v);
            String[] cols = {MediaStore.MediaColumns.DATA, MediaStore.MediaColumns.SIZE};
            boolean hidden;
            // Not in its collection, but there at its own address.
            try (Cursor c = cr.query(images, cols, "_id=?",
                         new String[] {item.getLastPathSegment()}, null);
                    Cursor own = cr.query(item, cols, null, null)) {
                hidden = c.getCount() == 0 && own.getCount() == 1;
            }
            try (OutputStream out = cr.openOutputStream(item)) {
                out.write(want);
            }
            ContentValues done = new ContentValues();
            done.put(MediaStore.MediaColumns.IS_PENDING, 0);
            int updated = cr.update(item, done, null, null);
            String path;
            long size;
            try (Cursor c = cr.query(item, cols, null, null)) {
                c.moveToFirst();
                path = c.getString(0);
                size = c.getLong(1);
            }
            byte[] store;
            try (InputStream in = cr.openInputStream(item)) {
                store = in.readAllBytes();
            }
            byte[] file;
            try (InputStream in = new FileInputStream(path)) {
                file = in.readAllBytes();
            }
            String refused;
            try {
                ContentValues music = new ContentValues(v);
                music.put(MediaStore.MediaColumns.RELATIVE_PATH, "Music");
                refused = "no " + cr.insert(images, music);
            } catch (IllegalArgumentException e) {
                refused = "yes";
            }
            int deleted = cr.delete(item, null, null);
            report("mediastore image hidden " + hidden + " updated " + updated + " path "
                    + path + " size " + (size == want.length) + " same "
                    + Arrays.equals(store, want) + " file " + Arrays.equals(file, want)
                    + " refused " + refused + " deleted " + deleted + " gone "
                    + !new File(path).exists());
        });

        // Files the system copies for the app (sendfile, splice), and the
        // space a database asks for (fallocate).
        step("files", () -> {
            byte[] want = new byte[200000];
            new Random(1).nextBytes(want);
            File a = new File(getFilesDir(), "a");
            File b = new File(getFilesDir(), "b");
            Files.write(a.toPath(), want);
            long moved;
            try (FileInputStream in = new FileInputStream(a);
                    FileOutputStream out = new FileOutputStream(b)) {
                moved = in.getChannel().transferTo(0, want.length, out.getChannel());
            }
            boolean channel = moved == want.length
                    && Arrays.equals(Files.readAllBytes(b.toPath()), want);
            // A provider's stream can be a pipe.
            ParcelFileDescriptor[] pipe = ParcelFileDescriptor.createPipe();
            new Thread(() -> step("files pipe", () -> {
                try (OutputStream out = new ParcelFileDescriptor.AutoCloseOutputStream(pipe[1])) {
                    out.write(want);
                }
            })).start();
            try (InputStream in = new ParcelFileDescriptor.AutoCloseInputStream(pipe[0]);
                    FileOutputStream out = new FileOutputStream(b)) {
                moved = FileUtils.copy(in, out);
            }
            boolean piped = moved == want.length
                    && Arrays.equals(Files.readAllBytes(b.toPath()), want);
            try (RandomAccessFile f = new RandomAccessFile(b, "rw")) {
                Os.posix_fallocate(f.getFD(), 0, 1 << 20);
                report("files channel " + channel + " pipe " + piped + " space " + f.length());
            }
        });

        // The platform's signature, as a media browser service validates callers.
        step("platform", () -> {
            PackageInfo pi = getPackageManager().getPackageInfo("android",
                    PackageManager.GET_SIGNATURES | PackageManager.GET_SIGNING_CERTIFICATES);
            report("platform uid " + pi.applicationInfo.uid + " signatures "
                    + pi.signatures.length + " signers "
                    + pi.signingInfo.getApkContentsSigners().length);
        });

        // A media session and its controller, within the app.
        step("session", () -> {
            CountDownLatch played = new CountDownLatch(1);
            CountDownLatch changed = new CountDownLatch(1);
            Handler main = new Handler(Looper.getMainLooper());
            MediaSession s = new MediaSession(this, "probe");
            s.setCallback(new MediaSession.Callback() {
                @Override
                public void onPlay() {
                    played.countDown();
                }
            }, main);
            s.setActive(true);
            MediaController c = s.getController();
            c.registerCallback(new MediaController.Callback() {
                @Override
                public void onMetadataChanged(MediaMetadata metadata) {
                    changed.countDown();
                }
            }, main);
            s.setMetadata(new MediaMetadata.Builder()
                    .putString(MediaMetadata.METADATA_KEY_TITLE, "Song").build());
            s.setPlaybackState(new PlaybackState.Builder()
                    .setState(PlaybackState.STATE_PAUSED, 0, 1f).build());
            c.getTransportControls().play();
            boolean gotPlay = played.await(10, TimeUnit.SECONDS);
            boolean gotMeta = changed.await(10, TimeUnit.SECONDS);
            String title = c.getMetadata() != null
                    ? c.getMetadata().getString(MediaMetadata.METADATA_KEY_TITLE) : null;
            int listed = getSystemService(MediaSessionManager.class)
                    .getActiveSessions(null).size();
            report("session play " + gotPlay + " metadata " + gotMeta + " title " + title
                    + " state " + c.getPlaybackState().getState() + " listed " + listed);
            s.release();
        });

        // The boot class path loaded by path, as HiddenApiBypass does: a
        // file of the system, which the app may read and not write (ART
        // refuses a writable dex file to an app that targets API 34+).
        step("bootpath", () -> {
            String jar = null;
            for (String p : System.getProperty("java.boot.class.path").split(":")) {
                if (p.endsWith("/core-oj.jar")) {
                    jar = p;
                }
            }
            File f = new File(jar);
            ClassLoader loader = new PathClassLoader(jar, null);
            report("bootpath " + jar + " readable " + f.canRead() + " writable " + f.canWrite()
                    + " loader " + (loader != null));
        });

        // The system's libraries by path, where Android has them: a native
        // library loader that resolves dependencies itself looks for each
        // one in /system/lib64 and fails without it (ADR 0219). The C
        // library, the NDK's own and GLES; the directory itself lists.
        step("systemlibs", () -> {
            StringBuilder b = new StringBuilder("systemlibs");
            for (String n : new String[] {"libc.so", "libdl.so", "libm.so", "liblog.so",
                    "libz.so", "libandroid.so", "libjnigraphics.so", "libEGL.so",
                    "libGLESv2.so"}) {
                File f = new File("/system/lib64/" + n);
                b.append(' ').append(n).append(' ').append(f.isFile() && f.canRead());
            }
            b.append(" dir ").append(new File("/system/lib64").isDirectory());
            report(b.toString());
        });

        // The process's name as many apps' start-up code finds it, to
        // initialize only in the main process: the first line of
        // /proc/<pid>/cmdline, trimmed. Android names an app's process
        // there; an app that found another name skipped its start-up and
        // crashed later (issue 97).
        step("process", () -> {
            String name;
            try (java.io.BufferedReader r = new java.io.BufferedReader(new java.io.FileReader(
                    "/proc/" + android.os.Process.myPid() + "/cmdline"))) {
                name = r.readLine().trim();
            }
            report("process " + name + " main " + name.equals(getPackageName())
                    + " application " + android.app.Application.getProcessName());
        });

        // RenderScript's blur intrinsic, as blur views use it (ADR 0222):
        // one white pixel spreads to its neighbor and not to a far corner.
        // BLAS is not built: its script exists without an id, and its first
        // use fails with RenderScript's own error.
        step("renderscript", () -> {
            android.renderscript.RenderScript rs = android.renderscript.RenderScript.create(this);
            Bitmap in = Bitmap.createBitmap(16, 16, Bitmap.Config.ARGB_8888);
            in.eraseColor(Color.BLACK);
            in.setPixel(8, 8, Color.WHITE);
            Bitmap out = Bitmap.createBitmap(16, 16, Bitmap.Config.ARGB_8888);
            android.renderscript.Allocation ain =
                    android.renderscript.Allocation.createFromBitmap(rs, in);
            android.renderscript.Allocation aout =
                    android.renderscript.Allocation.createFromBitmap(rs, out);
            android.renderscript.ScriptIntrinsicBlur blur =
                    android.renderscript.ScriptIntrinsicBlur.create(
                            rs, android.renderscript.Element.U8_4(rs));
            blur.setRadius(2f);
            blur.setInput(ain);
            blur.forEach(aout);
            aout.copyTo(out);
            int center = Color.red(out.getPixel(8, 8));
            int near = Color.red(out.getPixel(9, 8));
            int far = Color.red(out.getPixel(0, 0));
            String blas;
            try {
                android.renderscript.Type one = new android.renderscript.Type.Builder(
                        rs, android.renderscript.Element.F32(rs)).setX(1).setY(1).create();
                android.renderscript.Allocation m =
                        android.renderscript.Allocation.createTyped(rs, one);
                android.renderscript.ScriptIntrinsicBLAS.create(rs).SGEMM(
                        android.renderscript.ScriptIntrinsicBLAS.NO_TRANSPOSE,
                        android.renderscript.ScriptIntrinsicBLAS.NO_TRANSPOSE, 1f, m, m, 0f, m);
                blas = "ran";
            } catch (android.renderscript.RSRuntimeException e) {
                blas = "unavailable";
            } catch (RuntimeException e) {
                blas = "failed " + e.getClass().getSimpleName();
            }
            rs.destroy();
            report("renderscript blur " + (center < 255 && near > 0 && far == 0)
                    + " blas " + blas);
        });

        // What an app's permission screen shows: the platform's
        // declarations from framework-res, and the app's own.
        step("permissions", () -> {
            PackageManager pm = getPackageManager();
            PermissionInfo camera = pm.getPermissionInfo(Manifest.permission.CAMERA, 0);
            report("permission camera " + camera.packageName + " label "
                    + !TextUtils.isEmpty(camera.loadLabel(pm)) + " description "
                    + !TextUtils.isEmpty(camera.loadDescription(pm)) + " dangerous "
                    + (camera.getProtection() == PermissionInfo.PROTECTION_DANGEROUS)
                    + " group " + camera.group);
            PermissionGroupInfo group = pm.getPermissionGroupInfo(
                    "android.permission-group.CAMERA", 0);
            List<PermissionGroupInfo> all = pm.getAllPermissionGroups(0);
            boolean listed = false;
            for (PermissionGroupInfo g : all) {
                listed |= g.name.equals(PROBE_GROUP);
            }
            report("permission group " + group.packageName + " label "
                    + !TextUtils.isEmpty(group.loadLabel(pm)) + " icon "
                    + (group.icon != 0 && group.loadIcon(pm) != null) + " all "
                    + (all.size() >= 10) + " own " + listed);
            PermissionInfo own = pm.getPermissionInfo(PROBE, 0);
            List<PermissionInfo> members = pm.queryPermissionsByGroup(PROBE_GROUP, 0);
            String unknown;
            try {
                pm.getPermissionInfo(getPackageName() + ".NOBODY", 0);
                unknown = "found";
            } catch (PackageManager.NameNotFoundException e) {
                unknown = "not found";
            }
            report("permission own " + own.packageName + " label " + own.loadLabel(pm)
                    + " signature "
                    + (own.getProtection() == PermissionInfo.PROTECTION_SIGNATURE)
                    + " group " + own.group + " members " + members.size() + " unknown "
                    + unknown);
        });

        // A launch by package: MAIN/INFO before MAIN/LAUNCHER, as
        // getLaunchIntentForPackage picks it; the launcher's query finds its
        // own activity.
        step("launch", () -> {
            PackageManager pm = getPackageManager();
            Intent launch = pm.getLaunchIntentForPackage(getPackageName());
            ResolveInfo launcher = pm.resolveActivity(new Intent(Intent.ACTION_MAIN)
                    .addCategory(Intent.CATEGORY_LAUNCHER).setPackage(getPackageName()), 0);
            report("launch " + launch.getComponent().getShortClassName() + " info "
                    + launch.hasCategory(Intent.CATEGORY_INFO) + " launcher "
                    + launcher.activityInfo.name.substring(
                            launcher.activityInfo.name.lastIndexOf('.')));
        });
        // A protected broadcast of the platform (framework-res's
        // <protected-broadcast>) is refused to an app, as Android refuses
        // it; an action of the app's own goes out.
        step("protected", () -> {
            String refused;
            try {
                sendBroadcast(new Intent(Intent.ACTION_BOOT_COMPLETED)
                        .setPackage(getPackageName()));
                refused = "no";
            } catch (SecurityException e) {
                refused = "yes";
            }
            sendBroadcast(new Intent(getPackageName() + ".PING").setPackage(getPackageName()));
            report("protected boot refused " + refused + " own sent true");
        });

        // What a store app sends about the device: the system's shared
        // libraries (never null, as on Android) and its features, the
        // OpenGL ES version among them.
        step("system", () -> {
            PackageManager pm = getPackageManager();
            String[] libs = pm.getSystemSharedLibraryNames();
            boolean webview = false;
            int gles = -1;
            for (android.content.pm.FeatureInfo f : pm.getSystemAvailableFeatures()) {
                if (f.name == null) {
                    gles = f.reqGlEsVersion;
                } else if (f.name.equals(PackageManager.FEATURE_WEBVIEW)) {
                    webview = true;
                }
            }
            android.app.ActivityManager am = getSystemService(android.app.ActivityManager.class);
            report("system libraries " + Arrays.toString(libs) + " webview " + webview
                    + " gles " + Integer.toHexString(gles) + " same "
                    + (gles == am.getDeviceConfigurationInfo().reqGlEsVersion));
            // Before the first window: the process's configuration says what
            // the PC has, as the features do.
            android.content.res.Configuration c = getApplicationContext().getResources()
                    .getConfiguration();
            boolean finger = pm.hasSystemFeature(PackageManager.FEATURE_TOUCHSCREEN);
            report("system input touch " + (c.touchscreen == (finger
                            ? android.content.res.Configuration.TOUCHSCREEN_FINGER
                            : android.content.res.Configuration.TOUCHSCREEN_NOTOUCH))
                    + " same " + (am.getDeviceConfigurationInfo().reqTouchScreen == c.touchscreen)
                    + " navigation " + c.navigation + " keyboard " + c.keyboard);
        });
        report("done");
    }

    @Override
    protected void onResume() {
        super.onResume();
        finish();
    }
}
