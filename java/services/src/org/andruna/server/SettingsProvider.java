package org.andruna.server;

import android.Manifest;
import android.app.AppOpsManager;
import android.app.ContentProviderHolder;
import android.content.ContentProvider;
import android.content.ContentValues;
import android.content.pm.ApplicationInfo;
import android.content.pm.PackageManager;
import android.content.pm.ProviderInfo;
import android.database.Cursor;
import android.database.MatrixCursor;
import android.net.Uri;
import android.os.Binder;
import android.os.Build;
import android.os.Bundle;
import android.os.Process;
import android.os.UserHandle;
import android.provider.Settings;
import android.util.Slog;

import java.io.IOException;
import java.util.HashMap;
import java.util.List;
import java.util.Map;

/**
 * The {@code settings} provider: Settings.System, Secure, Global and Config
 * (DeviceConfig) through {@code call}. {@code Secure.ANDROID_ID} has the
 * caller's value ({@link AndroidIds}), as every Android device has one.
 * Settings.System has the values apps wrote (ADR 0203), one table for all
 * apps: an app writes the public settings once the user let it change
 * system settings, and gets Android's exceptions otherwise. Andruna itself
 * follows none of them yet. Secure and Global have the values every device
 * has ({@link DeviceSettings}). Config has the few flags Andruna sets
 * ({@link #CONFIG}). Every other read answers "not set" and callers
 * use their defaults, as for a setting a device never wrote; an app that
 * writes Secure or Global settings gets the SecurityException of Android,
 * where only system apps may.
 */
public final class SettingsProvider extends ContentProvider {
    public static final String AUTHORITY = Settings.AUTHORITY;
    private static final String TAG = "AndrunaSettings";
    private static final String PACKAGE = "com.android.providers.settings";

    /**
     * The device config flags that are set, as {@code namespace/flag}. All
     * views are in the structure an app reports for autofill: by default the
     * fields of a container that excludes them are in it and the container
     * is not, and the autofill service (ADR 0208) could not respect it.
     */
    private static final Map<String, String> CONFIG = Map.of(
            "autofill/include_all_views_in_assist_structure", "true");

    private final ContentProviderHolder mHolder;
    private final Control mControl;
    private final AndroidIds mAndroidIds;
    private final Packages mPackages;
    private final ContentService mContent;
    private final SystemSettings mSystem;
    private final DeviceSettings mDevice;

    SettingsProvider(Control control, AndroidIds androidIds, Packages packages,
            ContentService content, SystemSettings system, DeviceSettings device) {
        mControl = control;
        mPackages = packages;
        mContent = content;
        mSystem = system;
        mDevice = device;
        mAndroidIds = androidIds;
        ApplicationInfo ai = new ApplicationInfo();
        ai.packageName = PACKAGE;
        ai.uid = Process.SYSTEM_UID;
        ai.processName = "system";
        ai.flags = ApplicationInfo.FLAG_SYSTEM;
        ProviderInfo pi = new ProviderInfo();
        pi.authority = AUTHORITY;
        pi.name = PACKAGE + ".SettingsProvider";
        pi.packageName = PACKAGE;
        pi.applicationInfo = ai;
        pi.exported = true;
        pi.multiprocess = false;
        attachInfo(null, pi);
        mHolder = new ContentProviderHolder(pi);
        mHolder.provider = getIContentProvider();
        mHolder.noReleaseNeeded = true;
    }

    public ContentProviderHolder holder() {
        return mHolder;
    }

    @Override
    public boolean onCreate() {
        return true;
    }

    /**
     * The ANDROID_ID of the calling app; the platform's own for a system
     * caller.
     */
    private String androidId() {
        List<Control.Pkg> pkgs = mControl.packagesForUid(Binder.getCallingUid());
        String pkg = pkgs.isEmpty() ? Packages.FRAMEWORK : pkgs.get(0).name;
        try {
            return mAndroidIds.get(pkg, mControl.signers(pkg));
        } catch (IOException e) {
            // As Android's provider when its table cannot be written.
            Slog.e(TAG, "cannot keep the ANDROID_ID of " + pkg, e);
            throw new IllegalStateException("Ssaid settings not accessible");
        }
    }

