package org.andruna.server;

import android.Manifest;
import android.app.ActivityManager;
import android.app.PendingIntent;
import android.content.Intent;
import android.content.pm.PackageManager;
import android.location.Criteria;
import android.location.GnssCapabilities;
import android.location.IGnssNmeaListener;
import android.location.IGnssStatusListener;
import android.location.ILocationCallback;
import android.location.ILocationListener;
import android.location.ILocationManager;
import android.location.LastLocationRequest;
import android.location.Location;
import android.location.LocationManager;
import android.location.LocationRequest;
import android.location.provider.ForwardGeocodeRequest;
import android.location.provider.IGeocodeCallback;
import android.location.provider.ProviderProperties;
import android.location.provider.ReverseGeocodeRequest;
import android.os.Binder;
import android.os.Bundle;
import android.os.CancellationSignal;
import android.os.ICancellationSignal;
import android.os.IBinder;
import android.os.Parcel;
import android.os.RemoteException;
import android.os.SystemClock;
import android.util.Slog;

import org.andruna.server.gen.UnsupportedILocationManager;

import java.io.IOException;
import java.util.ArrayList;
import java.util.HashMap;
import java.util.Iterator;
import java.util.List;
import java.util.Map;

/**
 * {@code location} (ADR 0136): the PC's position as Windows reports it,
 * asked for by sysd for the calling app ({@code LOCATION} on the broker
 * channel); the system server and app processes never call Windows'
 * location themselves. sysd checks the app's location permission and
 * coarsens the position to about 2 km for an app with approximate
 * location only; when the user chose a location by hand for the app (no
 * position from Windows), sysd serves that one, which arrives here as a
 * mock location.
 *
 * <p>Providers: {@code passive}, {@code gps}, {@code network} and
 * {@code fused} (ADR 0210). When Windows reports a satellite positioning
 * device, {@code gps} serves its satellite fixes only (or a location chosen
 * by hand, which sysd serves on every provider); on a PC without one
 * it serves what the other providers serve (Windows' position with its own
 * accuracy, or a location chosen by hand), and its properties say so: no
 * satellites, coarse accuracy, low power. No satellite status, NMEA or
 * measurements reach an app either way (Windows gives none). The providers
 * are enabled when location is on in Windows' settings (for desktop apps),
 * or when the app has a manual location.
 *
 * <p>Updates: one thread asks sysd for each registration at its interval
 * (at least {@link #MIN_INTERVAL_MS}; passive registrations get the last
 * position every {@link #PASSIVE_POLL_MS} without asking for a new one)
 * and delivers new positions to the listener or pending intent, keeping
 * the request's minimum distance, maximum updates and duration. Provider
 * state changes reach listeners ({@code onProviderEnabledChanged}) and
 * pending intents ({@code KEY_PROVIDER_ENABLED}). When the user chooses or
 * clears a location by hand, sysd says so ({@code LOCATION_CHANGED} on the
 * broker channel, ADR 0153) and the app's registrations ask again at once.
 *
 * <p>Implemented: getAllProviders, getProviders, getBestProvider, sendExtraCommand,
 * hasProvider, getProviderProperties, isProviderEnabledForUser,
 * isLocationEnabledForUser, isAdasGnssLocationEnabledForUser,
 * isAutomotiveGnssSuspended, getLastLocation, getCurrentLocation,
 * registerLocationListener, registerLocationPendingIntent,
 * unregisterLocationListener, unregisterLocationPendingIntent,
 * requestListenerFlush, requestPendingIntentFlush, isGeocodeAvailable, reverseGeocode,
 * forwardGeocode (no geocoder), getGnssCapabilities,
 * getGnssYearOfHardware, getGnssHardwareModelName, registerGnssStatusCallback,
 * unregisterGnssStatusCallback, registerGnssNmeaCallback, unregisterGnssNmeaCallback.
 * Other methods:
 * Android's unsupported path.
 */
public final class LocationManagerService extends UnsupportedILocationManager {
    public static final String NAME = "location";
    private static final String TAG = "AndrunaLocation";

