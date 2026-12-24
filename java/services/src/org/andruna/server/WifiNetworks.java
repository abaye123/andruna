package org.andruna.server;

import android.content.Intent;
import android.net.wifi.WifiConfiguration;
import android.net.wifi.WifiManager;
import android.net.wifi.WifiNetworkSuggestion;
import android.os.Handler;
import android.os.SystemClock;

import java.util.ArrayList;
import java.util.Collections;
import java.util.HashMap;
import java.util.List;
import java.util.Map;
import java.util.TreeMap;
import java.util.function.BooleanSupplier;
import java.util.function.Consumer;
import java.util.function.IntPredicate;

/**
 * The networks apps bring themselves (ADR 0267): what an app that targets
 * API 28 or lower adds with {@code addNetwork}, and suggestions. They are
 * kept in memory only, passwords included, and never become a profile of
 * Windows. The user's own networks are not here: an app of that kind sees
 * the one the PC is on as number {@link #THE_PCS}, without anything of it
 * but the name.
 *
 * <p>sysd asks the user before each join and puts the PC back when the app
 * lets go or ends.
 */
final class WifiNetworks implements WifiLink.Listener {
    /** The number of the network the PC is on. */
    static final int THE_PCS = 0;
    private static final int MAX_PER_APP = 128;
    /** 64 hexadecimal digits; a WPA3 password may be longer than WPA2's 63. */
    private static final int MAX_KEY = 128;
    private static final long SCAN_MS = 10_000;
    /** After a suggested network could not be joined. */
    private static final long PAUSE_MS = 5 * 60_000;

    private static final class Config {
        final int uid;
        final String packageName;
        final WifiConfiguration config;

        Config(int uid, String packageName, WifiConfiguration config) {
            this.uid = uid;
            this.packageName = packageName;
            this.config = config;
        }
    }

    private static final class Suggestions {
        final int uid;
        final List<WifiNetworkSuggestion> list = new ArrayList<>();
        /** The user said no: not asked again until the app, in use, adds some. */
        boolean refused;

        Suggestions(int uid) {
            this.uid = uid;
        }
    }

    /** A join under way or done. */
    private final class Attempt implements WifiLink.Joiner {
        final BrokerCodec.Caller caller;
        final int config;
        final WifiNetworkSuggestion suggestion;
        final WifiWire.Join join;
        int id;
        boolean on;
        boolean over;
        private boolean mAgain;

        Attempt(BrokerCodec.Caller caller, int config, WifiNetworkSuggestion suggestion,
                WifiWire.Join join) {
            this.caller = caller;
            this.config = config;
            this.suggestion = suggestion;
            this.join = join;
        }

        void start() {
            if (!over) {
                id = mLink.join(caller, join, this);
            }
        }

        @Override
        public void joined() {
            on = true;
            // It names the network, so it is only for who may know it.
            if (suggestion != null && suggestion.isAppInteractionRequired
                    && mMayKnow.test(caller.uid)) {
                Intent i = new Intent(WifiManager.ACTION_WIFI_NETWORK_SUGGESTION_POST_CONNECTION);
                i.putExtra(WifiManager.EXTRA_NETWORK_SUGGESTION, suggestion);
                i.setPackage(caller.packageName);
                Consumer<Intent> b = mBroadcaster;
                if (b != null) {
                    b.accept(i);
                }
            }
        }

        @Override
        public void ended(int reason) {
            if (over) {
                return;
            }
            if (reason == WifiWire.NOT_FOUND && !mAgain) {
                // Perhaps it was not heard yet: once more after a scan.
                mAgain = true;
                mLink.scan(WifiLink.SYSTEM);
                mHandler.postDelayed(this::start, SCAN_MS);
                return;
            }
            over = true;
            mAttempts.remove(this);
            if (suggestion != null) {
                mPausedUntil = SystemClock.elapsedRealtime() + PAUSE_MS;
                Suggestions s = mSuggestions.get(caller.packageName);
                if (s != null && reason == WifiWire.REFUSED) {
                    s.refused = true;
                }
            }
        }

