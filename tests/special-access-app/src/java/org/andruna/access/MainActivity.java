package org.andruna.access;

import android.Manifest;
import android.app.Activity;
import android.app.ActivityManager;
import android.app.AppOpsManager;
import android.app.ApplicationExitInfo;
import android.bluetooth.BluetoothManager;
import android.content.ContentResolver;
import android.content.ContentUris;
import android.content.ContentValues;
import android.content.Intent;
import android.content.pm.PackageInfo;
import android.content.pm.PackageManager;
import android.database.ContentObserver;
import android.database.Cursor;
import android.location.LocationManager;
import android.net.Uri;
import android.os.Build;
import android.os.Bundle;
import android.os.Environment;
import android.os.Handler;
import android.os.Looper;
import android.os.Process;
import android.provider.MediaStore;
import android.provider.Settings;
import android.util.Log;
import android.view.View;
import android.view.WindowManager;

import java.io.File;
import java.io.IOException;
import java.io.OutputStream;
import java.util.List;

/**
 * What an app sees of the special app accesses (drawing over other apps,
 * changing system settings, all files access) and of a permission the user
 * changes on the manager's page, and the settings a device has, for
 * crates/andruna-sysd/tests/special_access.rs, and its media store items
 * after a restart. Each line starts with
 * "access: "; "now ..." is logged whenever the state changes.
 */
public class MainActivity extends Activity {
    private static final String[][] PAGES = {
        {"overlay", Settings.ACTION_MANAGE_OVERLAY_PERMISSION},
        {"write", Settings.ACTION_MANAGE_WRITE_SETTINGS},
        {"files", Settings.ACTION_MANAGE_APP_ALL_FILES_ACCESS_PERMISSION},
        {"write", Settings.ACTION_MANAGE_WRITE_SETTINGS},
    };

    private String mSaid = "";

    private static void say(String s) {
        Log.w("SpecialAccess", "access: " + s);
    }

    private static String thrown(Runnable r) {
        try {
            r.run();
            return "ok";
        } catch (RuntimeException e) {
            return e.getClass().getSimpleName();
        }
    }

    private String put(String name, String value) {
        return thrown(() -> say("put " + name + " "
                + Settings.System.putString(getContentResolver(), name, value)));
    }

    private String state() {
        return "overlay=" + Settings.canDrawOverlays(this)
                + " write=" + Settings.System.canWrite(this)
                + " files=" + Environment.isExternalStorageManager()
                + " mic=" + microphone();
    }

    /** Whether the app holds the permission, as its three answers say. */
    private String microphone() {
        String name = Manifest.permission.RECORD_AUDIO;
        boolean held = checkSelfPermission(name) == PackageManager.PERMISSION_GRANTED;
        boolean op = getSystemService(AppOpsManager.class).unsafeCheckOpNoThrow(
                AppOpsManager.OPSTR_RECORD_AUDIO, Process.myUid(), getPackageName())
                == AppOpsManager.MODE_ALLOWED;
        boolean listed = false;
        try {
            PackageInfo p = getPackageManager().getPackageInfo(getPackageName(),
                    PackageManager.GET_PERMISSIONS);
            for (int i = 0; i < p.requestedPermissions.length; i++) {
                listed |= p.requestedPermissions[i].equals(name)
                        && (p.requestedPermissionsFlags[i]
                        & PackageInfo.REQUESTED_PERMISSION_GRANTED) != 0;
            }
        } catch (PackageManager.NameNotFoundException e) {
            return e.toString();
        }
        return held == op && op == listed ? "" + held : held + "/" + op + "/" + listed;
    }

    /** Says the changes of modes the app is told, until it stops watching. */
    private void watchModes() {
        AppOpsManager ops = getSystemService(AppOpsManager.class);
        AppOpsManager.OnOpChangedListener all = (op, pkg) -> say("told " + op + " " + pkg);
        ops.startWatchingMode(AppOpsManager.OPSTR_SYSTEM_ALERT_WINDOW, getPackageName(), all);
        AppOpsManager.OnOpChangedListener one = new AppOpsManager.OnOpChangedListener() {
            @Override
            public void onOpChanged(String op, String pkg) {
                ops.stopWatchingMode(this);
                say("told once " + op + " " + pkg);
            }
        };
        ops.startWatchingMode(AppOpsManager.OPSTR_WRITE_SETTINGS, null, one);
    }

