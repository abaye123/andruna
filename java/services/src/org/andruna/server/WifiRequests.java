package org.andruna.server;

import android.net.MacAddress;
import android.net.wifi.ScanResult;
import android.net.wifi.WifiConfiguration;
import android.net.wifi.WifiNetworkSpecifier;
import android.os.Handler;
import android.os.PatternMatcher;
import android.util.Slog;

import java.nio.charset.StandardCharsets;
import java.util.ArrayList;
import java.util.Collections;
import java.util.HashSet;
import java.util.List;
import java.util.Set;

/**
 * requestNetwork with a {@link WifiNetworkSpecifier} (ADR 0267): an app asks
 * for a device's own access point. As Android's WifiNetworkFactory: the
 * networks around are searched for a match, the user is asked, and the
 * network is only the app's, without the internet. Used on
 * {@link WifiLink#handler}'s thread; {@link #networkOf} on any.
 */
final class WifiRequests implements WifiLink.Listener {
    private static final String TAG = "AndrunaWifi";
    /** Searches before the app hears that there is no such network. */
    private static final int SEARCHES = 6;
    private static final long SEARCH_MS = 10_000;
    /** For the network to give an address after it is joined. */
    private static final long ADDRESS_MS = 30_000;

    /** Told on the handler's thread; nothing after lost or unavailable. */
    interface Sink {
        void available(NetworkState n);

        void changed(NetworkState before, NetworkState now);

        void lost(NetworkState n);

        void unavailable();
    }

    final class Request implements WifiLink.Joiner {
        final BrokerCodec.Caller caller;
        final WifiNetworkSpecifier specifier;
        final Sink sink;
        private int mSearches;
        private int mJoin;
        private boolean mOver;
        private NetworkState mNetwork;
        private final Runnable mSearch = this::search;
        private final Runnable mNoAddress = this::noAddress;

        Request(BrokerCodec.Caller caller, WifiNetworkSpecifier specifier, Sink sink) {
            this.caller = caller;
            this.specifier = specifier;
            this.sink = sink;
        }

        private void search() {
            if (mOver || mJoin != 0) {
                return;
            }
            try {
                searchOnce();
            } catch (RuntimeException e) {
                // The specifier is the app's: it may be incomplete.
                Slog.w(TAG, "bad request for a network", e);
                fail();
            }
        }

        private void searchOnce() {
            WifiWire.Response r = mLink.results(caller);
            if (r.status == -WifiWire.ENODEV || r.status == -WifiWire.ENETDOWN) {
                // No Wi-Fi, or it is off.
                fail();
                return;
            }
            WifiWire.Join j = new WifiWire.Join();
            WifiConfiguration c = specifier.wifiConfiguration;
            j.security = WifiRules.security(c.allowedKeyManagement, c.preSharedKey, c.wepKeys);
            if (j.security < 0) {
                fail();
                return;
            }
            j.key = WifiRules.key(c.preSharedKey);
            // What was heard before the first scan may be long gone.
            if (r.status == 0 && mSearches > 0) {
                j.targets = matches(specifier, r.heard);
            }
            PatternMatcher name = specifier.ssidPatternMatcher;
            boolean exact = name.getType() == PatternMatcher.PATTERN_LITERAL;
            if (r.status == -WifiWire.EACCES
                    || (j.targets.isEmpty() && c.hiddenSSID && exact && mSearches > 1)) {
                // Without Windows' consent sysd answers it, and tells the
                // user what is missing.
                byte[] ssid = name.getPath().getBytes(StandardCharsets.UTF_8);
                j.hidden = r.status == 0;
                j.targets = Collections.singletonList(
                        new WifiWire.Target(ssid, new ArrayList<>()));
            }
            if (!j.targets.isEmpty()) {
                mHandler.removeCallbacks(mSearch);
                mJoin = mLink.join(caller, j, this);
                return;
            }
            if (mSearches++ >= SEARCHES || r.status == -WifiWire.EINVAL) {
                fail();
                return;
            }
            mLink.scan(WifiLink.SYSTEM);
            // The end of the scan comes first, as a rule.
            mHandler.removeCallbacks(mSearch);
            mHandler.postDelayed(mSearch, SEARCH_MS);
        }

