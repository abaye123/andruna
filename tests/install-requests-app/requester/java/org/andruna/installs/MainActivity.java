package org.andruna.installs;

import android.app.Activity;
import android.app.AppOpsManager;
import android.app.DownloadManager;
import android.app.PendingIntent;
import android.content.BroadcastReceiver;
import android.content.ContentUris;
import android.content.ContentValues;
import android.content.Context;
import android.content.Intent;
import android.content.IntentFilter;
import android.content.pm.PackageInfo;
import android.content.pm.PackageInstaller;
import android.content.pm.PackageManager;
import android.net.Uri;
import android.os.Bundle;
import android.provider.MediaStore;
import android.util.Log;

import java.io.IOException;
import java.io.InputStream;
import java.io.OutputStream;

/**
 * Asks Andruna to install, update and uninstall org.andruna.installtarget
 * the ways a store app does (ADR 0211), for
 * crates/andruna-sysd/tests/app_installs.rs, which answers the dialogs as
 * the manager. Each line starts with "installs: "; "ready" ends the run.
 *
 * <ol>
 * <li>ACTION_INSTALL_PACKAGE of target-2.apk from its own provider, for a
 * result: the user allows installing apps, then installs.</li>
 * <li>A PackageInstaller session with target-3.apk: an update.</li>
 * <li>A session with target-1.apk: a downgrade, refused.</li>
 * <li>ACTION_VIEW of target-3.apk, cancelled by the user.</li>
 * <li>ACTION_DELETE of the target, for a result.</li>
 * <li>ACTION_INSTALL_PACKAGE of target-2.apk saved in the media store's
 * Downloads, for a result: installed from the system's provider.</li>
 * <li>ACTION_INSTALL_PACKAGE of a DownloadManager download that has no
 * file (Andruna does not download yet), without asking for the result:
 * the user is told, and the app gets INSTALL_FAILED_INVALID_APK.</li>
 * </ol>
 */
public class MainActivity extends Activity {
    static final String TARGET = "org.andruna.installtarget";
    static final String STATUS = "org.andruna.installs.STATUS";
    static final String LEGACY = "android.content.pm.extra.LEGACY_STATUS";
    /** Intent.EXTRA_INSTALL_RESULT, which the SDK hides. */
    static final String INSTALL_RESULT = "android.intent.extra.INSTALL_RESULT";

    private int mStep;

    private static void say(String s) {
        Log.w("InstallRequests", "installs: " + s);
    }

    private final BroadcastReceiver mStatus = new BroadcastReceiver() {
        @Override
        public void onReceive(Context context, Intent intent) {
            int status = intent.getIntExtra(PackageInstaller.EXTRA_STATUS, -100);
            int session = intent.getIntExtra(PackageInstaller.EXTRA_SESSION_ID, 0);
            if (status == PackageInstaller.STATUS_PENDING_USER_ACTION) {
                Intent confirm = intent.getParcelableExtra(Intent.EXTRA_INTENT, Intent.class);
                say("pending " + (session != 0) + " " + (confirm != null));
                if (confirm != null) {
                    startActivity(confirm);
                }
                return;
            }
            say("session " + status + " " + intent.getIntExtra(LEGACY, 0) + " "
                    + intent.getStringExtra(PackageInstaller.EXTRA_PACKAGE_NAME) + " "
                    + version());
            next();
        }
    };

    @Override
    protected void onCreate(Bundle savedInstanceState) {
        super.onCreate(savedInstanceState);
        if (savedInstanceState != null) {
            return;
        }
        registerReceiver(mStatus, new IntentFilter(STATUS), Context.RECEIVER_EXPORTED);
        PackageManager pm = getPackageManager();
        say("start can=" + pm.canRequestPackageInstalls() + " " + version());
        // BLUETOOTH_SCAN was split from BLUETOOTH, which the old app requests.
        AppOpsManager ops = getSystemService(AppOpsManager.class);
        say("ops scan=" + ops.unsafeCheckOpNoThrow("android:bluetooth_scan",
                android.os.Process.myUid(), getPackageName())
                + " camera=" + ops.unsafeCheckOpNoThrow(AppOpsManager.OPSTR_CAMERA,
                android.os.Process.myUid(), getPackageName()));
        Intent install = installIntent("target-2.apk");
        say("resolves " + (install.resolveActivity(pm) != null));
        next();
    }

    private Intent installIntent(String name) {
        return new Intent(Intent.ACTION_INSTALL_PACKAGE, ApkProvider.uri(name))
                .addFlags(Intent.FLAG_GRANT_READ_URI_PERMISSION)
                .putExtra(Intent.EXTRA_RETURN_RESULT, true);
    }

    /** The installed version code of the target, or -1. */
    private long version() {
        try {
            PackageInfo pi = getPackageManager().getPackageInfo(TARGET, 0);
            return pi.getLongVersionCode();
        } catch (PackageManager.NameNotFoundException e) {
            return -1;
        }
    }

