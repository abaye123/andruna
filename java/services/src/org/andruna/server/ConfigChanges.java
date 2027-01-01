package org.andruna.server;

import android.content.pm.ActivityInfo;
import android.content.res.Configuration;
import android.window.SizeConfigurationBuckets;

/**
 * What a configuration change does to a launched activity, decided as
 * WindowManager's ActivityRecord decides it (ensureActivityConfiguration,
 * getConfigurationChanges, shouldRelaunchLocked), for the cases a freeform
 * task window has (ADR 0088):
 *
 * <ul>
 * <li>nothing differs: nothing is sent;
 * <li>only the window configuration (bounds) or size changes within the
 *     size buckets the app reported differ: the new configuration is sent
 *     ({@code ActivityConfigurationChangeItem}), the app does not call
 *     onConfigurationChanged for it;
 * <li>the remaining changes are all handled by the activity
 *     ({@code android:configChanges}, or it declared that it uses no
 *     resources): the new configuration is sent and the activity's
 *     onConfigurationChanged runs;
 * <li>otherwise the activity is relaunched ({@code ActivityRelaunchItem}).
 * </ul>
 *
 * <p>{@code android:resizeableActivity="false"} is honored by the
 * compositor: such an activity's window keeps its size in dp (size
 * compatibility mode, ADR 0031), so resizing it changes no configuration
 * field and never relaunches it. So is one that locks its orientation,
 * while it is open (ADR 0293, {@link SizeHold}).
 */
public final class ConfigChanges {
    /** Nothing to send. */
    public static final int NONE = 0;
    /** Send the new configuration. */
    public static final int CONFIGURATION_CHANGED = 1;
    /** Relaunch the activity with the new configuration. */
    public static final int RELAUNCH = 2;

    private ConfigChanges() {}

    /**
     * The changes that count from {@code last} (the configuration the
     * activity has) to {@code now}: size changes that stay within the
     * app's size buckets and window configuration changes do not.
     */
    public static int changes(Configuration last, Configuration now,
            SizeConfigurationBuckets buckets) {
        int changes = last.diff(now);
        changes = SizeConfigurationBuckets.filterDiff(changes, last, now, buckets);
        return changes & ~ActivityInfo.CONFIG_WINDOW_CONFIGURATION;
    }

    /** {@link #NONE}, {@link #CONFIGURATION_CHANGED} or {@link #RELAUNCH}. */
    public static int decide(Configuration last, Configuration now, ActivityInfo info,
            SizeConfigurationBuckets buckets) {
        if (last.diff(now) == 0 && last.equals(now)) {
            return NONE;
        }
        int changes = changes(last, now, buckets);
        if (changes == 0) {
            return CONFIGURATION_CHANGED;
        }
        int handled = info.getRealConfigChanged();
        if ((handled & ActivityInfo.CONFIG_RESOURCES_UNUSED) != 0) {
            return CONFIGURATION_CHANGED;
        }
        return (changes & ~handled) != 0 ? RELAUNCH : CONFIGURATION_CHANGED;
    }

    /** For logs: the decision's name. */
    public static String name(int decision) {
        switch (decision) {
            case NONE:
                return "none";
            case CONFIGURATION_CHANGED:
                return "configuration-changed";
            case RELAUNCH:
                return "relaunch";
            default:
                return String.valueOf(decision);
        }
    }
}