    /** The shortest interval between two requests to sysd per registration. */
    static final long MIN_INTERVAL_MS = 1_000;
    /** How often a passive registration gets the last position. */
    static final long PASSIVE_POLL_MS = 10_000;
    /** How often the providers' state is checked for registrations. */
    static final long STATUS_POLL_MS = 5_000;
    /** How long a status answer is reused. */
    static final long STATUS_TTL_MS = 2_000;
    /** The longest wait for a current position. */
    static final long MAX_WAIT_MS = 60_000;
    /** Android's limit on the age of a position getCurrentLocation returns. */
    static final long CURRENT_MAX_AGE_MS = 30_000;

    private final Coverage mCoverage;
    private final Control mControl;
    private volatile IntentSenders mSenders;

    private final Object mLock = new Object();
    private final List<Reg> mRegs = new ArrayList<>();
    private final Map<String, Status> mStatus = new HashMap<>();
    private Thread mThread;
    /** The broker channel whose notices this service hears. */
    private Broker mNoticeSource;
    private final java.util.function.Consumer<BrokerCodec.Message> mNoticeListener =
            this::onNotice;

    /** sysd's answer about the providers, for a package. */
    static final class Status {
        final boolean enabled;
        final boolean gnss;
        final boolean manual;
        final long at;

        Status(boolean enabled, boolean gnss, boolean manual, long at) {
            this.enabled = enabled;
            this.gnss = gnss;
            this.manual = manual;
            this.at = at;
        }
    }

    /** One registration: a listener or a pending intent. */
    private final class Reg implements IBinder.DeathRecipient {
        final String provider;
        final LocationRequest request;
        final BrokerCodec.Caller caller;
        final ILocationListener listener;
        final PendingIntent pendingIntent;
        final long expiresAt;
        long nextAt;
        int delivered;
        Location last;
        Boolean enabled;
        long statusAt;

        Reg(String provider, LocationRequest request, BrokerCodec.Caller caller,
                ILocationListener listener, PendingIntent pendingIntent) {
            this.provider = provider;
            this.request = request;
            this.caller = caller;
            this.listener = listener;
            this.pendingIntent = pendingIntent;
            long now = SystemClock.elapsedRealtime();
            long d = request.getDurationMillis();
            expiresAt = d == Long.MAX_VALUE ? Long.MAX_VALUE : now + d;
            nextAt = now;
        }

        boolean passive() {
            return request.getIntervalMillis() == LocationRequest.PASSIVE_INTERVAL
                    || LocationManager.PASSIVE_PROVIDER.equals(provider);
        }

        long interval() {
            return passive() ? PASSIVE_POLL_MS
                    : Math.max(MIN_INTERVAL_MS, request.getIntervalMillis());
        }

        boolean same(ILocationListener l, PendingIntent pi) {
            if (l != null && listener != null) {
                return listener.asBinder() == l.asBinder();
            }
            return pi != null && pi.equals(pendingIntent);
        }

        @Override
        public void binderDied() {
            synchronized (mLock) {
                mRegs.remove(this);
            }
        }
    }

    public LocationManagerService(Control control) {
        super(Permissions.Enforcer.INSTANCE);
        mControl = control;
        mCoverage = new Coverage(NAME, getClass(), ILocationManager.Stub.class);
    }

    /** Pending intents are sent through the activity manager's senders. */
    void setIntentSenders(IntentSenders senders) {
        mSenders = senders;
    }

    @Override
    public boolean onTransact(int code, Parcel data, Parcel reply, int flags)
            throws RemoteException {
        if (mCoverage.unsupported(code)) {
            return false;
        }
        return super.onTransact(code, data, reply, flags);
    }

    // --- sysd ------------------------------------------------------------------