        void leave() {
            if (!over) {
                over = true;
                mAttempts.remove(this);
                if (id != 0) {
                    mLink.leave(id);
                }
            }
        }
    }

    private final WifiLink mLink;
    private final Handler mHandler;
    /** Whether the adapter is on a network. */
    private final BooleanSupplier mConnected;
    /** Whether an app (its uid) may know the network the PC is on. */
    private final IntPredicate mMayKnow;
    private volatile Consumer<Intent> mBroadcaster;
    // All below on the handler's thread, but for the two maps, which their
    // lock guards.
    private final Object mLock = new Object();
    private final Map<Integer, Config> mConfigs = new TreeMap<>();
    private int mNextConfig = THE_PCS + 1;
    private final Map<String, Suggestions> mSuggestions =
            new java.util.concurrent.ConcurrentHashMap<>();
    private final List<Attempt> mAttempts = new java.util.concurrent.CopyOnWriteArrayList<>();
    private long mPausedUntil;

    WifiNetworks(WifiLink link, BooleanSupplier connected, IntPredicate mayKnow) {
        mLink = link;
        mHandler = link.handler();
        mConnected = connected;
        mMayKnow = mayKnow;
        link.addListener(this);
    }

    void setBroadcaster(Consumer<Intent> b) {
        mBroadcaster = b;
    }

    /** What sysd is to join for a configuration; null when it cannot. */
    static WifiWire.Join join(WifiConfiguration c) {
        byte[] ssid = WifiRules.ssid(c.SSID);
        WifiWire.Join j = new WifiWire.Join();
        j.security = WifiRules.security(c.allowedKeyManagement, c.preSharedKey, c.wepKeys);
        if (ssid == null || j.security < 0) {
            return null;
        }
        j.key = WifiRules.key(c.preSharedKey);
        if (j.key.length() > MAX_KEY) {
            return null;
        }
        j.hidden = c.hiddenSSID;
        j.shared = true;
        List<byte[]> bssids = new ArrayList<>();
        if (c.BSSID != null && !c.BSSID.equals("any")) {
            try {
                bssids.add(android.net.MacAddress.fromString(c.BSSID).toByteArray());
            } catch (IllegalArgumentException e) {
                return null;
            }
        }
        j.targets = Collections.singletonList(new WifiWire.Target(ssid, bssids));
        return j;
    }

    // --- networks an old app adds ----------------------------------------------

    /** Adds or changes one; its number, or -1. */
    int add(BrokerCodec.Caller caller, WifiConfiguration c) {
        int uid = caller.uid;
        if (c == null) {
            return -1;
        }
        synchronized (mLock) {
            Config old = mConfigs.get(c.networkId);
            if (c.networkId >= 0 && (old == null || old.uid != uid)) {
                return -1;
            }
            WifiConfiguration own = new WifiConfiguration(c);
            if (old != null) {
                // Only what is given changes, as on Android.
                own.SSID = c.SSID != null ? c.SSID : old.config.SSID;
                own.preSharedKey = c.preSharedKey != null ? c.preSharedKey
                        : old.config.preSharedKey;
                if (c.allowedKeyManagement.isEmpty()) {
                    own.allowedKeyManagement =
                            (java.util.BitSet) old.config.allowedKeyManagement.clone();
                }
            }
            if (join(own) == null) {
                return -1;
            }
            int id = c.networkId;
            if (old == null) {
                int mine = 0;
                for (Map.Entry<Integer, Config> e : mConfigs.entrySet()) {
                    if (e.getValue().uid == uid) {
                        mine++;
                        // The same network again is the same one.
                        if (own.SSID.equals(e.getValue().config.SSID)) {
                            id = e.getKey();
                        }
                    }
                }
                if (id < 0) {
                    if (mine >= MAX_PER_APP) {
                        return -1;
                    }
                    id = mNextConfig++;
                }
            }
            own.networkId = id;
            own.creatorUid = uid;
            own.status = WifiConfiguration.Status.DISABLED;
            mConfigs.put(id, new Config(uid, caller.packageName, own));
            return id;
        }
    }

