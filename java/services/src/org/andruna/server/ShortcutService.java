package org.andruna.server;

import android.app.ActivityManager;
import android.content.Intent;
import android.content.IntentSender;
import android.content.pm.ApplicationInfo;
import android.content.pm.IShortcutService;
import android.content.pm.PackageParser;
import android.content.pm.ParceledListSlice;
import android.content.pm.ShortcutInfo;
import android.content.pm.ShortcutManager;
import android.content.res.Configuration;
import android.content.res.Resources;
import android.os.Binder;
import android.os.LocaleList;
import android.os.Parcel;
import android.os.RemoteException;
import android.os.SystemClock;
import android.util.Slog;

import org.andruna.server.gen.UnsupportedIShortcutService;

import java.io.IOException;
import java.util.ArrayList;
import java.util.Collections;
import java.util.Comparator;
import java.util.HashMap;
import java.util.HashSet;
import java.util.IdentityHashMap;
import java.util.LinkedHashMap;
import java.util.List;
import java.util.Map;
import java.util.Set;
import java.util.concurrent.ExecutorService;
import java.util.concurrent.Executors;

/**
 * {@code shortcut}: an app's manifest shortcuts ({@link ManifestShortcuts})
 * and dynamic ones (set, add, update, remove, disable, enable, and read
 * back with getShortcuts). The dynamic ones are kept across system server
 * starts in its data ({@link ShortcutStore}, without bitmap icons) and
 * forgotten when the package is reset or removed.
 *
 * <p>They are shown in the app's jump list, what Windows shows for a right
 * click on its taskbar button (ADR 0251): each change, and each start of
 * the package's process, sends sysd the list ({@link ShortcutLine}).
 * {@link #open} starts the one the user chose.
 *
 * <p>Pinning is not supported ({@code isRequestPinItemSupported} is false,
 * as on a device whose launcher cannot pin; {@code requestPinShortcut}
 * returns false). Calls are not rate limited (Android does not limit a
 * foreground app either). See docs/plan/quality-debt.md.
 *
 * <p>Implemented: setDynamicShortcuts, addDynamicShortcuts,
 * pushDynamicShortcut, updateShortcuts, removeDynamicShortcuts,
 * removeAllDynamicShortcuts, removeLongLivedShortcuts, disableShortcuts,
 * enableShortcuts, getShortcuts, getMaxShortcutCountPerActivity,
 * getRemainingCallCount, getRateLimitResetTime, getIconMaxDimensions,
 * reportShortcutUsed, isRequestPinItemSupported, requestPinShortcut,
 * createShortcutResultIntent, onApplicationActive. Other methods: Android's
 * unsupported path.
 */
public final class ShortcutService extends UnsupportedIShortcutService {
    public static final String NAME = "shortcut";
    private static final String TAG = "AndrunaShortcuts";
    /** Android's defaults (config_shortcut... and ShortcutService). */
    private static final int MAX_SHORTCUTS = 15;
    private static final int MAX_UPDATES_PER_INTERVAL = 10;
    private static final long RESET_INTERVAL_MS = 24 * 60 * 60 * 1000L;
    private static final int MAX_ICON_DIMENSION_DP = 48;

    private final Packages mPackages;
    private final Coverage mCoverage;
    private final ShortcutStore mStore;
    /** Dynamic shortcuts by package, then by id, in the order they were set. */
    private final Map<String, Map<String, ShortcutInfo>> mShortcuts = new LinkedHashMap<>();
    /** The ones read from the store: the icon an app gave is not with them. */
    private final Set<ShortcutInfo> mRestored =
            Collections.newSetFromMap(new IdentityHashMap<>());
    /** Manifest shortcuts by package, as read; has its own lock. */
    private final Map<String, Map<String, ShortcutInfo>> mManifest = new HashMap<>();
    /** The last line sent for a package; the publisher's thread only. */
    private final Map<String, String> mShown = new HashMap<>();
    /** Packages whose list waits to be sent. */
    private final Set<String> mWaiting = new HashSet<>();
    /** Reads resources and converts icons, which no app's call waits for. */
    private final ExecutorService mPublisher = Executors.newSingleThreadExecutor(r -> {
        Thread t = new Thread(r, "AndrunaShortcuts");
        t.setDaemon(true);
        return t;
    });
    private volatile NotificationImages mImages;
    private volatile Starter mStarter;

