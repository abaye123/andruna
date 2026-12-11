package org.andruna.server;

import android.app.usage.ExternalStorageStats;
import android.app.usage.IStorageStatsManager;
import android.app.usage.StorageStats;
import android.os.Binder;
import android.os.Parcel;
import android.os.ParcelableException;
import android.os.RemoteException;
import android.os.StatFs;
import android.os.storage.StorageManager;

import org.andruna.server.gen.UnsupportedIStorageStatsManager;

import java.io.IOException;

/**
 * {@code storagestats}: the sizes of the internal volume, the Windows
 * drive that holds the apps' data. Every Android device has this service, so
 * apps use its manager without a check.
 *
 * <p>The sizes of packages (queryStatsForPackage and the others) are
 * measured by installd on Android. Andruna does not measure them
 * (docs/plan/quality-debt.md): they fail with the {@code IOException} the
 * manager's methods declare for storage that cannot be measured.
 * Quotas and reserved space are not supported, as on a volume without them.
 *
 * <p>Other methods: Android's unsupported path ({@link Coverage}).
 */
public final class StorageStatsService extends UnsupportedIStorageStatsManager {
    public static final String NAME = "storagestats";

    private final Coverage mCoverage;

    public StorageStatsService() {
        mCoverage = new Coverage(NAME, getClass(), IStorageStatsManager.Stub.class);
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

    private static RuntimeException failed(String message) {
        // How a service hands a checked exception to its manager.
        return new ParcelableException(new IOException(message));
    }

    /** The internal volume, the only one; another is an IOException, as on Android. */
    private static StatFs volume(String volumeUuid) {
        if (volumeUuid != StorageManager.UUID_PRIVATE_INTERNAL) {
            throw failed("Failed to find storage device for UUID " + volumeUuid);
        }
        try {
            return new StatFs("/data");
        } catch (IllegalArgumentException e) {
            throw failed("cannot read the size of /data: " + e.getMessage());
        }
    }

    @Override
    public boolean isQuotaSupported(String volumeUuid, String callingPackage) {
        return false;
    }

    @Override
    public boolean isReservedSupported(String volumeUuid, String callingPackage) {
        return false;
    }

    @Override
    public long getTotalBytes(String volumeUuid, String callingPackage) {
        return volume(volumeUuid).getTotalBytes();
    }

    /** Free space; no app cache that could be cleared is counted in it. */
    @Override
    public long getFreeBytes(String volumeUuid, String callingPackage) {
        return volume(volumeUuid).getAvailableBytes();
    }

    @Override
    public long getCacheQuotaBytes(String volumeUuid, int uid, String callingPackage) {
        if (uid != Binder.getCallingUid()) {
            throw new SecurityException("getCacheQuotaBytes of uid " + uid
                    + " needs android.permission.PACKAGE_USAGE_STATS");
        }
        return StorageManagerService.DEFAULT_CACHE_QUOTA;
    }

    @Override
    public StorageStats queryStatsForPackage(String volumeUuid, String packageName, int userId,
            String callingPackage) {
        throw failed("the size of " + packageName + " is not measured");
    }

    @Override
    public StorageStats queryStatsForUid(String volumeUuid, int uid, String callingPackage) {
        throw failed("the size of uid " + uid + " is not measured");
    }

    /** Other apps' use of the storage, which an app may not see without usage access. */
    @Override
    public StorageStats queryStatsForUser(String volumeUuid, int userId, String callingPackage) {
        throw new SecurityException(
                "queryStatsForUser needs android.permission.PACKAGE_USAGE_STATS");
    }

    @Override
    public ExternalStorageStats queryExternalStatsForUser(String volumeUuid, int userId,
            String callingPackage) {
        throw new SecurityException(
                "queryExternalStatsForUser needs android.permission.PACKAGE_USAGE_STATS");
    }
}
