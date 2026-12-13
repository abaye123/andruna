package org.andruna.server;

import android.content.ComponentName;
import android.content.Intent;
import android.content.pm.PackageManager;
import android.content.pm.PackageManager.ComponentEnabledSetting;
import android.content.pm.PackageParser;
import android.net.Uri;
import android.os.Binder;
import android.os.Build;
import android.os.Process;
import android.os.SystemClock;
import android.util.Slog;

import java.io.IOException;
import java.util.ArrayList;
import java.util.Arrays;
import java.util.Collection;
import java.util.HashMap;
import java.util.HashSet;
import java.util.LinkedHashMap;
import java.util.LinkedHashSet;
import java.util.List;
import java.util.Map;
import java.util.Set;

/**
 * Enabling and disabling components and whole packages, as Android's
 * PackageManagerService.setEnabledSettings does it: the caller's own
 * package, or any with {@code CHANGE_COMPONENT_ENABLED_STATE}. The states
 * are kept in {@link ComponentStates} and honored by every query and
 * launch ({@link Packages}).
 *
 * <p>A change is told with {@code ACTION_PACKAGE_CHANGED}
 * ({@link PackageChanges} says when). Without {@code DONT_KILL_APP} the
 * package's processes end first, the caller's own too, with an exit record
 * of {@code REASON_PACKAGE_STATE_CHANGE}. As on Android, a change of
 * components reaches only receivers registered at run time, and one of
 * components that are not exported only those of the package itself.
 */
public final class EnabledSettings {
    private static final String TAG = "AndrunaPackageManager";

    /** The activity manager's part. */
    public interface Activities {
        /** Ends the package's process, if one runs; it counts as ended at once. */
        void endPackage(String packageName);

        /**
         * Sends a broadcast of the system to the receivers of
         * {@code onlyPackages} (null: every package's).
         */
        void broadcast(Intent intent, Collection<String> onlyPackages);
    }

    private final Packages mPackages;
    private final Control mControl;
    private final PackageChanges mChanges =
            new PackageChanges(this::changed, SystemClock::uptimeMillis);
    private volatile Activities mActivities;

    EnabledSettings(Packages packages, Control control) {
        mPackages = packages;
        mControl = control;
    }

    public void setActivities(Activities activities) {
        mActivities = activities;
    }

    /** The state set for a component, else DEFAULT (the manifest's). */
    int get(ComponentName component) {
        if (component == null || mPackages.get(component.getPackageName()) == null) {
            throw new IllegalArgumentException("Unknown component: " + component);
        }
        return mPackages.componentStates().get(Packages.USER, component.getPackageName(),
                component.getClassName());
    }

    /** The state set for a whole package, else DEFAULT (the manifest's). */
    int get(String packageName) {
        if (packageName == null || (mPackages.uid(packageName) < 0
                && !UriHandoff.PACKAGE.equals(packageName)
                && !InstallRules.PACKAGE.equals(packageName))) {
            throw new IllegalArgumentException("Unknown package: " + packageName);
        }
        return mPackages.componentStates().getPackage(Packages.USER, packageName);
    }

    /** Forgets the gathered changes of a package that was uninstalled. */
    void forgetPackage(String packageName) {
        mChanges.forgetPackage(packageName);
    }