    private static BrokerCodec.Message call(BrokerCodec.Caller caller, int mode, boolean satellite,
            long maxAgeMs, long timeoutMs) throws IOException {
        Broker b = Broker.get(Broker.CALL_TIMEOUT_MS);
        if (b == null) {
            throw new IOException("sysd's broker channel is not connected");
        }
        BrokerCodec.Message m = BrokerCodec.call(BrokerCodec.LOCATION, caller);
        m.locationMode = mode;
        m.satellite = satellite;
        m.maxAgeMs = Math.max(0, Math.min(maxAgeMs, 0xFFFFFFFFL));
        m.timeoutMs = Math.max(0, Math.min(timeoutMs, MAX_WAIT_MS));
        BrokerCodec.Message r = b.call(m, 0);
        if (r.kind != BrokerCodec.LOCATION_REPLY) {
            throw Broker.exception(r);
        }
        return r;
    }

    /**
     * Tells sysd that {@code packageName} gets the location through another
     * app (microG, {@link AppOpsService}): its window shows the indicator.
     */
    static void servedByOther(int uid, String packageName) {
        if (uid < 0) {
            return;
        }
        try {
            call(new BrokerCodec.Caller(uid, packageName), BrokerCodec.LOC_SERVED, false, 0, 0);
        } catch (IOException | RuntimeException e) {
            Slog.w(TAG, "location indicator of " + packageName + ": " + e.getMessage());
        }
    }

    /** Hears sysd's notices on the current broker channel (once per channel). */
    private void listen() {
        Broker b = Broker.get(0);
        if (b == null) {
            return;
        }
        synchronized (this) {
            if (mNoticeSource != b) {
                mNoticeSource = b;
                b.addNoticeListener(mNoticeListener);
            }
        }
    }

    /**
     * {@code LOCATION_CHANGED} (ADR 0153): the user chose or cleared a
     * location by hand for a package (empty: every app). Its registrations
     * ask sysd again now and deliver what it answers, instead of at their
     * next interval; their providers' state is asked again too (a manual
     * location enables them).
     */
    void onNotice(BrokerCodec.Message m) {
        if (m.kind != BrokerCodec.LOCATION_CHANGED) {
            return;
        }
        String pkg = m.name == null ? "" : m.name;
        synchronized (mStatus) {
            if (pkg.isEmpty()) {
                mStatus.clear();
            } else {
                mStatus.remove(pkg);
            }
        }
        int n = 0;
        synchronized (mLock) {
            for (Reg r : mRegs) {
                if (pkg.isEmpty() || r.caller.packageName.equals(pkg)) {
                    r.nextAt = 0;
                    r.statusAt = 0;
                    // The chosen point is news even within the minimum distance.
                    r.last = null;
                    n++;
                }
            }
            mLock.notifyAll();
        }
        Slog.i(TAG, "manual location changed for " + (pkg.isEmpty() ? "every app" : pkg)
                + ": " + n + " registration(s) ask again");
    }

    /**
     * {@code packageName} may use the location again (ADR 0248): its
     * registrations, which got nothing meanwhile, ask now and not at their
     * next interval.
     */
    void usableAgain(String packageName) {
        synchronized (mLock) {
            boolean any = false;
            for (Reg r : mRegs) {
                if (r.caller.packageName.equals(packageName)) {
                    r.nextAt = 0;
                    any = true;
                }
            }
            if (any) {
                mLock.notifyAll();
            }
        }
    }

    /** The providers' state for {@code caller}; disabled when sysd cannot say. */
    private Status status(BrokerCodec.Caller caller) {
        long now = SystemClock.elapsedRealtime();
        synchronized (mStatus) {
            Status s = mStatus.get(caller.packageName);
            if (s != null && now - s.at < STATUS_TTL_MS) {
                return s;
            }
        }
        Status s;
        try {
            BrokerCodec.Message r = call(caller, BrokerCodec.LOC_STATUS, false, 0, 0);
            s = new Status(r.enabled, r.gnss, r.manual, now);
        } catch (IOException | RuntimeException e) {
            Slog.w(TAG, "location status for " + caller.packageName + ": " + e.getMessage());
            s = new Status(false, false, false, now);
        }
        synchronized (mStatus) {
            mStatus.put(caller.packageName, s);
        }
        return s;
    }

    private BrokerCodec.Caller callerOf(String packageName) {
        return Broker.caller(mControl, packageName);
    }

    // --- providers -------------------------------------------------------------

