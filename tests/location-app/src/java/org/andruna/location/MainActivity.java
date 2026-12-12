package org.andruna.location;

import android.Manifest;
import android.app.Activity;
import android.app.PendingIntent;
import android.content.BroadcastReceiver;
import android.content.Context;
import android.content.Intent;
import android.content.IntentFilter;
import android.content.pm.PackageManager;
import android.location.Location;
import android.location.LocationListener;
import android.location.GnssStatus;
import android.location.LocationManager;
import android.location.OnNmeaMessageListener;
import android.location.provider.ProviderProperties;
import android.os.Bundle;
import android.os.Handler;
import android.os.HandlerThread;
import android.os.SystemClock;
import android.util.Log;

import java.util.concurrent.CountDownLatch;
import java.util.concurrent.TimeUnit;
import java.util.concurrent.atomic.AtomicInteger;
import java.util.concurrent.atomic.AtomicReference;

/**
 * The {@code location} service and the location runtime permissions
 * (ADR 0136). On start it reports the providers and whether it holds the
 * permissions, and that the service refuses it without them; then it asks
 * for {@link #permissions()} with {@code requestPermissions}. With the
 * result it reports the last known location, the first update of a
 * listener, a current location and the first update of a pending intent,
 * or that each is refused. Last, a listener with a ten-minute interval
 * reports its first update ("push first") and the next one within
 * {@link #PUSH_WAIT_S} seconds ("push second"): only a location chosen by
 * hand in between (sysd's LOCATION_CHANGED notice, ADR 0153) brings one.
 *
 * <p>The {@code gps} provider (ADR 0210): on start, whether it exists, the
 * {@code location.gps} feature and its properties; with the result, the
 * first update of a {@code gps} listener ("gps update"); with precise
 * location, whether satellite status and NMEA listeners are taken and
 * called ("gnss"), and a location foreground service that asks
 * {@code gps} before {@code startForeground} ({@link TrackerService},
 * "fgs").
 *
 * <p>Each event is logged as a warning ("location-app: ..."), which sysd's
 * log keeps; crates/andruna-sysd/tests/location_app.rs answers the
 * permission dialog and reads them. Positions are reported to the 1e-7
 * degree, as received.
 */
public class MainActivity extends Activity {
    static final String TAG = "LocationApp";
    static final int REQUEST = 9;
    static final String ACTION = "org.andruna.location.UPDATE";
    static final long WAIT_S = 40;
    static final long PUSH_WAIT_S = 15;
    static final long PUSH_INTERVAL_MS = 600_000;
    long mStart;
    LocationManager mLm;

    /** The permissions this activity asks for. */
    String[] permissions() {
        return new String[] {
            Manifest.permission.ACCESS_FINE_LOCATION, Manifest.permission.ACCESS_COARSE_LOCATION,
        };
    }

    void report(String what) {
        Log.w(TAG, "location-app: " + what + " at " + (SystemClock.uptimeMillis() - mStart)
                + " ms");
    }

    String held(String p) {
        return checkSelfPermission(p) == PackageManager.PERMISSION_GRANTED ? "granted" : "denied";
    }

    static String describe(Location l) {
        if (l == null) {
            return "none";
        }
        return String.format(java.util.Locale.ROOT,
                "provider=%s lat=%.7f lon=%.7f acc=%.0f mock=%b alt=%b speed=%b age=%d",
                l.getProvider(), l.getLatitude(), l.getLongitude(), l.getAccuracy(), l.isMock(),
                l.hasAltitude(), l.hasSpeed(),
                (SystemClock.elapsedRealtimeNanos() - l.getElapsedRealtimeNanos()) / 1_000_000_000L);
    }

    @Override
    protected void onCreate(Bundle b) {
        super.onCreate(b);
        mStart = SystemClock.uptimeMillis();
        mLm = getSystemService(LocationManager.class);
        report("permission fine=" + held(Manifest.permission.ACCESS_FINE_LOCATION) + " coarse="
                + held(Manifest.permission.ACCESS_COARSE_LOCATION));
        report("providers " + mLm.getAllProviders() + " location=" + mLm.isLocationEnabled()
                + " network=" + mLm.isProviderEnabled(LocationManager.NETWORK_PROVIDER)
                + " feature=" + getPackageManager().hasSystemFeature(
                        PackageManager.FEATURE_LOCATION));
        reportGps();
        try {
            report("last before " + describe(
                    mLm.getLastKnownLocation(LocationManager.NETWORK_PROVIDER)));
        } catch (SecurityException e) {
            report("last before threw SecurityException");
        }
        requestPermissions(permissions(), REQUEST);
    }

