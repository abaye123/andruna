package org.andruna.server;

import java.util.ArrayList;
import java.util.Collections;
import java.util.HashSet;
import java.util.LinkedHashMap;
import java.util.List;
import java.util.Map;
import java.util.Set;

/**
 * Which network callback hears what when the networks change, in the order
 * of Android's ConnectivityService (ADR 0188). Plain Java, so the host
 * tests run it; the service gives the requests ({@code K}) and sends what
 * {@link Sink} gets. Not thread-safe: the service uses it on one thread.
 *
 * <p>For a change of the networks ({@link #update}):
 * <ol>
 * <li>each network that is gone is lost to the callbacks on it, then its
 * legacy disconnected broadcast is due
 * ({@code disconnectAndDestroyNetwork});</li>
 * <li>requests that now have another network hear only that it is
 * available; one whose network no longer satisfies it and that has no
 * other hears that it is lost ({@code rematchAllNetworksAndRequests});</li>
 * <li>for each network, listens it no longer satisfies lose it, callbacks
 * that stay on it hear its changed capabilities and link properties, and
 * listens it newly satisfies hear that it is available;</li>
 * <li>last the legacy broadcasts: the old default network disconnected,
 * the new one connected; a VPN's own.</li>
 * </ol>
 * A callback that was just told a network is available got its state with
 * that and hears no change for it.
 */
public final class NetworkCallbacks<K> {
    /** What a request follows. */
    public enum Kind {
        /** The network the app's traffic uses, a VPN included. */
        DEFAULT,
        /** The default network below a VPN. */
        SYSTEM_DEFAULT,
        /**
         * The best network that satisfies the request, also one that is not
         * the default and that nobody else hears of.
         */
        REQUEST,
        /** Every network that satisfies the request. */
        LISTEN
    }

    public enum What { AVAILABLE, LOST, CAPABILITIES, LINK }

    /** Whether a network's capabilities satisfy a request. */
    public interface Matcher<K> {
        boolean satisfied(K request, NetworkState network);
    }

    /**
     * The networks a request's app has (ADR 0250): the PC's, or the one of
     * the adapter the user chose for it, or none.
     */
    public interface View<K> {
        List<NetworkState> of(K request, List<NetworkState> networks, List<NetworkState> others);
    }

    /** Gets what is to be sent, in order. */
    public interface Sink<K> {
        void callback(K request, What what, NetworkState network);

        /**
         * A CONNECTIVITY_ACTION broadcast is due: {@code network} connected
         * or disconnected; {@code none} when no default network is left.
         */
        void legacy(NetworkState network, boolean connected, boolean none);
    }

    private static final class Entry {
        final Kind kind;
        /** The ids of the networks the callback is on (one, but for a listen). */
        final Set<Integer> on = new HashSet<>();

        Entry(Kind kind) {
            this.kind = kind;
        }
    }

    private final Matcher<K> mMatcher;
    private final Sink<K> mSink;
    private final View<K> mView;
    private final Map<K, Entry> mEntries = new LinkedHashMap<>();
    private List<NetworkState> mNetworks = Collections.emptyList();
    /** The PC's networks that are not the default one (sysd's {@code network-others}). */
    private List<NetworkState> mOthers = Collections.emptyList();
    /** The network each request is on; read on other threads too. */
    private final Map<K, Integer> mRequested = new java.util.concurrent.ConcurrentHashMap<>();
    /** The networks whose connected broadcast was due. */
    private final Set<Integer> mLegacy = new HashSet<>();

    public NetworkCallbacks(Matcher<K> matcher, Sink<K> sink) {
        this(matcher, sink, (request, networks, others) -> networks);
    }

    public NetworkCallbacks(Matcher<K> matcher, Sink<K> sink, View<K> view) {
        mMatcher = matcher;
        mSink = sink;
        mView = view;
    }

    private List<NetworkState> view(K request) {
        return mView.of(request, mNetworks, mOthers);
    }

    /** Whether a listen hears of {@code n}. */
    private boolean listens(K request, NetworkState n) {
        return byId(view(request), n.id) != null && mMatcher.satisfied(request, n);
    }