    /** The value of {@code name} in {@code table}, or null. */
    private String read(String table, String name) {
        switch (table) {
            case "system":
                return mSystem.get(name);
            case "secure":
                return Settings.Secure.ANDROID_ID.equals(name) ? androidId()
                        : mDevice.get(table, name);
            case "global":
                return mDevice.get(table, name);
            case "config":
                return CONFIG.get(name);
            default:
                return null;
        }
    }

    /**
     * As Android's provider: the write of the calling app is allowed, or it
     * throws what Android throws. The system writes everything.
     */
    private void enforceWrite(String table, String name, String value, boolean delete) {
        int uid = Binder.getCallingUid();
        if (uid < Process.FIRST_APPLICATION_UID) {
            return;
        }
        if (!"system".equals(table)) {
            throw new SecurityException("Permission denial: writing to settings requires:"
                    + Manifest.permission.WRITE_SECURE_SETTINGS);
        }
        List<Control.Pkg> pkgs = mControl.packagesForUid(uid);
        String pkg = pkgs.isEmpty() ? null : pkgs.get(0).name;
        if (!Permissions.opAllowed(AppOpsManager.OPSTR_WRITE_SETTINGS, uid, null)
                && Permissions.check(Manifest.permission.WRITE_SETTINGS, uid)
                        != PackageManager.PERMISSION_GRANTED) {
            throw new SecurityException(pkg + " was not granted this permission: "
                    + Manifest.permission.WRITE_SETTINGS + ".");
        }
        if (Settings.System.PUBLIC_SETTINGS.contains(name)) {
            if (delete) {
                throw new IllegalArgumentException(
                        "You cannot delete system defined secure settings.");
            }
        } else if (Settings.System.PRIVATE_SETTINGS.contains(name)) {
            throw new IllegalArgumentException("You cannot change private system settings.");
        } else {
            ApplicationInfo ai = pkg != null ? mPackages.applicationInfo(pkg, 0) : null;
            if (ai == null || ai.targetSdkVersion > Build.VERSION_CODES.LOLLIPOP_MR1) {
                throw new IllegalArgumentException(
                        "You cannot keep your settings in the secure settings.");
            }
        }
        if (!delete && !SystemSettings.valid(name, value)) {
            throw new IllegalArgumentException("Invalid value: " + value + " for setting: "
                    + name);
        }
    }

    /** Writes {@code name} and tells its observers; whether it is written. */
    private boolean write(String table, String name, String value, boolean delete) {
        if (name == null) {
            return false;
        }
        enforceWrite(table, name, value, delete);
        if (!"system".equals(table)) {
            Slog.w(TAG, table + " setting " + name + " of the system is not kept");
            return false;
        }
        List<Control.Pkg> pkgs = mControl.packagesForUid(Binder.getCallingUid());
        if (mSystem.put(pkgs.isEmpty() ? Packages.FRAMEWORK : pkgs.get(0).name, name, value)) {
            mContent.notifyChange(new Uri[] {Settings.System.getUriFor(name)}, null, true, 0,
                    UserHandle.USER_ALL, 0, PACKAGE);
        }
        return true;
    }

    /** Tells the observers of {@code names} in Global: Windows changed one of them. */
    void globalChanged(String... names) {
        Uri[] uris = new Uri[names.length];
        for (int i = 0; i < names.length; i++) {
            uris[i] = Settings.Global.getUriFor(names[i]);
        }
        mContent.notifyChange(uris, null, true, 0, UserHandle.USER_ALL, 0, PACKAGE);
    }

    /** Windows' clock has {@code hours}; whether apps see another clock now. */
    boolean setClock(String hours) {
        if (!mSystem.setClock(hours)) {
            return false;
        }
        mContent.notifyChange(new Uri[] {Settings.System.getUriFor(Settings.System.TIME_12_24)},
                null, true, 0, UserHandle.USER_ALL, 0, PACKAGE);
        return true;
    }

    /** What every app's process starts with: the settings its main thread reads. */
    Bundle coreSettings() {
        Bundle b = new Bundle();
        String clock = mSystem.get(Settings.System.TIME_12_24);
        if (clock != null) {
            b.putString(Settings.System.TIME_12_24, clock);
        }
        return b;
    }