    private void next() {
        int step = mStep++;
        switch (step) {
            case 0:
                startActivityForResult(installIntent("target-2.apk"), 1);
                break;
            case 1:
                session("target-3.apk");
                break;
            case 2:
                session("target-1.apk");
                break;
            case 3:
                startActivityForResult(new Intent(Intent.ACTION_VIEW)
                        .setDataAndType(ApkProvider.uri("target-3.apk"),
                                "application/vnd.android.package-archive")
                        .addFlags(Intent.FLAG_GRANT_READ_URI_PERMISSION)
                        .putExtra(Intent.EXTRA_RETURN_RESULT, true), 2);
                break;
            case 4:
                startActivityForResult(new Intent(Intent.ACTION_DELETE,
                        Uri.parse("package:" + TARGET))
                        .putExtra(Intent.EXTRA_RETURN_RESULT, true), 3);
                break;
            case 5: {
                say("gone " + version());
                Uri saved = saveToDownloads("target-2.apk");
                if (saved == null) {
                    say("ready");
                    break;
                }
                startActivityForResult(new Intent(Intent.ACTION_INSTALL_PACKAGE, saved)
                        .putExtra(Intent.EXTRA_RETURN_RESULT, true), 4);
                break;
            }
            case 6: {
                // Nothing listens at the address: the download fails (or
                // has not started yet), so it has no file to install.
                long id = getSystemService(DownloadManager.class).enqueue(
                        new DownloadManager.Request(
                                Uri.parse("http://127.0.0.1:9/target-3.apk")));
                // Downloads.Impl.ALL_DOWNLOADS_CONTENT_URI, as
                // getUriForDownloadedFile gives it for a finished download.
                Uri download = ContentUris.withAppendedId(
                        Uri.parse("content://downloads/all_downloads"), id);
                startActivityForResult(new Intent(Intent.ACTION_INSTALL_PACKAGE, download), 5);
                break;
            }
            default:
                say("ready");
                break;
        }
    }

    @Override
    protected void onActivityResult(int requestCode, int resultCode, Intent data) {
        int result = data != null ? data.getIntExtra(INSTALL_RESULT, 0) : 0;
        say("result " + requestCode + " " + resultCode + " " + result + " " + version());
        if (requestCode == 1) {
            PackageManager pm = getPackageManager();
            say("can=" + pm.canRequestPackageInstalls() + " installer="
                    + pm.getInstallerPackageName(TARGET));
        }
        next();
    }

    /** The asset {@code name} saved in the media store's Downloads, or null. */
    private Uri saveToDownloads(String name) {
        ContentValues v = new ContentValues();
        v.put(MediaStore.MediaColumns.DISPLAY_NAME, name);
        v.put(MediaStore.MediaColumns.MIME_TYPE, "application/vnd.android.package-archive");
        v.put(MediaStore.MediaColumns.IS_PENDING, 1);
        try {
            Uri item = getContentResolver().insert(MediaStore.Downloads.EXTERNAL_CONTENT_URI, v);
            try (InputStream in = getAssets().open(name);
                    OutputStream out = getContentResolver().openOutputStream(item)) {
                in.transferTo(out);
            }
            v.clear();
            v.put(MediaStore.MediaColumns.IS_PENDING, 0);
            getContentResolver().update(item, v, null, null);
            say("saved " + item.getAuthority());
            return item;
        } catch (IOException | RuntimeException e) {
            say("failed save " + name + ": " + e);
            return null;
        }
    }

    /** Installs the asset {@code name} through a session. */
    private void session(String name) {
        PackageInstaller installer = getPackageManager().getPackageInstaller();
        PackageInstaller.SessionParams params = new PackageInstaller.SessionParams(
                PackageInstaller.SessionParams.MODE_FULL_INSTALL);
        params.setAppPackageName(TARGET);
        try {
            int id = installer.createSession(params);
            PackageInstaller.Session s = installer.openSession(id);
            try (InputStream in = getAssets().open(name);
                    OutputStream out = s.openWrite("base.apk", 0, -1)) {
                byte[] b = new byte[65536];
                int n;
                while ((n = in.read(b)) > 0) {
                    out.write(b, 0, n);
                }
                s.fsync(out);
            }
            say("names " + String.join(",", s.getNames()) + " mine="
                    + installer.getMySessions().size());
            PendingIntent status = PendingIntent.getBroadcast(this, mStep,
                    new Intent(STATUS).setPackage(getPackageName()),
                    PendingIntent.FLAG_MUTABLE | PendingIntent.FLAG_UPDATE_CURRENT);
            s.commit(status.getIntentSender());
            s.close();
        } catch (IOException | RuntimeException e) {
            say("failed session " + name + ": " + e);
        }
    }
}
