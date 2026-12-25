package org.andruna.server;

import android.Manifest;
import android.content.pm.PackageManager;
import android.net.Network;
import android.net.nsd.AdvertisingRequest;
import android.net.nsd.DiscoveryRequest;
import android.net.nsd.INsdManager;
import android.net.nsd.INsdManagerCallback;
import android.net.nsd.INsdServiceConnector;
import android.net.nsd.NsdManager;
import android.net.nsd.NsdServiceInfo;
import android.os.Binder;
import android.os.IBinder;
import android.os.Parcel;
import android.os.RemoteException;
import android.os.ResultReceiver;
import android.util.Slog;

import org.andruna.server.gen.UnsupportedINsdManager;
import org.andruna.server.gen.UnsupportedINsdServiceConnector;

import java.io.IOException;
import java.net.Inet6Address;
import java.net.InetAddress;
import java.net.UnknownHostException;
import java.util.ArrayList;
import java.util.HashMap;
import java.util.List;
import java.util.Map;
import java.util.concurrent.ExecutorService;
import java.util.concurrent.Executors;
import java.util.concurrent.atomic.AtomicInteger;

/**
 * Network service discovery, {@code servicediscovery} (ADR 0212): the
 * service behind {@link NsdManager}. Every browse, resolve and
 * registration is done by sysd on Windows' DNS-SD API (andruna-nsd), so
 * the PC's own mDNS responder asks and answers for every app.
 *
 * <p>As Android's NsdService: {@code connect} needs {@code INTERNET}
 * (Andruna's local network access follows it, ADR 0100); each app
 * connection has at most 10 requests running ({@code FAILURE_MAX_LIMIT});
 * found and lost services carry the type with a dot at the end and
 * resolved ones with a dot at the start, as Android has always reported
 * them; a connection's requests end when the app's process ends.
 *
 * <p>Not done (ADR 0212): advertising subtypes, custom hosts, public keys
 * or attribute values that are not UTF-8 text (Windows' API cannot; such a
 * registration fails with {@code FAILURE_INTERNAL_ERROR}); offload
 * engines (system apps only on Android; Android's unsupported path).
 */
public final class NsdService extends UnsupportedINsdManager {
    private static final String TAG = "AndrunaNsd";
    public static final String NAME = "servicediscovery";
    /** Android's NsdService.ClientInfo.MAX_LIMIT. */
    static final int MAX_LIMIT = 10;
    private static final long CALL_TIMEOUT_MS = 40_000;

    private final Control mControl;
    private final ConnectivityService mConnectivity;
    private final Coverage mCoverage;
    private final ExecutorService mWork = Executors.newCachedThreadPool(r -> {
        Thread t = new Thread(r, "andruna-nsd");
        t.setDaemon(true);
        return t;
    });
    private final AtomicInteger mNextId = new AtomicInteger(1);
    private final Object mLock = new Object();
    /** Running browses by sysd id. */
    private final Map<Integer, Browse> mBrowses = new HashMap<>();
    private Broker mNoticeSource;

    public NsdService(Control control, ConnectivityService connectivity) {
        mControl = control;
        mConnectivity = connectivity;
        mCoverage = new Coverage(NAME, getClass(), INsdManager.Stub.class);
    }