    /** Applies {@code settings} for the calling app: every one, or none when one is refused. */
    void set(List<ComponentEnabledSetting> settings, int userId) {
        int uid = Binder.getCallingUid();
        if (userId != Packages.USER && uid >= Process.FIRST_APPLICATION_UID) {
            throw new SecurityException("uid " + uid + " cannot set component states of user "
                    + userId);
        }
        checkSettings(settings);
        boolean allowed = Permissions.check(
                android.Manifest.permission.CHANGE_COMPONENT_ENABLED_STATE, uid)
                == PackageManager.PERMISSION_GRANTED;
        Set<String> own = new HashSet<>();
        for (Control.Pkg p : mControl.packagesForUid(uid)) {
            own.add(p.name);
        }
        List<ComponentStates.Change> changes = new ArrayList<>();
        for (ComponentEnabledSetting s : settings) {
            if (!allowed && !own.contains(s.getPackageName())) {
                throw new SecurityException("Attempt to change component state; pid="
                        + Binder.getCallingPid() + ", uid=" + uid + (s.isComponent()
                                ? ", component=" + s.getComponentName()
                                : ", package=" + s.getPackageName()));
            }
            if (mPackages.get(s.getPackageName()) == null) {
                throw new IllegalArgumentException(s.isComponent()
                        ? "Unknown component: " + s.getComponentName()
                        : "Unknown package: " + s.getPackageName());
            }
        }
        for (ComponentEnabledSetting s : settings) {
            if (!s.isComponent()) {
                changes.add(new ComponentStates.Change(s.getPackageName(), null,
                        s.getEnabledState()));
            } else if (checkComponent(s, allowed)) {
                changes.add(new ComponentStates.Change(s.getPackageName(), s.getClassName(),
                        s.getEnabledState()));
            }
        }
        Set<ComponentStates.Change> changed =
                mPackages.componentStates().setAll(Packages.USER, changes);
        if (settings.stream().anyMatch(
                s -> (s.getEnabledFlags() & PackageManager.SYNCHRONOUS) != 0)) {
            // The caller asked to return with the states on disk.
            try {
                mPackages.componentStates().sync();
            } catch (IOException e) {
                // The states hold until the system server ends.
                Slog.w(TAG, "cannot keep the component states", e);
            }
        }
        tell(settings, changed);
        // sysd registers the schemes of links by what is enabled (ADR 0199).
        // It reads that from the file, so it hears of it once that is written.
        Set<String> told = new LinkedHashSet<>();
        for (ComponentStates.Change c : changed) {
            told.add(c.pkg);
        }
        if (!told.isEmpty()) {
            mPackages.componentStates().whenKept(() -> {
                for (String pkg : told) {
                    Control.reply("components-changed " + pkg);
                }
            });
        }
    }

    /** Android's checks of the settings among themselves. */
    private static void checkSettings(List<ComponentEnabledSetting> settings) {
        Set<String> packages = new HashSet<>();
        Set<ComponentName> components = new HashSet<>();
        Map<String, Integer> flags = new HashMap<>();
        for (ComponentEnabledSetting s : settings) {
            int state = s.getEnabledState();
            if (state < PackageManager.COMPONENT_ENABLED_STATE_DEFAULT
                    || state > PackageManager.COMPONENT_ENABLED_STATE_DISABLED_UNTIL_USED) {
                throw new IllegalArgumentException("Invalid new component state: " + state);
            }
        }
        for (ComponentEnabledSetting s : settings) {
            if (!s.isComponent()) {
                if (!packages.add(s.getPackageName())) {
                    throw new IllegalArgumentException("The package " + s.getPackageName()
                            + " is duplicated");
                }
                continue;
            }
            if (!components.add(s.getComponentName())) {
                throw new IllegalArgumentException("The component " + s.getComponentName()
                        + " is duplicated");
            }
            int f = s.getEnabledFlags() & PackageManager.DONT_KILL_APP;
            Integer before = flags.putIfAbsent(s.getPackageName(), f);
            if (before != null && before != f) {
                throw new IllegalArgumentException("A conflict of the DONT_KILL_APP flag "
                        + "between components in the package " + s.getPackageName());
            }
        }
    }

    /** Whether the component's state may be set; false where Android only logs. */
    private boolean checkComponent(ComponentEnabledSetting s, boolean allowed) {
        String pkg = s.getPackageName();
        String cls = s.getClassName();
        if (!allowed && PackageManager.APP_DETAILS_ACTIVITY_CLASS_NAME.equals(cls)) {
            throw new SecurityException("Cannot disable a system-generated component");
        }
        PackageParser.Package p = mPackages.get(pkg);
        if (exported(p, cls) == null) {
            if (p.applicationInfo.targetSdkVersion >= Build.VERSION_CODES.JELLY_BEAN) {
                throw new IllegalArgumentException("Component class " + cls
                        + " does not exist in " + pkg);
            }
            Slog.w(TAG, "Failed setComponentEnabledSetting: component class " + cls
                    + " does not exist in " + pkg);
            return false;
        }
        int state = s.getEnabledState();
        if (state > PackageManager.COMPONENT_ENABLED_STATE_DISABLED) {
            // DISABLED_USER and DISABLED_UNTIL_USED are package states.
            Slog.e(TAG, "Failed setComponentEnabledSetting: component " + pkg + "/" + cls
                    + " requested an invalid new component state: " + state);
            return false;
        }
        return true;
    }

