package org.andruna.server;

import android.app.ILocaleManager;
import android.app.LocaleConfig;
import android.content.Intent;
import android.content.res.Configuration;
import android.os.Binder;
import android.os.LocaleList;
import android.os.Parcel;
import android.os.RemoteException;
import android.util.Slog;

import org.andruna.server.gen.UnsupportedILocaleManager;

import java.util.HashMap;
import java.util.Map;
import java.util.concurrent.atomic.AtomicInteger;
import java.util.function.Consumer;

/**
 * {@code locale} (ADR 0139): the system locales are Windows' languages (the
 * system server's default locale list, which {@link SystemServer} sets
 * from {@code ro.andruna.locales}, sysd's list of Windows' preferred
 * languages, and {@link #setSystemLocales} when they change); an app's own locales ({@code
 * LocaleManager.setApplicationLocales}, the per-app language of Android 13)
 * are kept by package in the system server's data ({@link AppLocales}) and
 * returned by {@code getApplicationLocales}. An app may set and read only
 * its own (a caller naming another package gets Android's
 * SecurityException).
 *
 * <p>As on Android, the app runs with them: its configuration's locales are
 * its own followed by the system's ({@link #configure}), from the start of
 * its process; a change goes to its running activities as a configuration
 * change (a relaunch unless they handle {@code locale}) and is announced to
 * the app with {@code ACTION_LOCALE_CHANGED}.
 */
public final class LocaleManagerService extends UnsupportedILocaleManager {
    public static final String NAME = "locale";
    private static final String TAG = "AndrunaLocales";

    private static volatile LocaleManagerService sInstance;
    /**
     * Changes of the system's and of apps' own locales so far (added to the
     * global configuration's sequence).
     */
    private static final AtomicInteger sGeneration = new AtomicInteger();

    private final Coverage mCoverage;
    private final Control mControl;
    private final AppLocales mApp;
    private final Map<String, LocaleConfig> mOverride = new HashMap<>();
    private volatile Consumer<String> mChanged = pkg -> { };
    private volatile Consumer<Intent> mBroadcaster = i -> { };

    /** The service, with the app locales kept in {@code store}. */
    public LocaleManagerService(Control control, AppLocales store) {
        mControl = control;
        mApp = store;
        mCoverage = new Coverage(NAME, getClass(), ILocaleManager.Stub.class);
        sInstance = this;
    }

    /**
     * Gives {@code c} the locales {@code packageName} runs with when it set
     * its own: those first, then the system's (as Android's
     * PackageConfigurationUpdater applies them to the app's process and
     * activities), with the layout direction of the first. Unchanged
     * otherwise. Returns {@code c}.
     */
    public static Configuration configure(Configuration c, String packageName) {
        LocaleManagerService s = sInstance;
        if (s == null || packageName == null) {
            return c;
        }
        String own = s.mApp.get(packageName);
        if (own.isEmpty()) {
            return c;
        }
        c.setLocales(LocaleList.forLanguageTags(
                AppLocales.combine(own, c.getLocales().toLanguageTags())));
        return c;
    }

    /**
     * The global configuration of {@code packageName}'s process on display
     * {@code d}: the display's, with the app's own locales ({@link #configure}).
     */
    public static Configuration globalConfiguration(Control.DisplaySpec d, String packageName) {
        Configuration c = configure(DisplayManagerService.configuration(d), packageName);
        // A newer sequence number after each change of an app's locales:
        // the app's ConfigurationController and ResourcesManager drop a
        // process configuration whose number is not newer than theirs, as
        // they would drop a stale one from Android's window manager.
        c.seq += sGeneration.get();
        return c;
    }

    /** Numbers the process configurations (see {@link #processConfiguration}). */
    private static final AtomicInteger sProcessSeq = new AtomicInteger();

    /**
     * The configuration of {@code packageName}'s process whose task window
     * is {@code task} (null: none) on display {@code d}: the global one with
     * the window's, as Android's WindowProcessController follows the
     * activity last added to the process. Code that asks the application
     * for the size (React Native) gets the window's, not the monitor's.
     */
    public static Configuration processConfiguration(Control.DisplaySpec d, TaskConfig task,
            String packageName) {
        Configuration c = globalConfiguration(d, packageName);
        c.updateFrom(overrideConfiguration(task, packageName));
        // Newer than each one before it: a process drops one that is not,
        // and those of two windows have numbers in any order.
        c.seq = sProcessSeq.incrementAndGet();
        return c;
    }