    /** Every PC has the four providers (ADR 0210). */
    private static boolean known(String provider, Status s) {
        return LocationManager.FUSED_PROVIDER.equals(provider)
                || LocationManager.NETWORK_PROVIDER.equals(provider)
                || LocationManager.PASSIVE_PROVIDER.equals(provider)
                || LocationManager.GPS_PROVIDER.equals(provider);
    }

    private static List<String> providers(Status s) {
        List<String> l = new ArrayList<>();
        l.add(LocationManager.PASSIVE_PROVIDER);
        l.add(LocationManager.GPS_PROVIDER);
        l.add(LocationManager.NETWORK_PROVIDER);
        l.add(LocationManager.FUSED_PROVIDER);
        return l;
    }

    /**
     * Whether {@code provider} serves satellite fixes only: {@code gps} on a
     * PC with a GNSS device. Without one, {@code gps} serves Windows'
     * position (or a location chosen by hand) as {@code network} does.
     */
    static boolean satellite(String provider, boolean gnss) {
        return gnss && LocationManager.GPS_PROVIDER.equals(provider);
    }

    /**
     * What the provider is: {@code gps} is a satellite provider only on a
     * PC with a GNSS device; without one it has the properties of what it
     * serves (Windows' Wi-Fi or IP position: a network, coarse, low power,
     * no altitude, speed or bearing).
     */
    static ProviderProperties properties(String provider, boolean gnss) {
        boolean gps = satellite(provider, gnss);
        return new ProviderProperties.Builder()
                .setHasNetworkRequirement(!gps)
                .setHasSatelliteRequirement(gps)
                .setHasAltitudeSupport(gps)
                .setHasSpeedSupport(gps)
                .setHasBearingSupport(gps)
                .setPowerUsage(gps ? ProviderProperties.POWER_USAGE_HIGH
                        : ProviderProperties.POWER_USAGE_LOW)
                .setAccuracy(gps ? ProviderProperties.ACCURACY_FINE
                        : ProviderProperties.ACCURACY_COARSE)
                .build();
    }

    private static IllegalArgumentException noProvider(String provider) {
        return new IllegalArgumentException("provider \"" + provider + "\" does not exist");
    }

    /**
     * {@link #noProvider} for an app's request, said in the log: an app may
     * swallow the exception (as one that asks for GPS on a PC without a
     * GNSS receiver may), and the log then tells why it got no positions.
     */
    private static IllegalArgumentException noProvider(String provider,
            BrokerCodec.Caller caller) {
        Slog.w(TAG, caller.packageName + " asked for the location provider \"" + provider
                + "\", which does not exist"
                + (LocationManager.GPS_PROVIDER.equals(provider)
                        ? " (this PC has no GNSS receiver)" : ""));
        return noProvider(provider);
    }

    @Override
    public List<String> getAllProviders() {
        return providers(status(callerOf(null)));
    }

    @Override
    public List<String> getProviders(Criteria criteria, boolean enabledOnly) {
        Status s = status(callerOf(null));
        List<String> out = new ArrayList<>();
        for (String p : providers(s)) {
            if (enabledOnly && !s.enabled) {
                continue;
            }
            // As Android matches the providers' properties: a gps without
            // satellites is not fine.
            if (criteria != null && criteria.getAccuracy() == Criteria.ACCURACY_FINE
                    && !satellite(p, s.gnss)
                    && !LocationManager.FUSED_PROVIDER.equals(p)) {
                continue;
            }
            out.add(p);
        }
        return out;
    }

    @Override
    public String getBestProvider(Criteria criteria, boolean enabledOnly) {
        Status s = status(callerOf(null));
        if (enabledOnly && !s.enabled) {
            return null;
        }
        if (criteria != null && criteria.getAccuracy() == Criteria.ACCURACY_FINE && s.gnss) {
            return LocationManager.GPS_PROVIDER;
        }
        return LocationManager.NETWORK_PROVIDER;
    }

    @Override
    public boolean hasProvider(String provider) {
        return provider != null && known(provider, status(callerOf(null)));
    }