    /** The table of {@code method} after {@code prefix} ({@code PUT_system}). */
    private static String table(String method, String prefix) {
        String t = method != null && method.startsWith(prefix)
                ? method.substring(prefix.length()) : "";
        return t.equals("system") || t.equals("secure") || t.equals("global") ? t : null;
    }

    @Override
    public Bundle call(String method, String arg, Bundle extras) {
        String table = table(method, "PUT_");
        if (table != null) {
            write(table, arg, extras != null
                    ? extras.getString(Settings.NameValueTable.VALUE) : null, false);
            return null;
        }
        table = table(method, "DELETE_");
        if (table != null) {
            Bundle b = new Bundle();
            b.putInt("result_rows_deleted", write(table, arg, null, true) ? 1 : 0);
            return b;
        }
        table = table(method, "GET_");
        if (table != null && arg != null) {
            Bundle b = new Bundle();
            b.putString(Settings.NameValueTable.VALUE, read(table, arg));
            return b;
        }
        if (Settings.CALL_METHOD_GET_CONFIG.equals(method) && arg != null) {
            Bundle b = new Bundle();
            b.putString(Settings.NameValueTable.VALUE, read("config", arg));
            return b;
        }
        if (Settings.CALL_METHOD_LIST_CONFIG.equals(method)) {
            String prefix = extras != null
                    ? extras.getString(Settings.CALL_METHOD_PREFIX_KEY) : null;
            HashMap<String, String> flags = new HashMap<>();
            for (Map.Entry<String, String> e : CONFIG.entrySet()) {
                if (prefix == null || e.getKey().startsWith(prefix)) {
                    flags.put(e.getKey(), e.getValue());
                }
            }
            Bundle b = new Bundle();
            b.putSerializable(Settings.NameValueTable.VALUE, flags);
            return b;
        }
        if (method != null && method.startsWith("GET_")) {
            // Present but empty: the setting is not set.
            Bundle b = new Bundle();
            b.putString(Settings.NameValueTable.VALUE, null);
            return b;
        }
        if (method != null && method.startsWith("LIST_")) {
            return new Bundle();
        }
        Slog.w(TAG, "settings call " + method + " " + arg + " is not supported");
        return null;
    }

    @Override
    public Cursor query(Uri uri, String[] projection, String selection, String[] selectionArgs,
            String sortOrder) {
        // One setting (Settings.System.getUriFor); the whole tables are not
        // listed.
        List<String> path = uri.getPathSegments();
        String[] columns = projection != null ? projection
                : new String[] {"_id", Settings.NameValueTable.NAME, Settings.NameValueTable.VALUE};
        MatrixCursor c = new MatrixCursor(columns, 1);
        String value = path.size() == 2 ? read(path.get(0), path.get(1)) : null;
        if (value != null) {
            Object[] row = new Object[columns.length];
            for (int i = 0; i < columns.length; i++) {
                row[i] = Settings.NameValueTable.NAME.equals(columns[i]) ? path.get(1)
                        : Settings.NameValueTable.VALUE.equals(columns[i]) ? value
                        : "_id".equals(columns[i]) ? 1 : null;
            }
            c.addRow(row);
        }
        return c;
    }

    @Override
    public String getType(Uri uri) {
        return null;
    }

    @Override
    public Uri insert(Uri uri, ContentValues values) {
        List<String> path = uri.getPathSegments();
        String name = values != null ? values.getAsString(Settings.NameValueTable.NAME) : null;
        String table = path.isEmpty() ? null : table("PUT_" + path.get(0), "PUT_");
        if (table == null || name == null || !write(table, name,
                values.getAsString(Settings.NameValueTable.VALUE), false)) {
            return null;
        }
        return Uri.withAppendedPath(Uri.parse("content://" + AUTHORITY + "/" + table), name);
    }

    @Override
    public int delete(Uri uri, String selection, String[] selectionArgs) {
        return 0;
    }

    @Override
    public int update(Uri uri, ContentValues values, String selection, String[] selectionArgs) {
        return 0;
    }
}