    /**
     * The override configuration of {@code packageName}'s task window
     * ({@code task} null: none). For an app with its own locales the layout
     * direction is left to them, as Android's window manager leaves it to
     * the locale; the task window's direction is the system's.
     */
    public static Configuration overrideConfiguration(TaskConfig task, String packageName) {
        Configuration c = task != null ? task.overrideConfiguration() : new Configuration();
        LocaleManagerService s = sInstance;
        if (task != null && s != null && packageName != null
                && !s.mApp.get(packageName).isEmpty()) {
            c.screenLayout &= ~Configuration.SCREENLAYOUT_LAYOUTDIR_MASK;
        }
        if (task != null) {
            // The task's sequence does not move when an app's locales change;
            // ActivityThread drops an activity configuration whose sequence
            // is not newer than the one it has. Both parts only grow.
            c.seq += sGeneration.get();
        }
        return c;
    }

    /**
     * The user's languages are {@code tags} now: the system's default
     * locale list, from which every configuration is made. False when they
     * already were, or name no locale.
     */
    static boolean setSystemLocales(String tags) {
        LocaleList list = LocaleList.forLanguageTags(tags);
        if (list.isEmpty() || list.equals(LocaleList.getDefault())) {
            return false;
        }
        LocaleList.setDefault(list);
        sGeneration.incrementAndGet();
        Slog.i(TAG, "system locales " + list.toLanguageTags());
        return true;
    }

    /** Told the package whose own locales changed, to bring its activities to them. */
    public void setChangeListener(Consumer<String> changed) {
        mChanged = changed;
    }

    /** Sends the {@code ACTION_LOCALE_CHANGED} of a package whose locales changed. */
    public void setBroadcaster(Consumer<Intent> broadcaster) {
        mBroadcaster = broadcaster;
    }

    @Override
    public boolean onTransact(int code, Parcel data, Parcel reply, int flags)
            throws RemoteException {
        if (mCoverage.unsupported(code)) {
            return false;
        }
        return super.onTransact(code, data, reply, flags);
    }

    private void check(String packageName) {
        Callers.checkPackage(mControl, Binder.getCallingUid(), packageName);
    }

    @Override
    public void setApplicationLocales(String packageName, int userId, LocaleList locales,
            boolean fromDelegate) {
        check(packageName);
        String tags = locales != null ? locales.toLanguageTags() : "";
        if (!mApp.set(packageName, tags)) {
            return;
        }
        String now = mApp.get(packageName);
        sGeneration.incrementAndGet();
        Slog.i(TAG, packageName + " runs with its own locales [" + now + "]");
        long ident = Binder.clearCallingIdentity();
        try {
            mChanged.accept(packageName);
            // To the app only, as Android's notifyAppWhoseLocaleChanged.
            Intent i = new Intent(Intent.ACTION_LOCALE_CHANGED)
                    .setPackage(packageName)
                    .putExtra(Intent.EXTRA_PACKAGE_NAME, packageName)
                    .putExtra(Intent.EXTRA_LOCALE_LIST, LocaleList.forLanguageTags(now))
                    .addFlags(Intent.FLAG_RECEIVER_REGISTERED_ONLY_BEFORE_BOOT
                            | Intent.FLAG_RECEIVER_FOREGROUND);
            mBroadcaster.accept(i);
        } finally {
            Binder.restoreCallingIdentity(ident);
        }
    }

    @Override
    public LocaleList getApplicationLocales(String packageName, int userId) {
        check(packageName);
        String tags = mApp.get(packageName);
        return tags.isEmpty() ? LocaleList.getEmptyLocaleList()
                : LocaleList.forLanguageTags(tags);
    }

    @Override
    public LocaleList getSystemLocales() {
        return LocaleList.getDefault();
    }

    @Override
    public void setOverrideLocaleConfig(String packageName, int userId, LocaleConfig config) {
        check(packageName);
        synchronized (mOverride) {
            if (config == null) {
                mOverride.remove(packageName);
            } else {
                mOverride.put(packageName, config);
            }
        }
    }

    @Override
    public LocaleConfig getOverrideLocaleConfig(String packageName, int userId) {
        check(packageName);
        synchronized (mOverride) {
            return mOverride.get(packageName);
        }
    }

    /** {@code package-reset}: the package's locales are forgotten. */
    public Map<String, Integer> forgetPackage(String packageName) {
        Map<String, Integer> m = new HashMap<>();
        if (mApp.forgetPackage(packageName) > 0) {
            m.put("app locales", 1);
        }
        synchronized (mOverride) {
            mOverride.remove(packageName);
        }
        return m;
    }
}