    @Override
    public ProviderProperties getProviderProperties(String provider) {
        if (provider == null || !known(provider, status(callerOf(null)))) {
            throw noProvider(provider);
        }
        return LocationManager.PASSIVE_PROVIDER.equals(provider) ? null
                : properties(provider, status(callerOf(null)).gnss);
    }

    @Override
    public boolean isProviderEnabledForUser(String provider, int userId) {
        Status s = status(callerOf(null));
        return provider != null && known(provider, s) && s.enabled;
    }

    @Override
    public boolean isLocationEnabledForUser(int userId) {
        return status(callerOf(null)).enabled;
    }

    /**
     * A provider-specific command (for example GNSS aiding data): checked
     * as Android checks it (a location permission and
     * ACCESS_LOCATION_EXTRA_COMMANDS), then given to the provider. The
     * providers are Windows' position, which takes no such commands, so it
     * changes nothing and leaves {@code extras} as they are. The binder
     * method returns nothing: LocationManager.sendExtraCommand answers true
     * whenever the call went through, on Android too.
     */
    @Override
    public void sendExtraCommand(String provider, String command, Bundle extras) {
        int uid = Binder.getCallingUid();
        enforceLocationPermission(uid);
        if (Permissions.check(Manifest.permission.ACCESS_LOCATION_EXTRA_COMMANDS, uid)
                != PackageManager.PERMISSION_GRANTED) {
            throw new SecurityException("uid " + uid + " does not have "
                    + Manifest.permission.ACCESS_LOCATION_EXTRA_COMMANDS + ".");
        }
        if (provider == null || command == null) {
            throw new NullPointerException("provider or command is null");
        }
        Slog.i(TAG, "extra command " + command + " for " + provider + " from uid " + uid
                + ": the provider takes none");
    }

    @Override
    public boolean isAdasGnssLocationEnabledForUser(int userId) {
        return false;
    }

    @Override
    public boolean isAutomotiveGnssSuspended() {
        return false;
    }

    @Override
    public boolean isGeocodeAvailable() {
        return false;
    }

    /**
     * Without a geocoder Android's service answers at once with a null
     * error, and the app's Geocoder returns no addresses. Unanswered, it
     * blocks the caller for 15 seconds and throws.
     */
    @Override
    public void reverseGeocode(ReverseGeocodeRequest request, IGeocodeCallback callback) {
        noGeocoder(callback);
    }

    @Override
    public void forwardGeocode(ForwardGeocodeRequest request, IGeocodeCallback callback) {
        noGeocoder(callback);
    }

    private static void noGeocoder(IGeocodeCallback callback) {
        try {
            callback.onError(null);
        } catch (RemoteException e) {
            // The app is gone.
        }
    }

    /** None: no GNSS measurements, antennas or batching are offered. Never null. */
    @Override
    public GnssCapabilities getGnssCapabilities() {
        return new GnssCapabilities.Builder().build();
    }

    @Override
    public int getGnssYearOfHardware() {
        return 0;
    }

    @Override
    public String getGnssHardwareModelName() {
        return null;
    }

    /**
     * Kept and never called, as Android does without a GNSS engine: Windows
     * reports no satellites, also on a PC with a GNSS device, and none are
     * made up (ADR 0210).
     */
    @Override
    public void registerGnssStatusCallback(IGnssStatusListener callback, String packageName,
            String attributionTag, String listenerId) {
    }

    @Override
    public void unregisterGnssStatusCallback(IGnssStatusListener callback) {
    }

    /** As {@link #registerGnssStatusCallback}: no NMEA sentences. */
    @Override
    public void registerGnssNmeaCallback(IGnssNmeaListener callback, String packageName,
            String attributionTag, String listenerId) {
    }

    @Override
    public void unregisterGnssNmeaCallback(IGnssNmeaListener callback) {
    }

    // --- positions -------------------------------------------------------------

    private static boolean holdsLocation(int uid) {
        return Permissions.check(Manifest.permission.ACCESS_FINE_LOCATION, uid)
                == PackageManager.PERMISSION_GRANTED
                || Permissions.check(Manifest.permission.ACCESS_COARSE_LOCATION, uid)
                == PackageManager.PERMISSION_GRANTED;
    }