    /** The default network below a VPN, or the VPN when that is not known; null for none. */
    public static NetworkState systemDefault(List<NetworkState> networks) {
        for (NetworkState n : networks) {
            if (!n.isVpn()) {
                return n;
            }
        }
        return networks.isEmpty() ? null : networks.get(0);
    }

    /**
     * The networks of an app the user tied to network {@code id}: that one,
     * or none when it is gone.
     */
    public static List<NetworkState> only(int id, List<NetworkState> networks,
            List<NetworkState> others) {
        NetworkState n = byId(union(networks, others), id);
        return n != null ? Collections.singletonList(n) : Collections.emptyList();
    }

    /** Adds a request; its callback hears at once of a network it has. */
    public void add(K request, Kind kind) {
        Entry e = new Entry(kind);
        mEntries.put(request, e);
        if (kind == Kind.LISTEN) {
            for (NetworkState n : view(request)) {
                if (mMatcher.satisfied(request, n)) {
                    e.on.add(n.id);
                    mSink.callback(request, What.AVAILABLE, n);
                }
            }
            return;
        }
        NetworkState n = best(request, kind);
        requestedNow(request, e, n);
        if (n != null) {
            e.on.add(n.id);
            mSink.callback(request, What.AVAILABLE, n);
        }
    }

    /** Removes a request; false when there is none. */
    public boolean remove(K request) {
        mRequested.remove(request);
        return mEntries.remove(request) != null;
    }

    /** Whether the request has a network now. */
    public boolean satisfied(K request) {
        Entry e = mEntries.get(request);
        return e != null && !e.on.isEmpty();
    }

    public int size() {
        return mEntries.size();
    }

    private NetworkState best(K request, Kind kind) {
        List<NetworkState> view = view(request);
        switch (kind) {
            case DEFAULT:
                return view.isEmpty() ? null : view.get(0);
            case SYSTEM_DEFAULT:
                return systemDefault(view);
            default:
                for (NetworkState n : view) {
                    if (mMatcher.satisfied(request, n)) {
                        return n;
                    }
                }
                // An app the user tied to an adapter gets no other.
                if (view == mNetworks) {
                    for (NetworkState n : mOthers) {
                        if (mMatcher.satisfied(request, n)) {
                            return n;
                        }
                    }
                }
                return null;
        }
    }

    /**
     * The ids of the networks these requests of kind {@link Kind#REQUEST}
     * are on. Safe on any thread.
     */
    public Set<Integer> requested(java.util.function.Predicate<K> of) {
        Set<Integer> out = new HashSet<>();
        for (Map.Entry<K, Integer> e : mRequested.entrySet()) {
            if (of.test(e.getKey())) {
                out.add(e.getValue());
            }
        }
        return out;
    }

    /** Notes which network a request of kind {@link Kind#REQUEST} is on; null for none. */
    private void requestedNow(K request, Entry e, NetworkState n) {
        if (e.kind != Kind.REQUEST) {
            return;
        }
        if (n != null) {
            mRequested.put(request, n.id);
        } else {
            mRequested.remove(request);
        }
    }

    private static List<NetworkState> union(List<NetworkState> a, List<NetworkState> b) {
        List<NetworkState> out = new ArrayList<>(a);
        for (NetworkState n : b) {
            if (byId(a, n.id) == null) {
                out.add(n);
            }
        }
        return out;
    }

    private static NetworkState byId(List<NetworkState> networks, int id) {
        for (NetworkState n : networks) {
            if (n.id == id) {
                return n;
            }
        }
        return null;
    }

    /** The networks are {@code now}, the default one first. */
    public void update(List<NetworkState> now) {
        update(now, mOthers);
    }

