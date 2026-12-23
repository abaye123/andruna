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

    /** {@code ServiceInfo.FOREGROUND_SERVICE_TYPE_LOCATION}. */
    static final int TYPE_LOCATION = 8;
    /** {@code ServiceInfo.FOREGROUND_SERVICE_TYPE_CAMERA}. */
    static final int TYPE_CAMERA = 64;
    /** {@code ServiceInfo.FOREGROUND_SERVICE_TYPE_MICROPHONE}. */
    static final int TYPE_MICROPHONE = 128;
    /** {@code Build.VERSION_CODES.UPSIDE_DOWN_CAKE}. */
    private static final int API_34 = 34;
    /** Build.VERSION_CODES.O, from which background starts are limited. */
    private static final int API_26 = 26;

    /**
     * Whether an app targeting {@code targetSdk} may be in the foreground
     * with {@code type}, as Android 14's foreground service type policy
     * decides it for the location, the camera and the microphone: it needs
     * the type's own permission and one of those that guard the data
     * ({@code holds} says which the app holds), and as those are held only
     * while the app is in use, the service has to be started then
     * ({@code inUse}; for the location, ACCESS_BACKGROUND_LOCATION does
     * instead). The message of the SecurityException Android throws, or
     * null when it may. Other types' prerequisites are not checked
     * (docs/plan/quality-debt.md).
     */
    static String foregroundTypeDenial(int type, int targetSdk, String pkg,
            java.util.function.Predicate<String> holds, boolean inUse) {
        if (targetSdk < API_34 || type <= 0) {
            return null;
        }
        String p = "android.permission.";
        String d = null;
        if ((type & TYPE_LOCATION) != 0) {
            d = typeDenial("location", targetSdk, pkg, holds,
                    inUse || holds.test(p + "ACCESS_BACKGROUND_LOCATION"),
                    p + "FOREGROUND_SERVICE_LOCATION", p + "ACCESS_COARSE_LOCATION",
                    p + "ACCESS_FINE_LOCATION");
        }
        if (d == null && (type & TYPE_CAMERA) != 0) {
            d = typeDenial("camera", targetSdk, pkg, holds, inUse,
                    p + "FOREGROUND_SERVICE_CAMERA", p + "CAMERA");
        }
        if (d == null && (type & TYPE_MICROPHONE) != 0) {
            d = typeDenial("microphone", targetSdk, pkg, holds, inUse,
                    p + "FOREGROUND_SERVICE_MICROPHONE", p + "RECORD_AUDIO");
        }
        return d;
    }

    private static String typeDenial(String type, int targetSdk, String pkg,
            java.util.function.Predicate<String> holds, boolean usable, String all,
            String... any) {
        if (usable && holds.test(all) && java.util.Arrays.stream(any).anyMatch(holds)) {
            return null;
        }
        return "Starting FGS with type " + type + " callerApp=" + pkg + " targetSDK="
                + targetSdk + " requires permissions: all of the permissions allOf=true ["
                + all + "]  any of the permissions allOf=false [" + String.join(", ", any)
                + "]  and the app must be in the eligible state/exemptions to access the "
                + "foreground only permission";
    }

    /**
     * Whether {@code startService} of a service that is not started yet is
     * refused because its app is in the background, as ActivityManagerService's
     * getAppStartModeLOSP with appServicesRestrictedInBackgroundLOSP decide
     * it: only for an app that is {@code idle} (its uid was in the background
     * for BACKGROUND_SETTLE_TIME, a minute), targets API 26 or later, is not
     * a persistent system app and is not on the power-save allowlist
     * (DeviceIdleController's, of the system config's
     * {@code allow-in-power-save} entries and the apps the user exempted).
     * An older app is let through: its RUN_IN_BACKGROUND app op is allowed
     * by default.
     */
    static boolean backgroundStartRefused(int targetSdk, boolean idle, boolean persistent,
            boolean onPowerSaveAllowlist) {
        return idle && !persistent && !onPowerSaveAllowlist && targetSdk >= API_26;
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