    /** The gps provider: exists, the feature, its properties. */
    void reportGps() {
        boolean exists = mLm.getAllProviders().contains(LocationManager.GPS_PROVIDER);
        StringBuilder s = new StringBuilder("gps exists=" + exists + " feature="
                + getPackageManager().hasSystemFeature(PackageManager.FEATURE_LOCATION_GPS));
        if (exists) {
            ProviderProperties p = mLm.getProviderProperties(LocationManager.GPS_PROVIDER);
            s.append(" accuracy=").append(p.getAccuracy())
                    .append(" power=").append(p.getPowerUsage())
                    .append(" satellite=").append(p.hasSatelliteRequirement())
                    .append(" network=").append(p.hasNetworkRequirement())
                    .append(" altitude=").append(p.hasAltitudeSupport())
                    .append(" speed=").append(p.hasSpeedSupport())
                    .append(" bearing=").append(p.hasBearingSupport());
        }
        report(s.toString());
    }

    /** Satellite status and NMEA listeners: taken, and how often called in 3 s. */
    void gnss() {
        AtomicInteger calls = new AtomicInteger();
        GnssStatus.Callback status = new GnssStatus.Callback() {
            @Override
            public void onSatelliteStatusChanged(GnssStatus s) {
                calls.incrementAndGet();
            }
        };
        OnNmeaMessageListener nmea = (message, timestamp) -> calls.incrementAndGet();
        boolean a = mLm.registerGnssStatusCallback(getMainExecutor(), status);
        boolean b = mLm.addNmeaListener(getMainExecutor(), nmea);
        SystemClock.sleep(3000);
        mLm.unregisterGnssStatusCallback(status);
        mLm.removeNmeaListener(nmea);
        report("gnss status=" + a + " nmea=" + b + " calls=" + calls.get());
    }

    /** {@link TrackerService}: foreground, then its first gps update. */
    void tracker() {
        TrackerService.sDone = new CountDownLatch(1);
        TrackerService.sResult = null;
        startForegroundService(new Intent(this, TrackerService.class));
        try {
            boolean done = TrackerService.sDone.await(WAIT_S, TimeUnit.SECONDS);
            report("fgs " + (done ? TrackerService.sResult : "timeout " + TrackerService.sResult));
        } catch (InterruptedException e) {
            report("fgs interrupted");
        }
    }

    @Override
    public void onRequestPermissionsResult(int code, String[] names, int[] results) {
        StringBuilder s = new StringBuilder("result " + code);
        for (int i = 0; i < names.length; i++) {
            s.append(' ').append(names[i]).append('=').append(
                    results[i] == PackageManager.PERMISSION_GRANTED ? "granted" : "denied");
        }
        report(s.toString());
        report("permission after fine=" + held(Manifest.permission.ACCESS_FINE_LOCATION)
                + " coarse=" + held(Manifest.permission.ACCESS_COARSE_LOCATION));
        new Thread(this::positions).start();
    }

    /** The first two updates of a listener with a long interval. */
    void push(HandlerThread ht) {
        CountDownLatch first = new CountDownLatch(1);
        CountDownLatch second = new CountDownLatch(2);
        AtomicReference<Location> one = new AtomicReference<>();
        AtomicReference<Location> two = new AtomicReference<>();
        LocationListener l = loc -> {
            if (one.compareAndSet(null, loc)) {
                first.countDown();
            } else {
                two.compareAndSet(null, loc);
            }
            second.countDown();
        };
        try {
            mLm.requestLocationUpdates(LocationManager.NETWORK_PROVIDER, PUSH_INTERVAL_MS, 0, l,
                    ht.getLooper());
            if (!first.await(WAIT_S, TimeUnit.SECONDS)) {
                mLm.removeUpdates(l);
                report("push first none");
                return;
            }
            report("push first " + describe(one.get()));
            boolean got = second.await(PUSH_WAIT_S, TimeUnit.SECONDS);
            mLm.removeUpdates(l);
            report("push second " + (got ? describe(two.get()) : "timeout"));
        } catch (SecurityException e) {
            report("push threw SecurityException");
        } catch (InterruptedException e) {
            report("push interrupted");
        }
    }