    /** Starts what a shortcut opens. */
    interface Starter {
        /** Starts {@code intents} as the package's own; an ActivityManager result. */
        int start(int uid, String packageName, Intent[] intents);

        /** Opens the app as its icon does. */
        void open(String packageName);
    }

    public ShortcutService(Packages packages, ShortcutStore store) {
        mPackages = packages;
        mStore = store;
        mCoverage = new Coverage(NAME, getClass(), IShortcutService.Stub.class);
        restore();
    }

    public Coverage coverage() {
        return mCoverage;
    }

    /** Loads the kept shortcuts of packages still installed with the same uid. */
    private void restore() {
        mPackages.awaitKnown();
        int n = 0;
        for (Map.Entry<String, ShortcutStore.Entry> e : mStore.load().entrySet()) {
            String pkg = e.getKey();
            if (mPackages.uid(pkg) != e.getValue().uid) {
                continue;
            }
            Map<String, ShortcutInfo> m = of(pkg);
            for (byte[] bytes : e.getValue().shortcuts) {
                Parcel p = Parcel.obtain();
                try {
                    p.unmarshall(bytes, 0, bytes.length);
                    p.setDataPosition(0);
                    ShortcutInfo s = ShortcutInfo.CREATOR.createFromParcel(p);
                    m.put(s.getId(), s);
                    mRestored.add(s);
                    n++;
                } catch (RuntimeException ex) {
                    Slog.w(TAG, "a kept shortcut of " + pkg + " is unreadable", ex);
                } finally {
                    p.recycle();
                }
            }
        }
        if (n > 0) {
            Slog.i(TAG, n + " kept shortcut(s) restored");
        }
    }

    /**
     * Gives the store every package's shortcuts to write. Their icons are not
     * kept (a bitmap icon cannot be written as a parcel's bytes); resource
     * icons are. Locked.
     */
    private void persistLocked() {
        Map<String, ShortcutStore.Entry> out = new LinkedHashMap<>();
        for (Map.Entry<String, Map<String, ShortcutInfo>> e : mShortcuts.entrySet()) {
            List<byte[]> list = new ArrayList<>();
            for (ShortcutInfo s : e.getValue().values()) {
                ShortcutInfo copy = s.clone(0);
                copy.clearIcon();
                Parcel p = Parcel.obtain();
                try {
                    copy.writeToParcel(p, 0);
                    list.add(p.marshall());
                } catch (RuntimeException ex) {
                    // A parcel with binders or file descriptors in its
                    // intent's extras cannot be kept.
                    Slog.w(TAG, "shortcut " + s.getId() + " of " + e.getKey()
                            + " is not kept: " + ex);
                } finally {
                    p.recycle();
                }
            }
            out.put(e.getKey(), new ShortcutStore.Entry(mPackages.uid(e.getKey()), list));
        }
        mStore.save(out);
    }

    /** {@code package-reset}: the package's dynamic shortcuts go. */
    public Map<String, Integer> forgetPackage(String packageName) {
        Map<String, ShortcutInfo> gone;
        synchronized (this) {
            gone = mShortcuts.remove(packageName);
            if (gone != null) {
                mRestored.removeAll(gone.values());
                persistLocked();
            }
        }
        publish(packageName);
        return Map.of("shortcuts", gone != null ? gone.size() : 0);
    }

    @Override
    public boolean onTransact(int code, Parcel data, Parcel reply, int flags)
            throws RemoteException {
        if (mCoverage.unsupported(code)) {
            return false;
        }
        return super.onTransact(code, data, reply, flags);
    }

    /** From here on shortcuts can be shown and opened. */
    void start(NotificationImages images, Starter starter) {
        mImages = images;
        mStarter = starter;
    }

    /** The package was installed, updated or removed: its resources are other ones. */
    void packageFilesChanged(String pkg) {
        synchronized (mManifest) {
            mManifest.remove(pkg);
        }
        publish(pkg);
    }

    /** Sends sysd what {@code pkg} shows, soon and when it changed. */
    void publish(String pkg) {
        synchronized (mWaiting) {
            if (mImages == null || !mWaiting.add(pkg)) {
                return;
            }
        }
        mPublisher.execute(() -> {
            synchronized (mWaiting) {
                mWaiting.remove(pkg);
            }
            try {
                String line = line(pkg);
                if (!line.equals(mShown.put(pkg, line))) {
                    Control.reply(line);
                }
            } catch (RuntimeException e) {
                Slog.w(TAG, "the shortcuts of " + pkg + " are not shown", e);
            }
        });
    }