    /** Throws as Android does when the caller holds neither location permission. */
    private static void enforceLocationPermission(int uid) {
        if (holdsLocation(uid)) {
            return;
        }
        throw new SecurityException("uid " + uid + " does not have "
                + Manifest.permission.ACCESS_COARSE_LOCATION + " or "
                + Manifest.permission.ACCESS_FINE_LOCATION + ".");
    }

    /** The app's view of a fix as {@code provider}'s location. */
    static Location toLocation(String provider, BrokerCodec.Fix f) {
        Location l = new Location(provider);
        l.setLatitude(f.latitudeE9 / 1e9);
        l.setLongitude(f.longitudeE9 / 1e9);
        l.setAccuracy(f.accuracyMm / 1000f);
        if (f.altitudeMm != null) {
            l.setAltitude(f.altitudeMm / 1000.0);
        }
        if (f.verticalAccuracyMm != null) {
            l.setVerticalAccuracyMeters(f.verticalAccuracyMm / 1000f);
        }
        if (f.speedMmS != null) {
            l.setSpeed(f.speedMmS / 1000f);
        }
        if (f.bearingMdeg != null) {
            l.setBearing(f.bearingMdeg / 1000f);
        }
        l.setTime(f.timeMs);
        long ageMs = Math.max(0, System.currentTimeMillis() - f.timeMs);
        l.setElapsedRealtimeNanos(Math.max(0,
                SystemClock.elapsedRealtimeNanos() - ageMs * 1_000_000L));
        // A location the user chose by hand is not a measurement.
        l.setMock(f.source == BrokerCodec.SRC_MANUAL);
        return l;
    }

    /** Whether the app of a uid may have the location now ({@link WhileInUse}). */
    void setUsable(java.util.function.IntPredicate usable) {
        mUsable = usable;
    }

    private volatile java.util.function.IntPredicate mUsable = uid -> false;

    /**
     * A position for {@code caller} from sysd, or null; also null for an app
     * that is not in use, as on Android (ADR 0248; sysd checks it too). It can
     * take a minute, so both are looked at again once it is there.
     */
    private Location fetch(BrokerCodec.Caller caller, String provider, int mode,
            long maxAgeMs, long timeoutMs) {
        return WhileInUse.during(() -> mUsable.test(caller.uid) && holdsLocation(caller.uid),
                () -> ask(caller, provider, mode, maxAgeMs, timeoutMs));
    }

    private Location ask(BrokerCodec.Caller caller, String provider, int mode,
            long maxAgeMs, long timeoutMs) {
        try {
            BrokerCodec.Message r = call(caller, mode,
                    satellite(provider, status(caller).gnss), maxAgeMs, timeoutMs);
            return r.fix == null ? null : toLocation(provider, r.fix);
        } catch (SecurityException e) {
            return null;
        } catch (IOException | RuntimeException e) {
            Slog.w(TAG, "location for " + caller.packageName + ": " + e.getMessage());
            return null;
        }
    }

    @Override
    public Location getLastLocation(String provider, LastLocationRequest request,
            String packageName, String attributionTag) {
        BrokerCodec.Caller caller = callerOf(packageName);
        enforceLocationPermission(caller.uid);
        if (provider == null || !known(provider, status(caller))) {
            return null;
        }
        return fetch(caller, provider, BrokerCodec.LOC_LAST, Long.MAX_VALUE, 0);
    }

    @Override
    public ICancellationSignal getCurrentLocation(String provider, LocationRequest request,
            ILocationCallback callback, String packageName, String attributionTag,
            String listenerId) {
        BrokerCodec.Caller caller = callerOf(packageName);
        enforceLocationPermission(caller.uid);
        Status s = status(caller);
        if (provider == null || !known(provider, s)) {
            throw noProvider(provider, caller);
        }
        ICancellationSignal transport = CancellationSignal.createTransport();
        CancellationSignal cancel = CancellationSignal.fromTransport(transport);
        long timeout = Math.min(MAX_WAIT_MS, request.getDurationMillis());
        Thread t = new Thread(() -> {
            Location l = s.enabled ? fetch(caller, provider, BrokerCodec.LOC_CURRENT,
                    CURRENT_MAX_AGE_MS, timeout) : null;
            if (cancel.isCanceled()) {
                return;
            }
            try {
                callback.onLocation(l);
            } catch (RemoteException e) {
                Slog.w(TAG, "the current location callback is gone");
            }
        }, "andruna-location-current");
        t.setDaemon(true);
        t.start();
        return transport;
    }

