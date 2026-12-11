package org.andruna.server;

import android.content.res.Resources;
import android.os.Binder;
import android.os.Environment;
import android.os.Parcel;
import android.os.RemoteException;
import android.os.UserHandle;
import android.os.storage.IStorageManager;
import android.os.storage.StorageVolume;

import org.andruna.server.gen.UnsupportedIStorageManager;

import android.util.Slog;

import java.io.File;
import java.io.IOException;

/**
 * {@code mount}: storage volumes. One emulated primary volume ("Internal
 * shared storage") at the legacy external storage path, {@code mounted}
 * (ADR 0146). Each app's process sees that path in its own data: Andruna
 * makes it, with Android's standard directories (Download, Pictures and
 * the others), when the app's process starts (andruna-app's
 * {@code framework::prepare}). What an app keeps there is its own: other
 * apps and Windows do not see it until the user folders of
 * 02-architecture.md (D-19) are mapped.
 *
 * <p>The cache quota of an app is Android's default: StorageStatsService
 * answers {@code DEFAULT_QUOTA} (64 MiB) until its cache quota strategy
 * has computed quotas from usage statistics, which Andruna does not keep.
 * Apps size their caches with it (coil's disk cache, for one, refuses 0).
 *
 * <p>An app's own directories under the volume's path
 * ({@code Android/data/<package>} and the like) are in the app's data too.
 * The app's process makes most of them itself; the cache directories
 * ({@code getExternalCacheDir}) it always asks {@code mkdirs} for, and the
 * others when it cannot make them. Only sysd can write in an app's data,
 * so it makes them, in the place of Android's vold.
 *
 * <p>Implemented: getVolumeList, getCacheQuotaBytes, mkdirs, fixupAppDir.
 * Other methods: Android's unsupported path.
 */
public final class StorageManagerService extends UnsupportedIStorageManager {
    public static final String NAME = "mount";
    private final Packages mPackages;
    private final Coverage mCoverage;

    /** StorageStatsService.DEFAULT_QUOTA. */
    static final long DEFAULT_CACHE_QUOTA = 64L * 1024 * 1024;

    private static final String TAG = "AndrunaStorage";

    public StorageManagerService(Packages packages) {
        super(Permissions.Enforcer.INSTANCE);
        mPackages = packages;
        mCoverage = new Coverage(NAME, getClass(), IStorageManager.Stub.class);
    }

    public Coverage coverage() {
        return mCoverage;
    }

    @Override
    public boolean onTransact(int code, Parcel data, Parcel reply, int flags)
            throws RemoteException {
        if (mCoverage.unsupported(code)) {
            return false;
        }
        return super.onTransact(code, data, reply, flags);
    }

    @Override
    public long getCacheQuotaBytes(String volumeUuid, int uid) {
        // Another app's quota needs STORAGE_INTERNAL, as on Android.
        if (uid != Binder.getCallingUid()) {
            throw new SecurityException("getCacheQuotaBytes of uid " + uid
                    + " needs android.permission.STORAGE_INTERNAL");
        }
        return DEFAULT_CACHE_QUOTA;
    }

    /** The legacy external storage path, the primary volume's path. */
    static String volumeRoot() {
        // Environment.getLegacyExternalStorageDirectory reads
        // EXTERNAL_STORAGE, which Android's init sets to /sdcard; the
        // system server's environment does not have it.
        String legacy = System.getenv("EXTERNAL_STORAGE");
        return legacy != null ? legacy : "/sdcard";
    }

    /**
     * Makes the app's own directory on shared storage, after Android's
     * checks (a known app directory of the calling package and user):
     * sysd makes it in the app's data, in the place of vold. A failure is
     * Android's {@code IllegalStateException} ("Failed to prepare"), and the
     * app gets null for the directory.
     */
    @Override
    public void mkdirs(String callingPkg, String appPath) {
        int uid = Binder.getCallingUid();
        int userId = UserHandle.getUserId(uid);
        if (callingPkg == null || mPackages.uid(callingPkg) != uid) {
            throw new SecurityException("callingPackage does not match UID");
        }
        File appFile;
        try {
            appFile = new File(appPath).getCanonicalFile();
        } catch (IOException e) {
            throw new IllegalStateException("Failed to resolve " + appPath + ": " + e);
        }
        String path = appFile.getAbsolutePath();
        BrokerCodec.Message call = BrokerCodec.call(BrokerCodec.STORAGE_MKDIRS,
                new BrokerCodec.Caller(uid, callingPkg));
        call.uri = AppStoragePaths.relative(path, volumeRoot(), callingPkg, userId);
        try {
            Broker b = Broker.get(Broker.CALL_TIMEOUT_MS);
            if (b == null) {
                throw new IOException("sysd's broker channel is not connected");
            }
            b.call(call, Broker.CALL_TIMEOUT_MS);
        } catch (IOException | RuntimeException e) {
            throw new IllegalStateException("Failed to prepare " + path + ": " + e.getMessage(),
                    e);
        }
    }

    /**
     * Android asks vold to repair the owner and modes of an app's directory
     * on shared storage. The app's shared storage is in its own data, owned
     * by it, and there is no vold: nothing to repair; a path that is not an
     * app directory is logged, as Android.
     */
    @Override
    public void fixupAppDir(String path) {
        if (path == null || !AppStoragePaths.pattern(volumeRoot()).matcher(path).matches()) {
            Slog.e(TAG, "Path " + path + " is not a valid application-specific directory");
        }
    }

    @Override
    public StorageVolume[] getVolumeList(int userId, String callingPackage, int flags) {
        int uid = Binder.getCallingUid();
        if (callingPackage != null && uid != android.os.Process.SYSTEM_UID
                && mPackages.uid(callingPackage) != uid) {
            throw new SecurityException("callingPackage does not match UID");
        }
        File path = new File(volumeRoot());
        String description = Resources.getSystem().getString(
                com.android.internal.R.string.storage_internal);
        return new StorageVolume[] {
            new StorageVolume("stub_primary", path, path, description, true /* primary */,
                    false /* removable */, true /* emulated */, false /* externallyManaged */,
                    false /* allowMassStorage */, 0L /* maxFileSize */, new UserHandle(userId),
                    null /* uuid */, null /* fsUuid */, Environment.MEDIA_MOUNTED)
        };
    }
}
