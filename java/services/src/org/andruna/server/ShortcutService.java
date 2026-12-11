package org.andruna.server;

import android.content.Intent;
import android.content.IntentSender;
import android.content.pm.IShortcutService;
import android.content.pm.ParceledListSlice;
import android.content.pm.ShortcutInfo;
import android.content.pm.ShortcutManager;
import android.content.res.Resources;
import android.os.Binder;
import android.os.Parcel;
import android.os.RemoteException;
import android.os.SystemClock;
import android.util.Slog;

import org.andruna.server.gen.UnsupportedIShortcutService;

import java.util.ArrayList;
import java.util.LinkedHashMap;
import java.util.List;
import java.util.Map;

/**
 * {@code shortcut}: an app's dynamic shortcuts (set, add, update, remove,
 * disable, enable, and read back with getShortcuts), kept across system
 * server starts in its data ({@link ShortcutStore}, without bitmap icons),
 * forgotten when the package is reset or removed. Nothing shows them yet:
 * Andruna has no launcher
 * that lists shortcuts, and pinning is not supported
 * ({@code isRequestPinItemSupported} is false, as on a device whose
 * launcher cannot pin; {@code requestPinShortcut} returns false). Manifest
 * shortcuts are not read. Calls are not rate limited (Android does not
 * limit a foreground app either). See docs/plan/quality-debt.md.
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
                persistLocked();
            }
        }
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

    private synchronized boolean put(String pkg, List<ShortcutInfo> list, boolean replace) {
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
            m.clear();
        }
        for (ShortcutInfo s : list) {
            s.addFlags(ShortcutInfo.FLAG_DYNAMIC);
            m.put(s.getId(), s);
        }
        persistLocked();
        return true;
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
    public synchronized void pushDynamicShortcut(String packageName, ShortcutInfo shortcut,
            int userId) {
        check(packageName);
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
            m.remove(lowest);
        }
        shortcut.addFlags(ShortcutInfo.FLAG_DYNAMIC);
        m.put(shortcut.getId(), shortcut);
        persistLocked();
    }

    @Override
    public synchronized boolean updateShortcuts(String packageName, ParceledListSlice shortcuts,
            int userId) {
        check(packageName);
        Map<String, ShortcutInfo> m = of(packageName);
        for (ShortcutInfo s : list(shortcuts)) {
            ShortcutInfo old = m.get(s.getId());
            if (old != null) {
                old.copyNonNullFieldsFrom(s);
            }
        }
        persistLocked();
        return true;
    }

    @Override
    public synchronized void removeDynamicShortcuts(String packageName, List<String> shortcutIds,
            int userId) {
        check(packageName);
        Map<String, ShortcutInfo> m = of(packageName);
        for (String id : shortcutIds) {
            m.remove(id);
        }
        persistLocked();
    }

    @Override
    public synchronized void removeAllDynamicShortcuts(String packageName, int userId) {
        check(packageName);
        of(packageName).clear();
        persistLocked();
    }

    @Override
    public void removeLongLivedShortcuts(String packageName, List<String> shortcutIds,
            int userId) {
        removeDynamicShortcuts(packageName, shortcutIds, userId);
    }

    @Override
    public synchronized void disableShortcuts(String packageName, List<String> shortcutIds,
            CharSequence disabledMessage, int disabledMessageResId, int userId) {
        check(packageName);
        Map<String, ShortcutInfo> m = of(packageName);
        for (String id : shortcutIds) {
            // A disabled shortcut is removed from the dynamic ones.
            m.remove(id);
        }
        persistLocked();
    }

    @Override
    public void enableShortcuts(String packageName, List<String> shortcutIds, int userId) {
        check(packageName);
        // Only pinned and manifest shortcuts can be disabled and enabled;
        // there are none.
    }

    @Override
    public synchronized ParceledListSlice getShortcuts(String packageName, int matchFlags,
            int userId) {
        check(packageName);
        List<ShortcutInfo> out = new ArrayList<>();
        if ((matchFlags & ShortcutManager.FLAG_MATCH_DYNAMIC) != 0) {
            out.addAll(of(packageName).values());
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