    /** Tells the changes, by package and by whether the app may live on. */
    private void tell(List<ComponentEnabledSetting> settings,
            Set<ComponentStates.Change> changed) {
        Map<String, List<String>> now = new LinkedHashMap<>();
        Map<String, List<String>> later = new LinkedHashMap<>();
        for (ComponentEnabledSetting s : settings) {
            String pkg = s.getPackageName();
            if (!changed.contains(new ComponentStates.Change(pkg, s.getClassName(),
                    s.getEnabledState()))) {
                continue;
            }
            boolean dontKill = (s.getEnabledFlags() & PackageManager.DONT_KILL_APP) != 0;
            (dontKill ? later : now).computeIfAbsent(pkg, k -> new ArrayList<>())
                    .add(s.isComponent() ? s.getClassName() : pkg);
        }
        if (now.isEmpty() && later.isEmpty()) {
            return;
        }
        long ident = Binder.clearCallingIdentity();
        try {
            mChanges.changed(now, later);
        } finally {
            Binder.restoreCallingIdentity(ident);
        }
    }

    /** {@link PackageChanges.Host}: ends the package, then broadcasts as Android's BroadcastHelper. */
    private void changed(String pkg, List<String> names, boolean dontKill) {
        Activities am = mActivities;
        PackageParser.Package p = mPackages.get(pkg);
        if (am == null || p == null) {
            return;
        }
        Slog.i(TAG, "package " + pkg + " changed: " + names + (dontKill ? "" : ", ending it"));
        if (!dontKill) {
            am.endPackage(pkg);
        }
        if (names.contains(pkg)) {
            am.broadcast(intent(pkg, names, dontKill), null);
            return;
        }
        List<String> exported = new ArrayList<>();
        List<String> internal = new ArrayList<>();
        for (String n : names) {
            (Boolean.FALSE.equals(exported(p, n)) ? internal : exported).add(n);
        }
        if (!internal.isEmpty()) {
            am.broadcast(intent(pkg, internal, dontKill), Set.of(pkg));
        }
        if (!exported.isEmpty()) {
            am.broadcast(intent(pkg, exported, dontKill), null);
        }
    }

    private Intent intent(String pkg, List<String> names, boolean dontKill) {
        Intent i = new Intent(Intent.ACTION_PACKAGE_CHANGED, Uri.fromParts("package", pkg, null));
        i.putExtra(Intent.EXTRA_CHANGED_COMPONENT_NAME, names.get(0));
        i.putExtra(Intent.EXTRA_CHANGED_COMPONENT_NAME_LIST, names.toArray(new String[0]));
        i.putExtra(Intent.EXTRA_DONT_KILL_APP, dontKill);
        i.putExtra(Intent.EXTRA_UID, mPackages.uid(pkg));
        i.putExtra(Intent.EXTRA_USER_HANDLE, Packages.USER);
        if (!names.contains(pkg)) {
            // No app is started for a change of components.
            i.addFlags(Intent.FLAG_RECEIVER_REGISTERED_ONLY);
        }
        return i;
    }

    /**
     * Whether the component {@code cls} of {@code p} (activity, alias,
     * receiver, service, provider) is exported; null when there is none.
     */
    private static Boolean exported(PackageParser.Package p, String cls) {
        for (List<PackageParser.Activity> l : Arrays.asList(p.activities, p.receivers)) {
            for (PackageParser.Activity a : l) {
                if (a.className.equals(cls)) {
                    return a.info.exported;
                }
            }
        }
        for (PackageParser.Service s : p.services) {
            if (s.className.equals(cls)) {
                return s.info.exported;
            }
        }
        for (PackageParser.Provider pr : p.providers) {
            if (pr.className.equals(cls)) {
                return pr.info.exported;
            }
        }
        return null;
    }
}