    private Config config(int uid, int id) {
        synchronized (mLock) {
            Config c = mConfigs.get(id);
            return c != null && c.uid == uid ? c : null;
        }
    }

    boolean remove(int uid, int id) {
        if (config(uid, id) == null) {
            return false;
        }
        synchronized (mLock) {
            mConfigs.remove(id);
        }
        mHandler.post(() -> leave(a -> a.config == id));
        return true;
    }

    /**
     * {@code enableNetwork}: with {@code connect} the PC joins it (the user
     * is asked, so only for an app that is {@code seen}), or goes back to
     * its own for {@link #THE_PCS}.
     */
    boolean enable(BrokerCodec.Caller caller, boolean seen, int id, boolean connect) {
        if (id == THE_PCS) {
            if (connect) {
                disconnect(caller.uid);
            }
            return true;
        }
        Config c = config(caller.uid, id);
        if (c == null) {
            return false;
        }
        if (connect) {
            if (!seen) {
                return false;
            }
            WifiWire.Join j = join(c.config);
            mHandler.post(() -> {
                for (Attempt a : mAttempts) {
                    if (a.config == id) {
                        return;
                    }
                }
                Attempt a = new Attempt(caller, id, null, j);
                mAttempts.add(a);
                a.start();
            });
        }
        return true;
    }

    /** Lets go of what the app joined; false when that is nothing. */
    boolean disconnect(int uid) {
        boolean any = false;
        for (Attempt a : mAttempts) {
            any |= a.caller.uid == uid && a.config > 0;
        }
        if (any) {
            mHandler.post(() -> leave(a -> a.caller.uid == uid && a.config > 0));
        }
        return any;
    }

    /** The networks of an app, without their passwords. */
    List<WifiConfiguration> list(int uid) {
        List<WifiConfiguration> out = new ArrayList<>();
        synchronized (mLock) {
            for (Config c : mConfigs.values()) {
                if (c.uid == uid) {
                    WifiConfiguration w = new WifiConfiguration(c.config);
                    w.preSharedKey = w.preSharedKey != null ? "*" : null;
                    for (Attempt a : mAttempts) {
                        if (a.on && a.config == w.networkId) {
                            w.status = WifiConfiguration.Status.CURRENT;
                        }
                    }
                    out.add(w);
                }
            }
        }
        return out;
    }

    /** The number of the network that join {@code id} is; -1 for another. */
    int configOf(int uid, int id) {
        for (Attempt a : mAttempts) {
            if (a.id == id && a.caller.uid == uid && a.config > 0) {
                return a.config;
            }
        }
        return -1;
    }

    private void leave(java.util.function.Predicate<Attempt> which) {
        for (Attempt a : mAttempts) {
            if (which.test(a)) {
                a.leave();
            }
        }
    }

    // --- suggestions -------------------------------------------------------------

    /** {@code seen}: the user sees the app, which may ask again after a no. */
    int suggest(int uid, String packageName, boolean seen, List<WifiNetworkSuggestion> list) {
        if (list == null || list.isEmpty()) {
            return WifiManager.STATUS_NETWORK_SUGGESTIONS_SUCCESS;
        }
        for (WifiNetworkSuggestion s : list) {
            if (s == null || s.wifiConfiguration == null || s.passpointConfiguration != null
                    || join(s.wifiConfiguration) == null) {
                return WifiManager.STATUS_NETWORK_SUGGESTIONS_ERROR_ADD_INVALID;
            }
        }
        Suggestions own = mSuggestions.computeIfAbsent(packageName, p -> new Suggestions(uid));
        synchronized (own) {
            List<WifiNetworkSuggestion> now = new ArrayList<>(own.list);
            // One that is there is replaced, as from Android 11 on.
            now.removeAll(list);
            now.addAll(list);
            if (now.size() > WifiManager.NETWORK_SUGGESTIONS_MAX_PER_APP_HIGH_RAM) {
                return WifiManager.STATUS_NETWORK_SUGGESTIONS_ERROR_ADD_EXCEEDS_MAX_PER_APP;
            }
            own.list.clear();
            own.list.addAll(now);
        }
        mHandler.post(() -> {
            if (seen) {
                own.refused = false;
                mPausedUntil = 0;
            }
            joinSuggested(true);
        });
        return WifiManager.STATUS_NETWORK_SUGGESTIONS_SUCCESS;
    }