    /** As Android's launchers: the manifest's first, each kind by rank. */
    private String line(String pkg) {
        ShortcutLine line = new ShortcutLine(pkg);
        int uid = mPackages.uid(pkg);
        PackageParser.Package p = mPackages.get(pkg);
        if (uid < 0 || p == null) {
            return line.toString();
        }
        Resources res = null;
        for (ShortcutInfo s : manifest(pkg).values()) {
            if (s.isEnabled() && !line.full()) {
                res = res != null ? res : resources(pkg);
                line.add(s.getId(), label(s, res), NotificationCodec.resourceIcon(
                        pkg, s.getIconResourceId()));
            }
        }
        List<ShortcutInfo> dynamic = new ArrayList<>();
        Set<ShortcutInfo> restored = Collections.newSetFromMap(new IdentityHashMap<>());
        synchronized (this) {
            for (ShortcutInfo s : of(pkg).values()) {
                ShortcutInfo copy = s.clone(0);
                dynamic.add(copy);
                if (mRestored.contains(s)) {
                    restored.add(copy);
                }
            }
        }
        dynamic.sort(Comparator.comparingInt(ShortcutInfo::getRank));
        for (ShortcutInfo s : dynamic) {
            if (line.full()) {
                break;
            }
            if (s.getShortLabel() == null && s.getShortLabelResourceId() != 0 && res == null) {
                res = resources(pkg);
            }
            String icon = s.getIcon() == null && restored.contains(s) ? ShortcutLine.KEPT
                    : mImages.icon(s.getIcon(), pkg, uid);
            line.add(s.getId(), label(s, res), icon);
        }
        return line.toString();
    }

    private static String label(ShortcutInfo s, Resources res) {
        CharSequence own = s.getShortLabel();
        if (own != null) {
            return own.toString();
        }
        try {
            return res != null && s.getShortLabelResourceId() != 0
                    ? res.getText(s.getShortLabelResourceId()).toString() : null;
        } catch (Resources.NotFoundException e) {
            return null;
        }
    }

    /** The app's resources in its own languages, or null. */
    private Resources resources(String pkg) {
        // Not the parsed package's, which has no paths of its files yet.
        ApplicationInfo app = mPackages.applicationInfo(pkg, 0);
        if (app == null) {
            return null;
        }
        Configuration c = new Configuration(Resources.getSystem().getConfiguration());
        c.setLocales(LocaleList.getDefault());
        try {
            return Translucency.resources(app,
                    LocaleManagerService.configure(c, pkg));
        } catch (IOException | RuntimeException e) {
            Slog.w(TAG, "cannot read the resources of " + pkg, e);
            return null;
        }
    }

    /** {@code pkg}'s manifest shortcuts by id, in their order. */
    private Map<String, ShortcutInfo> manifest(String pkg) {
        synchronized (mManifest) {
            Map<String, ShortcutInfo> m = mManifest.get(pkg);
            if (m != null) {
                return m;
            }
        }
        PackageParser.Package p = mPackages.get(pkg);
        Resources res = p != null ? resources(pkg) : null;
        if (res == null) {
            return Map.of();
        }
        Map<String, ShortcutInfo> m = ManifestShortcuts.read(p, res, MAX_SHORTCUTS);
        synchronized (mManifest) {
            // Not what an update replaced meanwhile.
            if (mPackages.get(pkg) == p) {
                mManifest.put(pkg, m);
            }
        }
        return m;
    }

    /** An app cannot change its manifest shortcuts with these calls. */
    private void checkNotManifest(String pkg, Iterable<String> ids) {
        Map<String, ShortcutInfo> m = manifest(pkg);
        for (String id : ids) {
            if (m.containsKey(id)) {
                throw new IllegalArgumentException("Manifest shortcut ID=" + id
                        + " may not be manipulated via APIs");
            }
        }
    }

    private static List<String> ids(List<ShortcutInfo> list) {
        List<String> ids = new ArrayList<>();
        for (ShortcutInfo s : list) {
            ids.add(s.getId());
        }
        return ids;
    }

