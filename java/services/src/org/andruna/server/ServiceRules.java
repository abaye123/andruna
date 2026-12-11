package org.andruna.server;

/**
 * Who may start, bind or stop a service, as Android's ActiveServices
 * checks it: the service's own uid and the system always; another app
 * only when the service is exported and the caller holds the permission
 * the service requires. Plain Java, so the host tests run it.
 */
public final class ServiceRules {
    /** {@code Process.FIRST_APPLICATION_UID}. */
    public static final int FIRST_APPLICATION_UID = 10000;

    /** Why a caller may not use a service, or {@link #ALLOWED}. */
    public enum Access {
        ALLOWED,
        NOT_EXPORTED,
        PERMISSION
    }

    public static final Access ALLOWED = Access.ALLOWED;

    private ServiceRules() {}

    /**
     * Whether {@code callerUid} may use a service of {@code serviceUid}
     * that is {@code exported} and requires {@code permission} (null for
     * none), which the caller holds or not.
     */
    public static Access check(int callerUid, int serviceUid, boolean exported, String permission,
            boolean callerHoldsPermission) {
        if (callerUid == serviceUid || callerUid < FIRST_APPLICATION_UID) {
            return Access.ALLOWED;
        }
        if (!exported) {
            return Access.NOT_EXPORTED;
        }
        if (permission != null && !callerHoldsPermission) {
            return Access.PERMISSION;
        }
        return Access.ALLOWED;
    }

    /** {@link #foregroundType}: the manifest does not allow it. */
    static final int BAD_TYPE = -2;
    private static final int TYPE_MANIFEST = -1;

    /**
     * The type a service is in the foreground with: {@code asked} by
     * startForeground (ServiceInfo.FOREGROUND_SERVICE_TYPE_*, MANIFEST for
     * all the manifest has), of the {@code declared} ones.
     */
    static int foregroundType(int asked, int declared) {
        if (asked == TYPE_MANIFEST) {
            return declared;
        }
        return (asked & declared) == asked ? asked : BAD_TYPE;
    }

    /** The message of the SecurityException Android throws for {@code a}. */
    public static String denial(Access a, String component, String permission, int callerUid) {
        switch (a) {
            case NOT_EXPORTED:
                return "Not allowed to bind to service " + component + " from uid " + callerUid
                        + ": not exported";
            case PERMISSION:
                return "Not allowed to bind to service " + component + " from uid " + callerUid
                        + ": requires " + permission;
            default:
                return null;
        }
    }
}