    public Coverage coverage() {
        return mCoverage;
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
    public INsdServiceConnector connect(INsdManagerCallback cb, boolean useJavaBackend,
            String packageName) {
        int uid = Binder.getCallingUid();
        if (Permissions.check(Manifest.permission.INTERNET, uid)
                != PackageManager.PERMISSION_GRANTED) {
            throw new SecurityException("NsdService: uid " + uid
                    + " does not have android.permission.INTERNET.");
        }
        if (cb == null) {
            throw new IllegalArgumentException("Unknown client callback from uid=" + uid);
        }
        BrokerCodec.Caller caller = Broker.caller(mControl, packageName);
        Connector c = new Connector(caller, cb);
        try {
            cb.asBinder().linkToDeath(c, 0);
        } catch (RemoteException e) {
            c.binderDied();
        }
        return c;
    }

    // --- sysd -------------------------------------------------------------------

    private Broker broker() {
        Broker b = Broker.get(Broker.CALL_TIMEOUT_MS);
        if (b != null) {
            synchronized (mLock) {
                if (mNoticeSource != b) {
                    mNoticeSource = b;
                    b.addNoticeListener(this::onNotice);
                }
            }
        }
        return b;
    }

    /** One request to sysd; a response with status -EIO when it cannot be asked. */
    private NsdWire.Response ask(BrokerCodec.Caller caller, int op, byte[] request) {
        NsdWire.Response failed = new NsdWire.Response();
        failed.status = -NsdWire.EIO;
        Broker b = broker();
        if (b == null) {
            return failed;
        }
        BrokerCodec.Message call = BrokerCodec.call(BrokerCodec.NSD, caller);
        call.data = request;
        try {
            BrokerCodec.Message reply = b.call(call, CALL_TIMEOUT_MS);
            if (reply.kind != BrokerCodec.NSD_REPLY) {
                return failed;
            }
            return NsdWire.decodeResponse(op, reply.data);
        } catch (IOException | RuntimeException | NsdWire.MalformedException e) {
            Slog.w(TAG, "NSD request " + op + " failed: " + e.getMessage());
            return failed;
        }
    }

    private void onNotice(BrokerCodec.Message m) {
        if (m.kind != BrokerCodec.NSD_EVENT) {
            return;
        }
        NsdWire.Event e;
        try {
            e = NsdWire.decodeEvent(m.data);
        } catch (NsdWire.MalformedException ex) {
            Slog.w(TAG, "bad NSD event");
            return;
        }
        Browse b;
        synchronized (mLock) {
            b = mBrowses.get(e.id);
        }
        if (b != null) {
            b.onEvent(e);
        }
    }

    /** The network that {@code caller} uses; it is not always the one that calls now. */
    private Network network(BrokerCodec.Caller caller) {
        long token = Binder.clearCallingIdentity();
        try {
            return mConnectivity == null ? null
                    : mConnectivity.getActiveNetworkForUid(caller.uid, false);
        } finally {
            Binder.restoreCallingIdentity(token);
        }
    }

    /** A service found or lost by a browse, as Android reports it. */
    private NsdServiceInfo found(BrokerCodec.Caller caller, NsdWire.Event e) {
        // "For consistency with historical behavior, discovered service
        // types have a dot at the end" (Android's NsdService).
        NsdServiceInfo s = new NsdServiceInfo(e.name, e.serviceType + ".");
        s.setNetwork(network(caller));
        if (e.iface > 0) {
            s.setInterfaceIndex(e.iface);
        }
        return s;
    }

    /** A resolved service; {@code type} as the request reports it. */
    private NsdServiceInfo resolved(BrokerCodec.Caller caller, NsdWire.Info i, String type) {
        NsdServiceInfo s = new NsdServiceInfo(i.name, type);
        s.setPort(i.port);
        List<InetAddress> addresses = new ArrayList<>();
        for (NsdWire.Address a : i.addresses) {
            try {
                addresses.add(a.bytes.length == 16 && a.scope != 0
                        ? Inet6Address.getByAddress(null, a.bytes, a.scope)
                        : InetAddress.getByAddress(a.bytes));
            } catch (UnknownHostException e) {
                // A length the wire refuses already.
            }
        }
        if (!addresses.isEmpty()) {
            s.setHost(addresses.get(0));
            s.setHostAddresses(addresses);
        }
        for (NsdWire.Attribute a : i.attributes) {
            try {
                s.setAttribute(a.key, a.value);
            } catch (IllegalArgumentException e) {
                Slog.w(TAG, "attribute " + a.key + " of a service left out: "
                        + e.getMessage());
            }
        }
        s.setNetwork(network(caller));
        if (i.iface > 0) {
            s.setInterfaceIndex(i.iface);
        }
        return s;
    }

    /** NsdManager's failure for a status of sysd. */
    private static int failure(int status) {
        return status == -NsdWire.EPERM ? NsdManager.FAILURE_PERMISSION_DENIED
                : NsdManager.FAILURE_INTERNAL_ERROR;
    }

    /** The type without a subtype or dots around it, as sysd reports it back. */
    static String baseType(String type) {
        String t = type == null ? "" : type.trim();
        int comma = t.indexOf(',');
        if (comma >= 0) {
            t = t.substring(0, comma);
        }
        if (t.endsWith(".")) {
            t = t.substring(0, t.length() - 1);
        }
        if (t.startsWith(".")) {
            t = t.substring(1);
        }
        if (t.toLowerCase(java.util.Locale.ROOT).endsWith(".local")) {
            t = t.substring(0, t.length() - ".local".length());
        }
        int sub = t.indexOf("._sub.");
        if (sub >= 0) {
            t = t.substring(sub + "._sub.".length());
        }
        return t;
    }

    /** A browse of sysd, for a discovery or a service info callback. */
    private abstract class Browse {
        final int sysdId = mNextId.getAndIncrement();
        final Connector owner;

        Browse(Connector owner) {
            this.owner = owner;
        }

        /** Starts it; the status. */
        int start(String type) {
            synchronized (mLock) {
                mBrowses.put(sysdId, this);
            }
            NsdWire.Response r = ask(owner.caller, NsdWire.OP_BROWSE,
                    NsdWire.browse(sysdId, type, 0));
            if (r.status != 0) {
                synchronized (mLock) {
                    mBrowses.remove(sysdId);
                }
            }
            return r.status;
        }

        void stop() {
            boolean had;
            synchronized (mLock) {
                had = mBrowses.remove(sysdId) != null;
            }
            if (had) {
                ask(owner.caller, NsdWire.OP_STOP_BROWSE, NsdWire.stopBrowse(sysdId));
            }
        }

        abstract void onEvent(NsdWire.Event e);
    }

    /** One app's connection (Android's ClientInfo). */
    private final class Connector extends UnsupportedINsdServiceConnector
            implements IBinder.DeathRecipient {
        final BrokerCodec.Caller caller;
        final INsdManagerCallback cb;
        final Coverage coverage;
        /** Running requests by the app's listener key. */
        final Map<Integer, Object> requests = new HashMap<>();
        boolean dead;

        Connector(BrokerCodec.Caller caller, INsdManagerCallback cb) {
            this.caller = caller;
            this.cb = cb;
            this.coverage = new Coverage(NAME, getClass(), INsdServiceConnector.Stub.class);
        }

        @Override
        public boolean onTransact(int code, Parcel data, Parcel reply, int flags)
                throws RemoteException {
            if (coverage.unsupported(code)) {
                return false;
            }
            return super.onTransact(code, data, reply, flags);
        }

        @Override
        public void binderDied() {
            List<Object> all;
            synchronized (mLock) {
                dead = true;
                all = new ArrayList<>(requests.values());
                requests.clear();
            }
            for (Object o : all) {
                end(o);
            }
        }

        /** Stops what {@code o} runs in sysd. */
        private void end(Object o) {
            if (o instanceof Browse b) {
                b.stop();
            } else if (o instanceof Resolve r) {
                r.stop();
            } else if (o instanceof Registration g) {
                mWork.execute(() -> ask(caller, NsdWire.OP_UNREGISTER,
                        NsdWire.unregister(g.sysdId)));
            }
        }

        /** Adds a request; false (and the failure told) at the limit. */
        private boolean add(int key, Object o) {
            synchronized (mLock) {
                if (dead) {
                    return false;
                }
                if (requests.size() < MAX_LIMIT && !requests.containsKey(key)) {
                    requests.put(key, o);
                    return true;
                }
            }
            return false;
        }

        private Object take(int key) {
            synchronized (mLock) {
                return requests.remove(key);
            }
        }

        private boolean running(int key, Object o) {
            synchronized (mLock) {
                return requests.get(key) == o;
            }
        }

        private void call(RemoteCall c) {
            try {
                c.run();
            } catch (RemoteException e) {
                // The app is gone; binderDied cleans up.
            }
        }

        // --- discovery ------------------------------------------------------------

        @Override
        public void discoverServices(int key, DiscoveryRequest request) {
            String type = request.getServiceType();
            if (request.getSubtype() != null && !request.getSubtype().isEmpty()) {
                type = type + "," + request.getSubtype();
            }
            final String asked = type;
            Browse b = new Browse(this) {
                @Override
                void onEvent(NsdWire.Event e) {
                    if (!running(key, this)) {
                        return;
                    }
                    NsdServiceInfo s = found(caller, e);
                    call(() -> {
                        if (e.kind == NsdWire.EV_FOUND) {
                            cb.onServiceFound(key, s);
                        } else {
                            cb.onServiceLost(key, s);
                        }
                    });
                }
            };
            if (!add(key, b)) {
                call(() -> cb.onDiscoverServicesFailed(key, NsdManager.FAILURE_MAX_LIMIT));
                return;
            }
            int status = b.start(asked);
            if (status != 0) {
                take(key);
                Slog.i(TAG, caller.packageName + ": discovery of " + asked + " failed: " + status);
                call(() -> cb.onDiscoverServicesFailed(key, failure(status)));
                return;
            }
            Slog.i(TAG, caller.packageName + ": discovering " + asked);
            call(() -> cb.onDiscoverServicesStarted(key, request));
        }

        @Override
        public void stopDiscovery(int key) {
            Object o = take(key);
            if (!(o instanceof Browse b)) {
                if (o != null) {
                    synchronized (mLock) {
                        requests.put(key, o);
                    }
                }
                call(() -> cb.onStopDiscoveryFailed(key,
                        NsdManager.FAILURE_OPERATION_NOT_RUNNING));
                return;
            }
            b.stop();
            call(() -> cb.onStopDiscoverySucceeded(key));
        }

        // --- resolution -----------------------------------------------------------

        @Override
        public void resolveService(int key, NsdServiceInfo info) {
            Resolve r = new Resolve(this);
            if (!add(key, r)) {
                call(() -> cb.onResolveServiceFailed(key, NsdManager.FAILURE_MAX_LIMIT));
                return;
            }
            String type = baseType(info.getServiceType());
            mWork.execute(() -> {
                NsdWire.Response resp = r.run(info.getServiceName(), info.getServiceType(),
                        info.getInterfaceIndex());
                if (take(key) != r) {
                    // Stopped: stopResolution answered.
                    return;
                }
                if (resp.status == 0 && resp.info != null) {
                    // "For consistency with historical behavior, resolved
                    // service types have a dot at the beginning."
                    NsdServiceInfo s = resolved(caller, resp.info, "." + type);
                    call(() -> cb.onResolveServiceSucceeded(key, s));
                } else {
                    call(() -> cb.onResolveServiceFailed(key,
                            resp.status == -NsdWire.EINVAL ? NsdManager.FAILURE_BAD_PARAMETERS
                                    : failure(resp.status)));
                }
            });
        }

        @Override
        public void stopResolution(int key) {
            Object o = take(key);
            if (!(o instanceof Resolve r)) {
                if (o != null) {
                    synchronized (mLock) {
                        requests.put(key, o);
                    }
                }
                call(() -> cb.onStopResolutionFailed(key,
                        NsdManager.FAILURE_OPERATION_NOT_RUNNING));
                return;
            }
            r.stop();
            call(() -> cb.onStopResolutionSucceeded(key));
        }

        // --- service info callbacks -------------------------------------------------

        @Override
        public void registerServiceInfoCallback(int key, NsdServiceInfo info) {
            watch(key, info.getServiceName(), info.getServiceType());
        }

        @Override
        public void registerServiceInfoCallbackWithRequest(int key, DiscoveryRequest request) {
            android.os.PatternMatcher filter = null;
            try {
                filter = request.getServiceNameFilter();
            } catch (RuntimeException e) {
                // Not set.
            }
            String name = filter != null ? filter.getPath() : null;
            if (name == null) {
                call(() -> cb.onServiceInfoCallbackRegistrationFailed(key,
                        NsdManager.FAILURE_BAD_PARAMETERS));
                return;
            }
            watch(key, name, request.getServiceType());
        }

        /** Follows instance {@code name}: resolved when found, lost when lost. */
        private void watch(int key, String name, String type) {
            String base = baseType(type);
            Browse b = new Browse(this) {
                @Override
                void onEvent(NsdWire.Event e) {
                    if (!running(key, this) || !e.name.equalsIgnoreCase(name)) {
                        return;
                    }
                    if (e.kind == NsdWire.EV_LOST) {
                        NsdServiceInfo s = new NsdServiceInfo(name, base);
                        s.setNetwork(network(caller));
                        call(() -> cb.onServiceUpdatedLost(key, s));
                        return;
                    }
                    mWork.execute(() -> {
                        Resolve r = new Resolve(Connector.this);
                        NsdWire.Response resp = r.run(name, base, e.iface);
                        if (resp.status == 0 && resp.info != null && running(key, this)) {
                            NsdServiceInfo s = resolved(caller, resp.info, base);
                            call(() -> cb.onServiceUpdated(key, s));
                        }
                    });
                }
            };
            if (name == null || name.isEmpty() || !add(key, b)) {
                call(() -> cb.onServiceInfoCallbackRegistrationFailed(key,
                        name == null || name.isEmpty() ? NsdManager.FAILURE_BAD_PARAMETERS
                                : NsdManager.FAILURE_MAX_LIMIT));
                return;
            }
            call(() -> cb.onServiceInfoCallbackRegistered(key));
            int status = b.start(base);
            if (status != 0) {
                take(key);
                call(() -> cb.onServiceInfoCallbackRegistrationFailed(key,
                        status == -NsdWire.EINVAL ? NsdManager.FAILURE_BAD_PARAMETERS
                                : failure(status)));
            }
        }

        @Override
        public void unregisterServiceInfoCallback(int key) {
            Object o = take(key);
            if (o instanceof Browse b) {
                b.stop();
            }
            call(() -> cb.onServiceInfoCallbackUnregistered(key));
        }

        // --- registration ---------------------------------------------------------

        @Override
        public void registerService(int key, AdvertisingRequest request) {
            NsdServiceInfo info = request.getServiceInfo();
            Registration g = new Registration();
            if (!add(key, g)) {
                call(() -> cb.onRegisterServiceFailed(key, NsdManager.FAILURE_MAX_LIMIT));
                return;
            }
            // What Windows' API cannot advertise: subtypes, a host of the
            // app's own, a public key (ADR 0212).
            boolean unsupported = !info.getSubtypes().isEmpty() || info.getHostname() != null
                    || !info.getHostAddresses().isEmpty() || info.getPublicKey() != null;
            List<NsdWire.Attribute> attributes = new ArrayList<>();
            for (Map.Entry<String, byte[]> a : info.getAttributes().entrySet()) {
                attributes.add(new NsdWire.Attribute(a.getKey(), a.getValue()));
            }
            mWork.execute(() -> {
                NsdWire.Response r;
                if (unsupported) {
                    r = new NsdWire.Response();
                    r.status = -NsdWire.EINVAL;
                } else {
                    r = ask(caller, NsdWire.OP_REGISTER, NsdWire.register(g.sysdId,
                            info.getServiceName(), info.getServiceType(), info.getPort(),
                            attributes));
                }
                if (!running(key, g)) {
                    // Unregistered meanwhile.
                    if (r.status == 0) {
                        ask(caller, NsdWire.OP_UNREGISTER, NsdWire.unregister(g.sysdId));
                    }
                    return;
                }
                if (r.status != 0) {
                    take(key);
                    Slog.i(TAG, caller.packageName + ": registration of "
                            + info.getServiceType() + " failed: " + r.status);
                    call(() -> cb.onRegisterServiceFailed(key, failure(r.status)));
                    return;
                }
                NsdServiceInfo s = new NsdServiceInfo(info);
                s.setServiceName(r.name);
                // Not the name: it is often the user's or the PC's.
                Slog.i(TAG, caller.packageName + ": registered a " + info.getServiceType());
                call(() -> cb.onRegisterServiceSucceeded(key, s));
            });
        }

        @Override
        public void unregisterService(int key) {
            Object o = take(key);
            if (!(o instanceof Registration g)) {
                if (o != null) {
                    synchronized (mLock) {
                        requests.put(key, o);
                    }
                }
                call(() -> cb.onUnregisterServiceFailed(key,
                        NsdManager.FAILURE_OPERATION_NOT_RUNNING));
                return;
            }
            mWork.execute(() -> {
                NsdWire.Response r = ask(caller, NsdWire.OP_UNREGISTER,
                        NsdWire.unregister(g.sysdId));
                // A registration still being made is withdrawn when it is
                // done (registerService), so ENOENT is success too.
                if (r.status == 0 || r.status == -NsdWire.ENOENT) {
                    call(() -> cb.onUnregisterServiceSucceeded(key));
                } else {
                    call(() -> cb.onUnregisterServiceFailed(key,
                            NsdManager.FAILURE_INTERNAL_ERROR));
                }
            });
        }

        // --- the rest -------------------------------------------------------------

        @Override
        public void startDaemon() {
            // No daemon: Windows' responder runs anyway.
        }

        @Override
        public void checkPermissionForService(String serviceName, String serviceType,
                ResultReceiver resultReceiver) {
            // The local network follows INTERNET (ADR 0100), which connect
            // checked: every service may be used.
            resultReceiver.send(NsdManager.SERVICE_PERMISSION_GRANTED, null);
        }
    }

    /** A resolve of sysd. */
    private final class Resolve {
        final int sysdId = mNextId.getAndIncrement();
        final Connector owner;
        volatile boolean stopped;

        Resolve(Connector owner) {
            this.owner = owner;
        }

        NsdWire.Response run(String name, String type, int iface) {
            NsdWire.Response r = ask(owner.caller, NsdWire.OP_RESOLVE,
                    NsdWire.resolve(sysdId, name != null ? name : "",
                            type != null ? type : "", Math.max(iface, 0)));
            return r;
        }

        void stop() {
            stopped = true;
            mWork.execute(() -> ask(owner.caller, NsdWire.OP_STOP_RESOLVE,
                    NsdWire.stopResolve(sysdId)));
        }
    }

    /** A registration of sysd. */
    private final class Registration {
        final int sysdId = mNextId.getAndIncrement();
    }

    private interface RemoteCall {
        void run() throws RemoteException;
    }
}