        @Override
        public void joined() {
            if (!mOver && mNetwork == null) {
                mHandler.postDelayed(mNoAddress, ADDRESS_MS);
            }
        }

        private void noAddress() {
            if (!mOver && mNetwork == null) {
                fail();
            }
        }

        @Override
        public void ended(int reason) {
            if (mOver) {
                return;
            }
            NetworkState n = mNetwork;
            end();
            if (n != null) {
                sink.lost(n);
            } else {
                sink.unavailable();
            }
        }

        private void fail() {
            boolean was = mOver;
            end();
            if (!was) {
                sink.unavailable();
            }
        }

        /** Ends it and lets the network go. */
        private void end() {
            if (mOver) {
                return;
            }
            mOver = true;
            mNetwork = null;
            mRequests.remove(this);
            mHandler.removeCallbacks(mSearch);
            mHandler.removeCallbacks(mNoAddress);
            if (mJoin != 0) {
                if (mShown != null && mShown.join == mJoin) {
                    mShown = null;
                }
                mLink.leave(mJoin);
            }
        }

        private void network(NetworkState n) {
            NetworkState before = mNetwork;
            mNetwork = n;
            mShown = new Shown(mJoin, caller.packageName, n);
            mHandler.removeCallbacks(mNoAddress);
            if (before == null) {
                sink.available(n);
            } else {
                sink.changed(before, n);
            }
        }
    }

    /** The network an app has now. */
    private static final class Shown {
        final int join;
        final String packageName;
        final NetworkState network;

        Shown(int join, String packageName, NetworkState network) {
            this.join = join;
            this.packageName = packageName;
            this.network = network;
        }
    }

    private final WifiLink mLink;
    private final Handler mHandler;
    private final Set<Request> mRequests = new HashSet<>();
    private volatile Shown mShown;

    WifiRequests(WifiLink link) {
        mLink = link;
        mHandler = link.handler();
        link.addListener(this);
    }

    Request start(BrokerCodec.Caller caller, WifiNetworkSpecifier specifier, Sink sink) {
        Request r = new Request(caller, specifier, sink);
        mHandler.post(() -> {
            if (!r.mOver) {
                mRequests.add(r);
                r.search();
            }
        });
        return r;
    }

    /** The app let go; its sink hears nothing more. */
    void release(Request r) {
        mHandler.post(r::end);
    }

    /** The network joined for {@code packageName}; null for none. */
    NetworkState networkOf(String packageName) {
        Shown s = mShown;
        return s != null && s.packageName.equals(packageName) ? s.network : null;
    }

    /** sysd's {@code network-app} line; {@code n} null for none. */
    void onNetwork(int join, NetworkState n) {
        mHandler.post(() -> {
            for (Request r : new ArrayList<>(mRequests)) {
                if (n != null && r.mJoin == join && !r.mOver) {
                    r.network(n);
                }
            }
            // One that is gone is told by the join's end.
        });
    }

    @Override
    public void scanned(boolean ok) {
        for (Request r : new ArrayList<>(mRequests)) {
            r.search();
        }
    }

    @Override
    public void changed() {}

    private static List<WifiWire.Target> matches(WifiNetworkSpecifier s,
            List<WifiWire.Heard> heard) {
        MacAddress base = s.bssidPatternMatcher.first;
        MacAddress mask = s.bssidPatternMatcher.second;
        boolean anyAccess = mask.equals(MacAddress.ALL_ZEROS_ADDRESS)
                && s.getBand() == ScanResult.UNSPECIFIED;
        return WifiRules.matches(heard, s.ssidPatternMatcher::match, anyAccess ? null
                : h -> MacAddress.fromBytes(h.bssid).matches(base, mask)
                        && (s.getBand() == ScanResult.UNSPECIFIED
                                || ScanResult.toBand(h.frequency) == s.getBand()));
    }
}