    @Override
    public void registerLocationListener(String provider, LocationRequest request,
            ILocationListener listener, String packageName, String attributionTag,
            String listenerId) {
        register(provider, request, listener, null, packageName);
    }

    @Override
    public void registerLocationPendingIntent(String provider, LocationRequest request,
            PendingIntent pendingIntent, String packageName, String attributionTag) {
        register(provider, request, null, pendingIntent, packageName);
    }

    private void register(String provider, LocationRequest request, ILocationListener listener,
            PendingIntent pendingIntent, String packageName) {
        BrokerCodec.Caller caller = callerOf(packageName);
        enforceLocationPermission(caller.uid);
        if (provider == null || !known(provider, status(caller))) {
            throw noProvider(provider, caller);
        }
        Reg r = new Reg(provider, request, caller, listener, pendingIntent);
        if (listener != null) {
            try {
                listener.asBinder().linkToDeath(r, 0);
            } catch (RemoteException e) {
                return;
            }
        }
        listen();
        synchronized (mLock) {
            unregisterLocked(listener, pendingIntent);
            mRegs.add(r);
            if (mThread == null) {
                mThread = new Thread(this::loop, "andruna-location");
                mThread.setDaemon(true);
                mThread.start();
            }
            mLock.notifyAll();
        }
        Slog.i(TAG, caller.packageName + " requests " + provider + " every "
                + request.getIntervalMillis() + " ms");
    }

    private void unregisterLocked(ILocationListener listener, PendingIntent pendingIntent) {
        for (Iterator<Reg> it = mRegs.iterator(); it.hasNext(); ) {
            Reg r = it.next();
            if (r.same(listener, pendingIntent)) {
                it.remove();
                if (r.listener != null) {
                    r.listener.asBinder().unlinkToDeath(r, 0);
                }
            }
        }
    }

    @Override
    public void unregisterLocationListener(ILocationListener listener) {
        synchronized (mLock) {
            unregisterLocked(listener, null);
        }
    }

    @Override
    public void unregisterLocationPendingIntent(PendingIntent pendingIntent) {
        synchronized (mLock) {
            unregisterLocked(null, pendingIntent);
        }
    }

    @Override
    public void requestListenerFlush(String provider, ILocationListener listener,
            int requestCode) {
        // Positions are delivered as they come; there is no batch to flush.
        try {
            listener.onFlushComplete(requestCode);
        } catch (RemoteException e) {
            Slog.w(TAG, "the flushed listener is gone");
        }
    }

    @Override
    public void requestPendingIntentFlush(String provider, PendingIntent pendingIntent,
            int requestCode) {
        Intent fill = new Intent();
        fill.putExtra(LocationManager.KEY_FLUSH_COMPLETE, requestCode);
        send(pendingIntent, fill);
    }

    /** {@code package-reset}: the package's registrations end. */
    public Map<String, Integer> forgetPackage(String packageName) {
        int n = 0;
        synchronized (mLock) {
            for (Iterator<Reg> it = mRegs.iterator(); it.hasNext(); ) {
                Reg r = it.next();
                if (r.caller.packageName.equals(packageName)) {
                    it.remove();
                    n++;
                }
            }
        }
        synchronized (mStatus) {
            mStatus.remove(packageName);
        }
        Map<String, Integer> m = new HashMap<>();
        if (n > 0) {
            m.put("location requests", n);
        }
        return m;
    }

    // --- delivery --------------------------------------------------------------

