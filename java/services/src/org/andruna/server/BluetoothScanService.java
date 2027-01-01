package org.andruna.server;

import android.bluetooth.BluetoothDevice;
import android.bluetooth.le.IScannerCallback;
import android.bluetooth.le.ScanCallback;
import android.bluetooth.le.ScanFilter;
import android.bluetooth.le.ScanRecord;
import android.bluetooth.le.ScanResult;
import android.bluetooth.le.ScanSettings;
import android.bluetooth.IBluetoothScan;
import android.content.AttributionSource;
import android.os.Binder;
import android.os.Handler;
import android.os.HandlerThread;
import android.os.IBinder;
import android.os.Parcel;
import android.os.RemoteException;
import android.os.SystemClock;
import android.os.WorkSource;
import android.util.Slog;

import org.andruna.server.gen.UnsupportedIBluetoothScan;

import java.util.ArrayList;
import java.util.HashMap;
import java.util.HashSet;
import java.util.LinkedHashMap;
import java.util.List;
import java.util.Map;
import java.util.Set;

/**
 * LE scanning (IBluetoothScan, ADR 0135). sysd runs one scan of the PC's
 * radio while any app scans; each advertisement becomes a {@link ScanResult}
 * (its AD structures parsed by {@link ScanRecord}) and goes to every scanner
 * whose filters match, as Android's scan manager does: at once, or in
 * batches every {@code reportDelay}; once per device for {@code
 * CALLBACK_TYPE_FIRST_MATCH}.
 *
 * <p>Not supported: scans that deliver to a PendingIntent, {@code
 * MATCH_LOST}, periodic advertising sync, hardware filters (none are
 * reported).
 */
public final class BluetoothScanService extends UnsupportedIBluetoothScan {
    private static final String TAG = "AndrunaBluetooth";
    static final String NAME = "bluetooth_scan";

    private final BluetoothRadio mRadio;
    private final Coverage mCoverage;
    private final Handler mHandler;
    private final Object mLock = new Object();
    private final Map<Integer, Scanner> mScanners = new HashMap<>();
    /** Addresses seen in scans (for the device type). */
    private final Set<String> mSeen = new HashSet<>();
    private int mNextId = 1;
    private boolean mScanning;

    private final class Scanner implements IBinder.DeathRecipient {
        final int id;
        final int uid;
        final IScannerCallback callback;
        final ScanSettings settings;
        final List<ScanFilter> filters;
        final List<ScanResult> batch = new ArrayList<>();
        final Set<String> matched = new HashSet<>();

        Scanner(int id, int uid, IScannerCallback callback, ScanSettings settings,
                List<ScanFilter> filters) {
            this.id = id;
            this.uid = uid;
            this.callback = callback;
            this.settings = settings;
            this.filters = filters != null ? filters : new ArrayList<>();
        }

        @Override
        public void binderDied() {
            remove(id);
        }

        boolean matches(ScanResult r) {
            if (filters.isEmpty()) {
                return true;
            }
            for (ScanFilter f : filters) {
                if (f == null || f.matches(r)) {
                    return true;
                }
            }
            return false;
        }

        void flush() {
            List<ScanResult> out;
            synchronized (mLock) {
                if (batch.isEmpty()) {
                    return;
                }
                out = new ArrayList<>(batch);
                batch.clear();
            }
            try {
                callback.onBatchScanResults(out);
            } catch (RemoteException e) {
                remove(id);
            }
        }
    }