    void positions() {
        HandlerThread ht = new HandlerThread("location-updates");
        ht.start();
        Handler h = new Handler(ht.getLooper());
        try {
            report("last " + describe(mLm.getLastKnownLocation(LocationManager.NETWORK_PROVIDER)));
        } catch (SecurityException e) {
            report("last threw SecurityException");
        }
        // A listener: the first update.
        CountDownLatch first = new CountDownLatch(1);
        AtomicReference<Location> got = new AtomicReference<>();
        LocationListener l = loc -> {
            got.compareAndSet(null, loc);
            first.countDown();
        };
        try {
            mLm.requestLocationUpdates(LocationManager.NETWORK_PROVIDER, 1000, 0, l,
                    ht.getLooper());
            first.await(WAIT_S, TimeUnit.SECONDS);
            mLm.removeUpdates(l);
            report("update " + describe(got.get()));
        } catch (SecurityException e) {
            report("update threw SecurityException");
        } catch (InterruptedException e) {
            report("update interrupted");
        }
        // A gps listener: the first update.
        CountDownLatch gpsFirst = new CountDownLatch(1);
        AtomicReference<Location> gpsGot = new AtomicReference<>();
        LocationListener g = loc -> {
            gpsGot.compareAndSet(null, loc);
            gpsFirst.countDown();
        };
        try {
            mLm.requestLocationUpdates(LocationManager.GPS_PROVIDER, 1000, 0, g, ht.getLooper());
            gpsFirst.await(WAIT_S, TimeUnit.SECONDS);
            mLm.removeUpdates(g);
            report("gps update " + describe(gpsGot.get()));
        } catch (SecurityException e) {
            report("gps update threw SecurityException");
        } catch (IllegalArgumentException e) {
            report("gps update threw IllegalArgumentException");
        } catch (InterruptedException e) {
            report("gps update interrupted");
        }
        // getCurrentLocation.
        CountDownLatch cur = new CountDownLatch(1);
        AtomicReference<Location> current = new AtomicReference<>();
        try {
            mLm.getCurrentLocation(LocationManager.FUSED_PROVIDER, null, getMainExecutor(),
                    loc -> {
                        current.set(loc);
                        cur.countDown();
                    });
            boolean done = cur.await(WAIT_S, TimeUnit.SECONDS);
            report("current " + (done ? describe(current.get()) : "timeout"));
        } catch (SecurityException e) {
            report("current threw SecurityException");
        } catch (InterruptedException e) {
            report("current interrupted");
        }
        // A pending intent to a receiver of this process.
        CountDownLatch pi = new CountDownLatch(1);
        AtomicReference<Location> viaIntent = new AtomicReference<>();
        BroadcastReceiver r = new BroadcastReceiver() {
            @Override
            public void onReceive(Context c, Intent i) {
                Location loc = i.getParcelableExtra(LocationManager.KEY_LOCATION_CHANGED,
                        Location.class);
                if (loc != null) {
                    viaIntent.compareAndSet(null, loc);
                    pi.countDown();
                }
            }
        };
        registerReceiver(r, new IntentFilter(ACTION), null, h, Context.RECEIVER_NOT_EXPORTED);
        PendingIntent p = PendingIntent.getBroadcast(this, 1,
                new Intent(ACTION).setPackage(getPackageName()),
                PendingIntent.FLAG_MUTABLE | PendingIntent.FLAG_UPDATE_CURRENT);
        try {
            mLm.requestLocationUpdates(LocationManager.FUSED_PROVIDER, 1000, 0, p);
            pi.await(WAIT_S, TimeUnit.SECONDS);
            mLm.removeUpdates(p);
            report("pending " + describe(viaIntent.get()));
        } catch (SecurityException e) {
            report("pending threw SecurityException");
        } catch (InterruptedException e) {
            report("pending interrupted");
        }
        unregisterReceiver(r);
        if (checkSelfPermission(Manifest.permission.ACCESS_FINE_LOCATION)
                == PackageManager.PERMISSION_GRANTED) {
            gnss();
            tracker();
        }
        push(ht);
        ht.quitSafely();
        report("done");
        finish();
    }
}