    /** Removes these, or all for an empty list. */
    int unsuggest(String packageName, List<WifiNetworkSuggestion> list) {
        Suggestions own = mSuggestions.get(packageName);
        boolean all = list == null || list.isEmpty();
        if (own == null) {
            return all ? WifiManager.STATUS_NETWORK_SUGGESTIONS_SUCCESS
                    : WifiManager.STATUS_NETWORK_SUGGESTIONS_ERROR_REMOVE_INVALID;
        }
        List<WifiNetworkSuggestion> gone;
        synchronized (own) {
            gone = new ArrayList<>(all ? own.list : list);
            if (!own.list.containsAll(gone)) {
                return WifiManager.STATUS_NETWORK_SUGGESTIONS_ERROR_REMOVE_INVALID;
            }
            own.list.removeAll(gone);
        }
        mHandler.post(() -> leave(a -> a.suggestion != null && gone.contains(a.suggestion)
                && a.caller.packageName.equals(packageName)));
        return WifiManager.STATUS_NETWORK_SUGGESTIONS_SUCCESS;
    }

    List<WifiNetworkSuggestion> suggestions(String packageName) {
        Suggestions own = mSuggestions.get(packageName);
        if (own == null) {
            return new ArrayList<>();
        }
        synchronized (own) {
            return new ArrayList<>(own.list);
        }
    }

    /**
     * Joins a suggested network in range while the PC is on none: Android
     * too leaves the user's network for no suggestion.
     */
    private void joinSuggested(boolean scan) {
        Map<String, List<WifiNetworkSuggestion>> all = new HashMap<>();
        for (Map.Entry<String, Suggestions> e : mSuggestions.entrySet()) {
            List<WifiNetworkSuggestion> l = suggestions(e.getKey());
            if (!e.getValue().refused && !l.isEmpty()) {
                all.put(e.getKey(), l);
            }
        }
        if (all.isEmpty() || !mAttempts.isEmpty() || mConnected.getAsBoolean()
                || SystemClock.elapsedRealtime() < mPausedUntil
                || mLink.state() != WifiWire.ON) {
            return;
        }
        List<WifiWire.Heard> heard = mLink.results(WifiLink.SYSTEM).heard;
        for (Map.Entry<String, List<WifiNetworkSuggestion>> e : all.entrySet()) {
            for (WifiNetworkSuggestion s : e.getValue()) {
                WifiWire.Join j = join(s.wifiConfiguration);
                if (j == null) {
                    continue;
                }
                j.onlyIdle = true;
                byte[] ssid = j.targets.get(0).ssid;
                boolean there = false;
                for (WifiWire.Heard h : heard) {
                    there |= java.util.Arrays.equals(h.ssid, ssid);
                }
                if (!there || !s.isInitialAutoJoinEnabled) {
                    continue;
                }
                Attempt a = new Attempt(new BrokerCodec.Caller(
                        mSuggestions.get(e.getKey()).uid, e.getKey()), -1, s, j);
                mAttempts.add(a);
                a.start();
                return;
            }
        }
        if (scan) {
            mLink.scan(WifiLink.SYSTEM);
        }
    }

    @Override
    public void scanned(boolean ok) {
        joinSuggested(false);
    }

    @Override
    public void changed() {
        joinSuggested(true);
    }

    /**
     * The package was removed, or its data cleared.
     *
     * @return how many networks and suggestions it had
     */
    int forget(String packageName) {
        int n = suggestions(packageName).size();
        unsuggest(packageName, null);
        mSuggestions.remove(packageName);
        synchronized (mLock) {
            int before = mConfigs.size();
            mConfigs.values().removeIf(c -> c.packageName.equals(packageName));
            n += before - mConfigs.size();
        }
        mHandler.post(() -> leave(a -> a.caller.packageName.equals(packageName)));
        return n;
    }
}