    public BluetoothScanService(BluetoothRadio radio) {
        mRadio = radio;
        mCoverage = new Coverage(NAME, getClass(), IBluetoothScan.Stub.class);
        HandlerThread t = new HandlerThread("andruna-bt-scan");
        t.start();
        mHandler = new Handler(t.getLooper());
        radio.addListener(this::onEvent);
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

    boolean seen(BluetoothDevice d) {
        synchronized (mLock) {
            return d != null && mSeen.contains(d.getAddress());
        }
    }

    /** Turns sysd's scan on or off to match the scanners. */
    private void update() {
        boolean want;
        synchronized (mLock) {
            want = !mScanners.isEmpty();
            if (want == mScanning) {
                return;
            }
            mScanning = want;
        }
        BluetoothWire.Response r = mRadio.ask(android.os.Process.SYSTEM_UID, "android",
                BluetoothWire.OP_SCAN, BluetoothWire.scan(want));
        Slog.i(TAG, "LE scan " + (want ? "on" : "off") + ": status " + r.status);
        if (r.status != 0 && want) {
            List<Scanner> all;
            synchronized (mLock) {
                mScanning = false;
                all = new ArrayList<>(mScanners.values());
            }
            for (Scanner s : all) {
                try {
                    s.callback.onScanManagerErrorCallback(ScanCallback.SCAN_FAILED_INTERNAL_ERROR);
                } catch (RemoteException ignored) {
                    // Gone.
                }
                remove(s.id);
            }
        }
    }

    private void remove(int id) {
        Scanner s;
        synchronized (mLock) {
            s = mScanners.remove(id);
        }
        if (s != null) {
            s.callback.asBinder().unlinkToDeath(s, 0);
            mHandler.post(this::update);
        }
    }

    private void onEvent(BluetoothWire.Event e) {
        if (e.kind != BluetoothWire.EV_ADVERTISEMENT) {
            return;
        }
        BluetoothDevice device = BluetoothRadio.device(e.address, e.random);
        int eventType = 0x10 /* legacy */ | (e.connectable ? 0x03 /* connectable, scannable */ : 0);
        ScanResult r = new ScanResult(device, eventType, BluetoothDevice.PHY_LE_1M,
                ScanResult.PHY_UNUSED, ScanResult.SID_NOT_PRESENT,
                e.txPower == Short.MIN_VALUE ? ScanResult.TX_POWER_NOT_PRESENT : e.txPower,
                e.rssi, ScanResult.PERIODIC_INTERVAL_NOT_PRESENT,
                ScanRecord.parseFromBytes(BluetoothWire.scanRecord(e.record)),
                SystemClock.elapsedRealtimeNanos());
        List<Scanner> now = new ArrayList<>();
        List<Scanner> batched = new ArrayList<>();
        synchronized (mLock) {
            if (mSeen.size() > 4096) {
                mSeen.clear();
            }
            mSeen.add(device.getAddress());
            for (Scanner s : mScanners.values()) {
                if (!s.matches(r) || !mRadio.mayReceiveScanResults(s.uid)) {
                    continue;
                }
                int type = s.settings != null ? s.settings.getCallbackType()
                        : ScanSettings.CALLBACK_TYPE_ALL_MATCHES;
                if ((type & ScanSettings.CALLBACK_TYPE_ALL_MATCHES) == 0
                        && (type & ScanSettings.CALLBACK_TYPE_FIRST_MATCH) != 0
                        && !s.matched.add(device.getAddress())) {
                    continue;
                }
                if (s.settings != null && s.settings.getReportDelayMillis() > 0) {
                    // The latest result of each device in a batch.
                    s.batch.removeIf(x -> x.getDevice().equals(device));
                    s.batch.add(r);
                    batched.add(s);
                } else {
                    now.add(s);
                }
            }
        }
        for (Scanner s : now) {
            try {
                s.callback.onScanResult(r);
            } catch (RemoteException ex) {
                remove(s.id);
            }
        }
    }

    @Override
    public void registerAndStartScan(IScannerCallback callback, ScanSettings settings,
            List<ScanFilter> filters, WorkSource workSource, AttributionSource source) {
        mRadio.enforceScan("registerAndStartScan");
        int uid = Binder.getCallingUid();
        Scanner s;
        synchronized (mLock) {
            s = new Scanner(mNextId++, uid, callback, settings, filters);
            mScanners.put(s.id, s);
        }
        try {
            callback.asBinder().linkToDeath(s, 0);
            callback.onScannerRegistered(0, s.id);
        } catch (RemoteException e) {
            remove(s.id);
            return;
        }
        if (settings != null && settings.getReportDelayMillis() > 0) {
            long delay = settings.getReportDelayMillis();
            Runnable[] tick = new Runnable[1];
            tick[0] = () -> {
                boolean alive;
                synchronized (mLock) {
                    alive = mScanners.get(s.id) == s;
                }
                if (alive) {
                    s.flush();
                    mHandler.postDelayed(tick[0], delay);
                }
            };
            mHandler.postDelayed(tick[0], delay);
        }
        Slog.i(TAG, "scanner " + s.id + " of uid " + uid + " started ("
                + s.filters.size() + " filters)");
        mHandler.post(this::update);
    }

    @Override
    public void stopScan(int scannerId, AttributionSource source) {
        remove(scannerId);
    }

    @Override
    public void unregisterScanner(int scannerId, AttributionSource source) {
        remove(scannerId);
    }

    @Override
    public void flushPendingBatchResults(int scannerId, AttributionSource source) {
        Scanner s;
        synchronized (mLock) {
            s = mScanners.get(scannerId);
        }
        if (s != null) {
            mHandler.post(s::flush);
        }
    }

    @Override
    public int numHwTrackFiltersAvailable(AttributionSource source) {
        return 0;
    }

    /** The scanners now (tests, dumps). */
    Map<Integer, Integer> scanners() {
        Map<Integer, Integer> m = new LinkedHashMap<>();
        synchronized (mLock) {
            for (Scanner s : mScanners.values()) {
                m.put(s.id, s.uid);
            }
        }
        return m;
    }
}