    private boolean send(PendingIntent pi, Intent fill) {
        IntentSenders.Sender s = pi != null ? IntentSenders.of(pi.getTarget()) : null;
        if (s == null) {
            return false;
        }
        int r = s.dispatch(0, fill, null, null, null);
        return r != ActivityManager.START_CANCELED;
    }

    /** Delivers {@code l} to {@code r}; false when the receiver is gone. */
    private boolean deliver(Reg r, Location l) {
        if (r.listener != null) {
            try {
                r.listener.onLocationChanged(List.of(l), null);
                return true;
            } catch (RemoteException e) {
                return false;
            }
        }
        Intent fill = new Intent();
        fill.putExtra(LocationManager.KEY_LOCATION_CHANGED, l);
        fill.putParcelableArrayListExtra(LocationManager.KEY_LOCATIONS,
                new ArrayList<>(List.of(l)));
        return send(r.pendingIntent, fill);
    }

    private boolean deliverEnabled(Reg r, boolean enabled) {
        if (r.listener != null) {
            try {
                r.listener.onProviderEnabledChanged(r.provider, enabled);
                return true;
            } catch (RemoteException e) {
                return false;
            }
        }
        Intent fill = new Intent();
        fill.putExtra(LocationManager.KEY_PROVIDER_ENABLED, enabled);
        return send(r.pendingIntent, fill);
    }

    /** Whether {@code l} is news for {@code r} (newer, and far enough). */
    private static boolean wanted(Reg r, Location l) {
        if (r.last == null) {
            return true;
        }
        if (l.getElapsedRealtimeNanos() <= r.last.getElapsedRealtimeNanos()
                && l.getLatitude() == r.last.getLatitude()
                && l.getLongitude() == r.last.getLongitude()) {
            return false;
        }
        float min = r.request.getMinUpdateDistanceMeters();
        return min <= 0 || l.distanceTo(r.last) >= min;
    }

    private void loop() {
        while (true) {
            List<Reg> due = new ArrayList<>();
            synchronized (mLock) {
                long now = SystemClock.elapsedRealtime();
                long wake = Long.MAX_VALUE;
                for (Iterator<Reg> it = mRegs.iterator(); it.hasNext(); ) {
                    Reg r = it.next();
                    if (now >= r.expiresAt) {
                        it.remove();
                        continue;
                    }
                    if (now >= r.nextAt || now - r.statusAt >= STATUS_POLL_MS) {
                        due.add(r);
                    } else {
                        wake = Math.min(wake, Math.min(r.nextAt, r.statusAt + STATUS_POLL_MS));
                    }
                }
                if (due.isEmpty()) {
                    try {
                        mLock.wait(wake == Long.MAX_VALUE ? 0 : Math.max(1, wake - now));
                    } catch (InterruptedException e) {
                        return;
                    }
                    continue;
                }
            }
            // A new broker channel (sysd restarted): hear its notices.
            listen();
            for (Reg r : due) {
                if (!serve(r)) {
                    synchronized (mLock) {
                        mRegs.remove(r);
                    }
                }
            }
        }
    }

    /** One turn of a registration; false when it ends. */
    private boolean serve(Reg r) {
        long now = SystemClock.elapsedRealtime();
        if (now - r.statusAt >= STATUS_POLL_MS) {
            Status s = status(r.caller);
            r.statusAt = now;
            if (r.enabled != null && r.enabled != s.enabled && !deliverEnabled(r, s.enabled)) {
                return false;
            }
            r.enabled = s.enabled;
        }
        if (now < r.nextAt) {
            return true;
        }
        r.nextAt = now + r.interval();
        if (!Boolean.TRUE.equals(r.enabled)) {
            return true;
        }
        Location l = fetch(r.caller, r.provider,
                r.passive() ? BrokerCodec.LOC_LAST : BrokerCodec.LOC_CURRENT, r.interval(),
                Math.min(MAX_WAIT_MS, Math.max(r.interval(), 30_000)));
        if (l == null || !wanted(r, l)) {
            return true;
        }
        if (!deliver(r, l)) {
            return false;
        }
        r.last = l;
        r.delivered++;
        return r.delivered < r.request.getMaxUpdates();
    }
}