    private Intent page(int i) {
        return new Intent(PAGES[i][1], Uri.parse("package:" + getPackageName()));
    }

    /** What every device has, read as apps do that expect a value. */
    private void defaults() {
        ContentResolver cr = getContentResolver();
        try {
            say("defaults setup " + Settings.Secure.getInt(cr, "user_setup_complete")
                    + " provisioned " + Settings.Global.getInt(cr,
                            Settings.Global.DEVICE_PROVISIONED)
                    + " airplane " + Settings.Global.getInt(cr, Settings.Global.AIRPLANE_MODE_ON)
                    + " accessibility " + Settings.Secure.getInt(cr,
                            Settings.Secure.ACCESSIBILITY_ENABLED)
                    + " keyboard [" + Settings.Secure.getString(cr,
                            Settings.Secure.DEFAULT_INPUT_METHOD) + "]"
                    + " name " + Build.MODEL.equals(Settings.Global.getString(cr,
                            Settings.Global.DEVICE_NAME))
                    + " animation " + Settings.Global.getFloat(cr,
                            Settings.Global.WINDOW_ANIMATION_SCALE));
            say("defaults brightness " + Settings.System.getInt(cr,
                    Settings.System.SCREEN_BRIGHTNESS)
                    + " mode " + Settings.System.getInt(cr, Settings.System.SCREEN_BRIGHTNESS_MODE)
                    + " font " + (Settings.System.getFloat(cr, Settings.System.FONT_SCALE)
                            == getResources().getConfiguration().fontScale));
            // The settings say what the services say.
            boolean location = getSystemService(LocationManager.class).isLocationEnabled();
            BluetoothManager bt = getSystemService(BluetoothManager.class);
            boolean radio = bt != null && bt.getAdapter() != null && bt.getAdapter().isEnabled();
            say("defaults location " + (Settings.Secure.getInt(cr, Settings.Secure.LOCATION_MODE)
                            == (location ? Settings.Secure.LOCATION_MODE_HIGH_ACCURACY
                                    : Settings.Secure.LOCATION_MODE_OFF))
                    + " bluetooth " + (Settings.Global.getInt(cr, Settings.Global.BLUETOOTH_ON)
                            == (radio ? 1 : 0)));
            say("defaults time " + Settings.Global.getInt(cr, Settings.Global.AUTO_TIME)
                    + " zone " + Settings.Global.getInt(cr, Settings.Global.AUTO_TIME_ZONE));
        } catch (Settings.SettingNotFoundException e) {
            say("defaults without " + e.getMessage());
        }
        // One nobody has keeps none.
        say("unset " + Settings.Secure.getString(cr, "enabled_accessibility_services") + " "
                + Settings.System.getInt(cr, "org.andruna.access.mine", -1));
    }

    private void open(int i) {
        if (i == PAGES.length) {
            allowed();
            return;
        }
        startActivityForResult(page(i), i);
    }

    @Override
    protected void onCreate(Bundle state) {
        super.onCreate(state);
        setContentView(new View(this));
        defaults();
        say("timeout " + Settings.System.getInt(getContentResolver(),
                Settings.System.SCREEN_OFF_TIMEOUT, -1));
        boolean again = getPreferences(0).contains("kept");
        say("start " + state() + " again=" + again);
        if (again) {
            List<ApplicationExitInfo> exits = getSystemService(ActivityManager.class)
                    .getHistoricalProcessExitReasons(null, 0, 1);
            say("exit " + (exits.isEmpty() ? "none" : exits.get(0).getReason()));
            media();
            watch();
            return;
        }
        for (int i = 0; i < 3; i++) {
            say("resolves " + PAGES[i][0] + " "
                    + (getPackageManager().resolveActivity(page(i), 0) != null));
        }
        say("denied " + put(Settings.System.SCREEN_OFF_TIMEOUT, "120000"));
        say("secure " + thrown(() -> Settings.Secure.putString(getContentResolver(),
                "default_input_method", "x")));
        watchModes();
        open(0);
    }