    /**
     * {@code shortcut-open}: the user chose the shortcut {@code id}. Its
     * intents start as the app's own; a shortcut that is gone, or that
     * does not start, opens the app.
     */
    void open(String pkg, String id) {
        Starter starter = mStarter;
        if (starter == null) {
            return;
        }
        ShortcutInfo s;
        synchronized (this) {
            s = of(pkg).get(id);
        }
        if (s == null) {
            s = manifest(pkg).get(id);
        }
        Intent[] intents = s != null && s.isEnabled() ? s.getIntents() : null;
        int result = ActivityManager.START_CANCELED;
        if (intents != null && intents.length > 0) {
            intents[0].addFlags(Intent.FLAG_ACTIVITY_NEW_TASK);
            result = starter.start(mPackages.uid(pkg), pkg, intents);
        }
        // Without the id, which may name a person.
        Slog.i(TAG, pkg + ": a shortcut was chosen"
                + (s == null ? ", which is not known" : ": " + result));
        if (!ActivityManager.isStartResultSuccessful(result)) {
            starter.open(pkg);
        }
    }

    /** The calling uid must own {@code pkg}. */
    private void check(String pkg) {
        int uid = Binder.getCallingUid();
        if (uid != android.os.Process.SYSTEM_UID && mPackages.uid(pkg) != uid) {
            throw new SecurityException("calling uid " + uid + " is not " + pkg);
        }
    }

    private Map<String, ShortcutInfo> of(String pkg) {
        return mShortcuts.computeIfAbsent(pkg, k -> new LinkedHashMap<>());
    }

    @SuppressWarnings("unchecked")
    private static List<ShortcutInfo> list(ParceledListSlice slice) {
        return slice != null ? (List<ShortcutInfo>) slice.getList() : new ArrayList<>();
    }

    private boolean put(String pkg, List<ShortcutInfo> list, boolean replace) {
        checkNotManifest(pkg, ids(list));
        putChecked(pkg, list, replace);
        publish(pkg);
        return true;
    }

    private synchronized void putChecked(String pkg, List<ShortcutInfo> list, boolean replace) {
        Map<String, ShortcutInfo> m = of(pkg);
        int after = replace ? list.size() : m.size();
        if (!replace) {
            for (ShortcutInfo s : list) {
                if (!m.containsKey(s.getId())) {
                    after++;
                }
            }
        }
        if (after > MAX_SHORTCUTS) {
            throw new IllegalArgumentException("Max number of dynamic shortcuts exceeded");
        }
        if (replace) {
            mRestored.removeAll(m.values());
            m.clear();
        }
        for (ShortcutInfo s : list) {
            s.addFlags(ShortcutInfo.FLAG_DYNAMIC);
            mRestored.remove(m.put(s.getId(), s));
        }
        persistLocked();
    }

    @Override
    public boolean setDynamicShortcuts(String packageName, ParceledListSlice shortcutInfoList,
            int userId) {
        check(packageName);
        return put(packageName, list(shortcutInfoList), true);
    }

    @Override
    public boolean addDynamicShortcuts(String packageName, ParceledListSlice shortcutInfoList,
            int userId) {
        check(packageName);
        return put(packageName, list(shortcutInfoList), false);
    }

    @Override
    public void pushDynamicShortcut(String packageName, ShortcutInfo shortcut, int userId) {
        check(packageName);
        checkNotManifest(packageName, List.of(shortcut.getId()));
        push(packageName, shortcut);
        publish(packageName);
    }

    private synchronized void push(String packageName, ShortcutInfo shortcut) {
        Map<String, ShortcutInfo> m = of(packageName);
        if (!m.containsKey(shortcut.getId()) && m.size() >= MAX_SHORTCUTS) {
            // Android removes the lowest-ranked one to make room.
            String lowest = null;
            int rank = Integer.MIN_VALUE;
            for (ShortcutInfo s : m.values()) {
                if (s.getRank() >= rank) {
                    rank = s.getRank();
                    lowest = s.getId();
                }
            }
            mRestored.remove(m.remove(lowest));
        }
        shortcut.addFlags(ShortcutInfo.FLAG_DYNAMIC);
        mRestored.remove(m.put(shortcut.getId(), shortcut));
        persistLocked();
    }

