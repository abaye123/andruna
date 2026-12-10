package org.andruna.server;

import android.app.AppOpsManager;
import android.content.AttributionSourceState;
import android.os.Parcel;
import android.os.RemoteException;
import android.permission.IPermissionChecker;

import org.andruna.server.gen.UnsupportedIPermissionChecker;

/**
 * {@code permission_checker}: the permission and the app op of every app
 * a piece of data passes through (an attribution chain), in one answer.
 * Content providers ask it about the caller of each query, with
 * {@code android.content.PermissionChecker}.
 *
 * <p>An app of the chain passes when its uid is the named package's, it
 * holds the permission ({@link Permissions}) and the permission's app op
 * is not refused ({@link AppOpsService}). For a special app access (an op
 * whose default is {@code MODE_DEFAULT}, as all files access) the op the
 * user allowed is enough. As on Android a missing permission is a hard
 * denial, an ignored op a soft one. Uses are not recorded, as in
 * {@link AppOpsService}, so there is nothing to finish.
 *
 * <p>Implemented: every method.
 */
public final class PermissionCheckerService extends UnsupportedIPermissionChecker {
    public static final String NAME = "permission_checker";

    private final AppOpsService mOps;
    private final Coverage mCoverage;

    public PermissionCheckerService(AppOpsService ops) {
        mOps = ops;
        mCoverage = new Coverage(NAME, getClass(), IPermissionChecker.Stub.class);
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

    private static AttributionSourceState next(AttributionSourceState s) {
        return s.next != null && s.next.length > 0 ? s.next[0] : null;
    }

    private static int opResult(int mode) {
        switch (mode) {
            case AppOpsManager.MODE_ALLOWED:
            case AppOpsManager.MODE_FOREGROUND:
                return PERMISSION_GRANTED;
            case AppOpsManager.MODE_IGNORED:
                return PERMISSION_SOFT_DENIED;
            default:
                return PERMISSION_HARD_DENIED;
        }
    }

    private int checkOne(String permission, int op, AttributionSourceState s) {
        if (s.packageName != null && s.uid >= android.os.Process.FIRST_APPLICATION_UID
                && mOps.checkPackage(s.uid, s.packageName) != AppOpsManager.MODE_ALLOWED) {
            return PERMISSION_HARD_DENIED;
        }
        if (s.renouncedPermissions != null) {
            for (String r : s.renouncedPermissions) {
                if (permission.equals(r)) {
                    return PERMISSION_HARD_DENIED;
                }
            }
        }
        boolean held = Permissions.check(permission, s.uid)
                == android.content.pm.PackageManager.PERMISSION_GRANTED;
        if (op == AppOpsManager.OP_NONE) {
            return held ? PERMISSION_GRANTED : PERMISSION_HARD_DENIED;
        }
        int mode = mOps.checkOperation(op, s.uid, s.packageName);
        if (AppOpsManager.opToDefaultMode(op) == AppOpsManager.MODE_DEFAULT) {
            return held || mode == AppOpsManager.MODE_ALLOWED
                    ? PERMISSION_GRANTED : PERMISSION_HARD_DENIED;
        }
        return held ? opResult(mode) : PERMISSION_HARD_DENIED;
    }

    @Override
    public int checkPermission(String permission, AttributionSourceState source,
            String message, boolean forDataDelivery, boolean startDataDelivery,
            boolean fromDatasource, int attributedOp) {
        if (permission == null || source == null) {
            throw new NullPointerException(permission == null ? "permission" : "source");
        }
        int op = AppOpsManager.permissionToOpCode(permission);
        // The data source itself already has the data.
        AttributionSourceState s = fromDatasource ? next(source) : source;
        for (; s != null; s = next(s)) {
            int r = checkOne(permission, op, s);
            if (r != PERMISSION_GRANTED) {
                return r;
            }
        }
        return PERMISSION_GRANTED;
    }

    @Override
    public int checkOp(int op, AttributionSourceState source, String message,
            boolean forDataDelivery, boolean startDataDelivery) {
        if (source == null) {
            throw new NullPointerException("source");
        }
        for (AttributionSourceState s = source; s != null; s = next(s)) {
            int r = opResult(mOps.checkOperation(op, s.uid, s.packageName));
            if (r != PERMISSION_GRANTED) {
                return r;
            }
        }
        return PERMISSION_GRANTED;
    }

    @Override
    public void finishDataDelivery(int op, AttributionSourceState source,
            boolean fromDatasource) {
        // Uses are not recorded.
    }
}
