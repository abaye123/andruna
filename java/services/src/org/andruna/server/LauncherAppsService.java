package org.andruna.server;

import android.content.ComponentName;
import android.content.Intent;
import android.content.pm.ActivityInfo;
import android.content.pm.ILauncherApps;
import android.content.pm.IOnAppsChangedListener;
import android.content.pm.IncrementalStatesInfo;
import android.content.pm.LauncherActivityInfoInternal;
import android.content.pm.PackageParser;
import android.content.pm.ParceledListSlice;
import android.os.Parcel;
import android.os.RemoteException;
import android.os.UserHandle;

import org.andruna.server.gen.UnsupportedILauncherApps;

import java.util.ArrayList;
import java.util.List;

/**
 * {@code launcherapps}: the launcher activities of the installed packages
 * (those with a MAIN/LAUNCHER intent filter), for apps that list apps
 * (launchers, app pickers). Change listeners are accepted and kept, but
 * not called yet: installs and removals while an app runs are not
 * reported to them (docs/plan/quality-debt.md). Every package is fully
 * loaded (no incremental installs) and enabled.
 *
 * <p>Implemented: getUserProfiles (the one user), addOnAppsChangedListener,
 * removeOnAppsChangedListener,
 * getLauncherActivities, resolveLauncherActivityInternal,
 * isPackageEnabled, isActivityEnabled, getApplicationInfo. Other methods: Android's
 * unsupported path.
 */
public final class LauncherAppsService extends UnsupportedILauncherApps {
    public static final String NAME = "launcherapps";

    private final Control mControl;
    private final Packages mPackages;
    private final Coverage mCoverage;
    private final List<IOnAppsChangedListener> mListeners = new ArrayList<>();

    public LauncherAppsService(Control control, Packages packages) {
        mControl = control;
        mPackages = packages;
        mCoverage = new Coverage(NAME, getClass(), ILauncherApps.Stub.class);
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
    public List<UserHandle> getUserProfiles() {
        return List.of(UserHandle.of(Packages.USER));
    }

    @Override
    public void addOnAppsChangedListener(String callingPackage, IOnAppsChangedListener listener) {
        synchronized (mListeners) {
            mListeners.add(listener);
        }
    }

    @Override
    public void removeOnAppsChangedListener(IOnAppsChangedListener listener) {
        synchronized (mListeners) {
            mListeners.removeIf(l -> l.asBinder() == listener.asBinder());
        }
    }

    private static LauncherActivityInfoInternal internal(ActivityInfo ai, UserHandle user) {
        return new LauncherActivityInfoInternal(ai, new IncrementalStatesInfo(false, 1f, 0),
                user, false);
    }

    /** The launcher activities of {@code pkg}, in manifest order. */
    private void launcherActivities(String pkg, UserHandle user,
            List<LauncherActivityInfoInternal> out) {
        PackageParser.Package p = mPackages.get(pkg);
        if (p == null) {
            return;
        }
        for (PackageParser.Activity a : p.activities) {
            for (PackageParser.ActivityIntentInfo f : a.intents) {
                if (f.hasAction(Intent.ACTION_MAIN) && f.hasCategory(Intent.CATEGORY_LAUNCHER)) {
                    ActivityInfo ai = mPackages.activityInfo(
                            new ComponentName(pkg, a.info.name), 0);
                    if (ai != null) {
                        out.add(internal(ai, user));
                    }
                    break;
                }
            }
        }
    }

    @Override
    public ParceledListSlice getLauncherActivities(String callingPackage, String packageName,
            UserHandle user) {
        List<LauncherActivityInfoInternal> out = new ArrayList<>();
        if (packageName != null) {
            launcherActivities(packageName, user, out);
        } else {
            for (String pkg : mControl.packageNames()) {
                launcherActivities(pkg, user, out);
            }
        }
        return new ParceledListSlice<>(out);
    }

    @Override
    public LauncherActivityInfoInternal resolveLauncherActivityInternal(String callingPackage,
            ComponentName component, UserHandle user) {
        ActivityInfo ai = mPackages.activityInfo(component, 0);
        return ai == null ? null : internal(ai, user);
    }

    @Override
    public boolean isPackageEnabled(String callingPackage, String packageName, UserHandle user) {
        return mPackages.get(packageName) != null;
    }

    @Override
    public android.content.pm.ApplicationInfo getApplicationInfo(String callingPackage,
            String packageName, int flags, UserHandle user) {
        return mPackages.applicationInfo(packageName, flags);
    }

    @Override
    public boolean isActivityEnabled(String callingPackage, ComponentName component,
            UserHandle user) {
        return mPackages.activityInfo(component, 0) != null;
    }
}