    @Override
    protected void onActivityResult(int request, int result, Intent data) {
        say("page " + PAGES[request][0] + " " + result + " " + state());
        open(request + 1);
    }

    private void allowed() {
        Uri uri = Settings.System.getUriFor(Settings.System.SCREEN_OFF_TIMEOUT);
        getContentResolver().registerContentObserver(uri, false,
                new ContentObserver(new Handler(Looper.getMainLooper())) {
            @Override
            public void onChange(boolean self, Uri changed) {
                say("changed " + uri.equals(changed) + " " + Settings.System.getInt(
                        getContentResolver(), Settings.System.SCREEN_OFF_TIMEOUT, -1));
            }
        });
        say("allowed " + put(Settings.System.SCREEN_OFF_TIMEOUT, "120000"));
        say("invalid " + put(Settings.System.DTMF_TONE_WHEN_DIALING, "7"));
        say("own " + put("org.andruna.access.mine", "1"));
        WindowManager.LayoutParams p = new WindowManager.LayoutParams(50, 50,
                WindowManager.LayoutParams.TYPE_APPLICATION_OVERLAY,
                WindowManager.LayoutParams.FLAG_NOT_FOCUSABLE, android.graphics.PixelFormat.OPAQUE);
        try {
            addMedia();
            media();
        } catch (IOException e) {
            say("media failed " + e);
        }
        say("window " + thrown(() -> getSystemService(WindowManager.class)
                .addView(new View(this), p)));
        watch();
    }

    private Uri image(String name) throws IOException {
        ContentValues v = new ContentValues();
        v.put(MediaStore.MediaColumns.DISPLAY_NAME, name);
        v.put(MediaStore.MediaColumns.MIME_TYPE, "image/jpeg");
        v.put(MediaStore.MediaColumns.RELATIVE_PATH, "Pictures/Access");
        v.put(MediaStore.Images.ImageColumns.DESCRIPTION, "note");
        Uri uri = getContentResolver().insert(MediaStore.Images.Media.EXTERNAL_CONTENT_URI, v);
        try (OutputStream out = getContentResolver().openOutputStream(uri)) {
            out.write(new byte[5]);
        }
        return uri;
    }

    /** Two pictures; the file of the second is deleted with File.delete. */
    private void addMedia() throws IOException {
        Uri kept = image("kept.jpg");
        Uri deleted = image("deleted.jpg");
        try (Cursor c = getContentResolver().query(deleted, new String[] {"_data"}, null, null,
                null)) {
            c.moveToFirst();
            if (!new File(c.getString(0)).delete()) {
                say("cannot delete " + c.getString(0));
            }
        }
        try (OutputStream out = getContentResolver().openOutputStream(kept, "wa")) {
            out.flush();
        }
        getPreferences(0).edit().putString("kept", kept.toString())
                .putString("deleted", deleted.toString()).commit();
    }

    private void media() {
        for (String k : new String[] {"kept", "deleted"}) {
            Uri uri = Uri.parse(getPreferences(0).getString(k, ""));
            try (Cursor c = getContentResolver().query(uri, new String[] {"_display_name",
                    "_size", "mime_type", "description"}, null, null, null)) {
                say("media " + (c.moveToFirst() ? c.getString(0) + " " + c.getLong(1) + " "
                        + c.getString(2) + " " + c.getString(3) : k + " gone"));
            }
        }
        if (Settings.System.getInt(getContentResolver(), Settings.System.SCREEN_OFF_TIMEOUT,
                -1) == 120000) {
            try {
                long last = ContentUris.parseId(Uri.parse(
                        getPreferences(0).getString("deleted", "")));
                Uri next = image("next.jpg");
                say("media new id " + (ContentUris.parseId(next) > last));
                getContentResolver().delete(next, null, null);
            } catch (IOException e) {
                say("media failed " + e);
            }
        }
    }

    private void watch() {
        say("watching");
        Thread t = new Thread(() -> {
            while (true) {
                String s = state();
                if (!s.equals(mSaid)) {
                    mSaid = s;
                    say("now " + s);
                }
                try {
                    Thread.sleep(200);
                } catch (InterruptedException e) {
                    return;
                }
            }
        }, "watch");
        t.setDaemon(true);
        t.start();
    }
}