    /** As {@link #update(List)}, with the PC's other networks. */
    public void update(List<NetworkState> now, List<NetworkState> others) {
        final List<NetworkState> before = mNetworks;
        final List<NetworkState> allBefore = union(before, mOthers);
        final List<NetworkState> all = union(now, others);
        final NetworkState oldDefault = systemDefault(before);
        final NetworkState newDefault = systemDefault(now);
        mNetworks = now;
        mOthers = others;
        for (NetworkState gone : allBefore) {
            if (byId(now, gone.id) != null) {
                continue;
            }
            // One that is no longer the default may still be there.
            boolean there = byId(others, gone.id) != null;
            for (Map.Entry<K, Entry> e : entries()) {
                if (there && (e.getValue().kind != Kind.LISTEN
                        || listens(e.getKey(), gone))) {
                    continue;
                }
                if (e.getValue().on.remove(gone.id)) {
                    mSink.callback(e.getKey(), What.LOST, gone);
                }
            }
            // A default network that is still there is replaced, below.
            if ((!there || gone != oldDefault) && mLegacy.remove(gone.id)) {
                mSink.legacy(gone, false, gone == oldDefault);
            }
        }
        // Callbacks told of a network now; the state came with that.
        Set<K> fresh = new HashSet<>();
        for (Map.Entry<K, Entry> e : entries()) {
            Entry entry = e.getValue();
            if (entry.kind == Kind.LISTEN) {
                continue;
            }
            NetworkState n = best(e.getKey(), entry.kind);
            requestedNow(e.getKey(), entry, n);
            if (n != null && !entry.on.contains(n.id)) {
                entry.on.clear();
                entry.on.add(n.id);
                fresh.add(e.getKey());
                mSink.callback(e.getKey(), What.AVAILABLE, n);
            } else if (n == null && !entry.on.isEmpty()) {
                NetworkState old = byId(all, entry.on.iterator().next());
                entry.on.clear();
                mSink.callback(e.getKey(), What.LOST, old);
            }
        }
        for (NetworkState n : all) {
            NetworkState was = byId(allBefore, n.id);
            for (Map.Entry<K, Entry> e : entries()) {
                if (e.getValue().kind == Kind.LISTEN && e.getValue().on.contains(n.id)
                        && !listens(e.getKey(), n)) {
                    e.getValue().on.remove(n.id);
                    mSink.callback(e.getKey(), What.LOST, n);
                }
            }
            if (was != null && !was.sameCapabilities(n)) {
                changed(n, What.CAPABILITIES, fresh);
            }
            if (was != null && !was.sameLink(n)) {
                changed(n, What.LINK, fresh);
            }
            for (Map.Entry<K, Entry> e : entries()) {
                if (e.getValue().kind == Kind.LISTEN && !e.getValue().on.contains(n.id)
                        && listens(e.getKey(), n)) {
                    e.getValue().on.add(n.id);
                    mSink.callback(e.getKey(), What.AVAILABLE, n);
                }
            }
        }
        if (oldDefault != null && newDefault != oldDefault
                && (newDefault == null || newDefault.id != oldDefault.id)
                && mLegacy.remove(oldDefault.id)) {
            mSink.legacy(oldDefault, false, false);
        }
        if (newDefault != null && mLegacy.add(newDefault.id)) {
            mSink.legacy(newDefault, true, false);
        }
        for (NetworkState n : now) {
            if (n.isVpn() && mLegacy.add(n.id)) {
                mSink.legacy(n, true, false);
            }
        }
    }

    /** A link property all networks share (the proxy) changed for some requests. */
    public void linkChanged(java.util.function.Predicate<K> of) {
        Set<K> not = new HashSet<>();
        for (Map.Entry<K, Entry> e : entries()) {
            if (!of.test(e.getKey())) {
                not.add(e.getKey());
            }
        }
        for (NetworkState n : union(mNetworks, mOthers)) {
            changed(n, What.LINK, not);
        }
    }

    private void changed(NetworkState n, What what, Set<K> fresh) {
        for (Map.Entry<K, Entry> e : entries()) {
            if (e.getValue().on.contains(n.id) && !fresh.contains(e.getKey())) {
                mSink.callback(e.getKey(), what, n);
            }
        }
    }

    /** A copy: a sink that finds the app dead may remove its requests. */
    private List<Map.Entry<K, Entry>> entries() {
        return new ArrayList<>(mEntries.entrySet());
    }
}