    @Override
    public boolean updateShortcuts(String packageName, ParceledListSlice shortcuts,
            int userId) {
        check(packageName);
        List<ShortcutInfo> list = list(shortcuts);
        checkNotManifest(packageName, ids(list));
        synchronized (this) {
            Map<String, ShortcutInfo> m = of(packageName);
            for (ShortcutInfo s : list) {
                ShortcutInfo old = m.get(s.getId());
                if (old != null) {
                    old.copyNonNullFieldsFrom(s);
                }
            }
            persistLocked();
        }
        publish(packageName);
        return true;
    }

    @Override
    public void removeDynamicShortcuts(String packageName, List<String> shortcutIds,
            int userId) {
        check(packageName);
        remove(packageName, shortcutIds);
    }

    private void remove(String packageName, List<String> ids) {
        checkNotManifest(packageName, ids);
        synchronized (this) {
            Map<String, ShortcutInfo> m = of(packageName);
            for (String id : ids) {
                mRestored.remove(m.remove(id));
            }
            persistLocked();
        }
        publish(packageName);
    }

    @Override
    public void removeAllDynamicShortcuts(String packageName, int userId) {
        check(packageName);
        synchronized (this) {
            Map<String, ShortcutInfo> m = of(packageName);
            mRestored.removeAll(m.values());
            m.clear();
            persistLocked();
        }
        publish(packageName);
    }

    @Override
    public void removeLongLivedShortcuts(String packageName, List<String> shortcutIds,
            int userId) {
        removeDynamicShortcuts(packageName, shortcutIds, userId);
    }

    @Override
    public void disableShortcuts(String packageName, List<String> shortcutIds,
            CharSequence disabledMessage, int disabledMessageResId, int userId) {
        check(packageName);
        // A disabled shortcut is removed from the dynamic ones.
        remove(packageName, shortcutIds);
    }

    @Override
    public void enableShortcuts(String packageName, List<String> shortcutIds, int userId) {
        check(packageName);
        checkNotManifest(packageName, shortcutIds);
        // Only pinned shortcuts stay when they are disabled; there are none.
    }

    @Override
    public ParceledListSlice getShortcuts(String packageName, int matchFlags, int userId) {
        check(packageName);
        List<ShortcutInfo> out = new ArrayList<>();
        if ((matchFlags & ShortcutManager.FLAG_MATCH_MANIFEST) != 0) {
            for (ShortcutInfo s : manifest(packageName).values()) {
                // A disabled one that is not pinned does not exist for the app.
                if (s.isEnabled()) {
                    out.add(s.clone(ShortcutInfo.CLONE_REMOVE_FOR_CREATOR));
                }
            }
        }
        if ((matchFlags & ShortcutManager.FLAG_MATCH_DYNAMIC) != 0) {
            synchronized (this) {
                out.addAll(of(packageName).values());
            }
        }
        return new ParceledListSlice<>(out);
    }

    @Override
    public int getMaxShortcutCountPerActivity(String packageName, int userId) {
        check(packageName);
        return MAX_SHORTCUTS;
    }

    @Override
    public int getRemainingCallCount(String packageName, int userId) {
        check(packageName);
        return MAX_UPDATES_PER_INTERVAL;
    }

    @Override
    public long getRateLimitResetTime(String packageName, int userId) {
        check(packageName);
        return SystemClock.elapsedRealtime() + RESET_INTERVAL_MS;
    }

    @Override
    public int getIconMaxDimensions(String packageName, int userId) {
        check(packageName);
        float density = Resources.getSystem().getDisplayMetrics().density;
        return (int) (MAX_ICON_DIMENSION_DP * (density > 0 ? density : 1f));
    }

    @Override
    public void reportShortcutUsed(String packageName, String shortcutId, int userId) {
        check(packageName);
        // Usage feeds the launcher's ranking; there is no launcher.
    }

    @Override
    public void onApplicationActive(String packageName, int userId) {
    }

    @Override
    public boolean isRequestPinItemSupported(String packageName, int user, int requestType) {
        // No launcher that can pin shortcuts or widgets.
        return false;
    }

    @Override
    public boolean requestPinShortcut(String packageName, ShortcutInfo shortcut,
            IntentSender resultIntent, int userId) {
        check(packageName);
        return false;
    }

    @Override
    public Intent createShortcutResultIntent(String packageName, ShortcutInfo shortcut,
            int userId) {
        check(packageName);
        return null;
    }
}
