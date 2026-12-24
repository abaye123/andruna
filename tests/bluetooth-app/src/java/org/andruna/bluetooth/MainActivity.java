package org.andruna.bluetooth;

import android.Manifest;
import android.app.Activity;
import android.bluetooth.BluetoothAdapter;
import android.bluetooth.BluetoothDevice;
import android.bluetooth.BluetoothGatt;
import android.bluetooth.BluetoothGattCallback;
import android.bluetooth.BluetoothGattCharacteristic;
import android.bluetooth.BluetoothGattServer;
import android.bluetooth.BluetoothGattServerCallback;
import android.bluetooth.BluetoothGattService;
import android.bluetooth.BluetoothManager;
import android.bluetooth.BluetoothProfile;
import android.bluetooth.le.BluetoothLeScanner;
import android.bluetooth.le.ScanCallback;
import android.bluetooth.le.ScanFilter;
import android.bluetooth.le.ScanResult;
import android.bluetooth.le.ScanSettings;
import android.content.pm.PackageManager;
import android.os.Bundle;
import android.os.SystemClock;
import android.util.Log;

import java.util.ArrayList;
import java.util.Collections;
import java.util.HashMap;
import java.util.List;
import java.util.Map;
import java.util.Set;
import java.util.UUID;
import java.util.concurrent.CountDownLatch;
import java.util.concurrent.TimeUnit;

/**
 * Bluetooth through the platform's APIs (ADR 0135). On start it reports the
 * Bluetooth features and the adapter (null on a PC without a radio), checks
 * that bonded devices and scanning are refused without the permissions,
 * asks for BLUETOOTH_SCAN and BLUETOOTH_CONNECT, then reports the adapter's
 * name and address, the bonded devices, the headphones and speakers among
 * them (the A2DP and headset profiles), that a GATT server's service is
 * refused at once, an 8 s LE scan (devices, the AD
 * structures of one, a scan filtered to that device), and a GATT
 * connection to the first bonded LE device, when there is one: its state,
 * services and, if it has one, the battery level.
 *
 * <p>Each event is logged as a warning ("bluetooth-app: ..."), which
 * sysd's log keeps; crates/andruna-sysd/tests/bluetooth_app.rs answers the
 * permission dialog and reads them.
 */
public class MainActivity extends Activity {
    static final String TAG = "BluetoothApp";
    static final int REQUEST = 3;
    long mStart;

    void report(String what) {
        Log.w(TAG, "bluetooth-app: " + what + " at " + (SystemClock.uptimeMillis() - mStart)
                + " ms");
    }

    BluetoothAdapter adapter() {
        BluetoothManager m = getSystemService(BluetoothManager.class);
        return m != null ? m.getAdapter() : null;
    }

    @Override
    protected void onCreate(Bundle b) {
        super.onCreate(b);
        mStart = SystemClock.uptimeMillis();
        PackageManager pm = getPackageManager();
        report("features bluetooth=" + pm.hasSystemFeature(PackageManager.FEATURE_BLUETOOTH)
                + " le=" + pm.hasSystemFeature(PackageManager.FEATURE_BLUETOOTH_LE));
        // The PC's other hardware (ADR 0138).
        report("hardware pc=" + pm.hasSystemFeature("android.hardware.type.pc")
                + " touchscreen=" + pm.hasSystemFeature(PackageManager.FEATURE_TOUCHSCREEN)
                + " faketouch=" + pm.hasSystemFeature(PackageManager.FEATURE_FAKETOUCH)
                + " microphone=" + pm.hasSystemFeature(PackageManager.FEATURE_MICROPHONE)
                + " gps=" + pm.hasSystemFeature(PackageManager.FEATURE_LOCATION_GPS)
                + " camera=" + pm.hasSystemFeature(PackageManager.FEATURE_CAMERA_ANY));
        BluetoothAdapter a = adapter();
        if (a == null) {
            report("adapter null");
            report("done");
            finish();
            return;
        }
        report("adapter state=" + a.getState() + " enabled=" + a.isEnabled());
        try {
            report("bonded before " + a.getBondedDevices().size());
        } catch (SecurityException e) {
            report("bonded before SecurityException");
        }
        BluetoothLeScanner s = a.getBluetoothLeScanner();
        if (s != null) {
            try {
                s.startScan(new ScanCallback() {});
                report("scan before started");
            } catch (SecurityException e) {
                report("scan before SecurityException");
            }
        } else {
            report("scan before no scanner");
        }
        requestPermissions(new String[] {Manifest.permission.BLUETOOTH_SCAN,
                Manifest.permission.BLUETOOTH_CONNECT}, REQUEST);
    }

    @Override
    public void onRequestPermissionsResult(int code, String[] names, int[] results) {
        StringBuilder s = new StringBuilder("result");
        for (int i = 0; i < names.length; i++) {
            s.append(' ').append(names[i].substring(names[i].lastIndexOf('.') + 1)).append('=')
                    .append(results[i] == PackageManager.PERMISSION_GRANTED ? "granted" : "denied");
        }
        report(s.toString());
        new Thread(this::afterPermissions).start();
    }

    /** The answer to a service that an app wants to offer other devices. */
    void gattServer() {
        CountDownLatch added = new CountDownLatch(1);
        int[] status = {-1};
        long t = SystemClock.elapsedRealtime();
        BluetoothGattServer server = getSystemService(BluetoothManager.class)
                .openGattServer(this, new BluetoothGattServerCallback() {
                    @Override
                    public void onServiceAdded(int s, BluetoothGattService service) {
                        status[0] = s;
                        added.countDown();
                    }
                });
        boolean atOnce = SystemClock.elapsedRealtime() - t < 5_000;
        if (server != null) {
            server.addService(new BluetoothGattService(
                    UUID.fromString("0000180f-0000-1000-8000-00805f9b34fb"),
                    BluetoothGattService.SERVICE_TYPE_PRIMARY));
            try {
                added.await(5, TimeUnit.SECONDS);
            } catch (InterruptedException e) {
                Thread.currentThread().interrupt();
            }
            server.close();
        }
        report("gatt_server at_once=" + atOnce + " added=" + status[0]);
    }

    void afterPermissions() {
        BluetoothAdapter a = adapter();
        try {
            report("name " + (a.getName() != null && !a.getName().isEmpty()) + " address "
                    + a.getAddress());
            List<BluetoothDevice> bonded = new ArrayList<>(a.getBondedDevices());
            report("bonded " + bonded.size());
            BluetoothDevice le = null;
            for (BluetoothDevice d : bonded) {
                if (d.getType() == BluetoothDevice.DEVICE_TYPE_LE && le == null) {
                    le = d;
                }
            }
            profile(a, "a2dp", BluetoothProfile.A2DP, bonded);
            profile(a, "headset", BluetoothProfile.HEADSET, bonded);
            gattServer();
            scan(a);
            if (le != null) {
                gatt(le);
            } else {
                report("gatt no bonded LE device");
            }
        } catch (SecurityException e) {
            report("denied " + e.getMessage());
        }
        report("done");
        finish();
    }

    /** What the profile's proxy says of the bonded devices, as an app for headphones asks. */
    void profile(BluetoothAdapter a, String name, int profile, List<BluetoothDevice> bonded) {
        BluetoothProfile[] proxy = new BluetoothProfile[1];
        CountDownLatch connected = new CountDownLatch(1);
        a.getProfileProxy(this, new BluetoothProfile.ServiceListener() {
            @Override
            public void onServiceConnected(int p, BluetoothProfile b) {
                proxy[0] = b;
                connected.countDown();
            }

            @Override
            public void onServiceDisconnected(int p) {
            }
        }, profile);
        try {
            connected.await(10, TimeUnit.SECONDS);
        } catch (InterruptedException e) {
            Thread.currentThread().interrupt();
        }
        if (proxy[0] == null) {
            report("profile " + name + " no proxy");
            return;
        }
        List<BluetoothDevice> all = proxy[0].getDevicesMatchingConnectionStates(new int[] {
                BluetoothProfile.STATE_CONNECTED, BluetoothProfile.STATE_DISCONNECTED});
        List<BluetoothDevice> on = proxy[0].getConnectedDevices();
        boolean agrees = bonded.containsAll(all) && all.containsAll(on)
                && (a.getProfileConnectionState(profile) == BluetoothProfile.STATE_CONNECTED)
                        == !on.isEmpty();
        for (BluetoothDevice d : all) {
            agrees &= (proxy[0].getConnectionState(d) == BluetoothProfile.STATE_CONNECTED)
                    == on.contains(d);
        }
        report("profile " + name + " devices=" + all.size() + " connected=" + on.size()
                + " agrees=" + agrees);
        a.closeProfileProxy(profile, proxy[0]);
    }

    void scan(BluetoothAdapter a) {
        BluetoothLeScanner s = a.getBluetoothLeScanner();
        Map<String, ScanResult> seen = Collections.synchronizedMap(new HashMap<>());
        int[] failed = {0};
        ScanCallback cb = new ScanCallback() {
            @Override
            public void onScanResult(int type, ScanResult r) {
                seen.put(r.getDevice().getAddress(), r);
            }

            @Override
            public void onScanFailed(int error) {
                failed[0] = error;
            }
        };
        s.startScan(null, new ScanSettings.Builder()
                .setScanMode(ScanSettings.SCAN_MODE_LOW_LATENCY).build(), cb);
        SystemClock.sleep(8000);
        s.stopScan(cb);
        report("scan devices=" + seen.size() + " failed=" + failed[0]);
        ScanResult one = null;
        synchronized (seen) {
            for (ScanResult r : seen.values()) {
                if (one == null || r.getRssi() > one.getRssi()) {
                    one = r;
                }
            }
        }
        if (one == null) {
            return;
        }
        report("scan example rssi=" + one.getRssi() + " record="
                + (one.getScanRecord() != null ? one.getScanRecord().getBytes().length : -1)
                + " connectable=" + one.isConnectable());
        // Filtered to that device: only it arrives.
        String address = one.getDevice().getAddress();
        Set<String> filtered = Collections.synchronizedSet(new java.util.HashSet<>());
        ScanCallback fcb = new ScanCallback() {
            @Override
            public void onScanResult(int type, ScanResult r) {
                filtered.add(r.getDevice().getAddress());
            }
        };
        s.startScan(Collections.singletonList(
                new ScanFilter.Builder().setDeviceAddress(address).build()),
                new ScanSettings.Builder().build(), fcb);
        SystemClock.sleep(5000);
        s.stopScan(fcb);
        report("filtered only=" + (filtered.isEmpty() || filtered.equals(Collections.singleton(
                address))) + " got=" + filtered.contains(address));
    }

    void gatt(BluetoothDevice d) {
        CountDownLatch state = new CountDownLatch(1);
        CountDownLatch services = new CountDownLatch(1);
        CountDownLatch read = new CountDownLatch(1);
        int[] status = {-1};
        boolean[] connected = {false};
        BluetoothGatt g = d.connectGatt(this, false, new BluetoothGattCallback() {
            @Override
            public void onConnectionStateChange(BluetoothGatt gatt, int st, int newState) {
                status[0] = st;
                connected[0] = newState == BluetoothProfile.STATE_CONNECTED;
                state.countDown();
            }

            @Override
            public void onServicesDiscovered(BluetoothGatt gatt, int st) {
                services.countDown();
            }

            @Override
            public void onCharacteristicRead(BluetoothGatt gatt, BluetoothGattCharacteristic c,
                    byte[] value, int st) {
                report("gatt battery status=" + st + " level="
                        + (value.length > 0 ? value[0] & 0xff : -1));
                read.countDown();
            }
        });
        try {
            state.await(40, TimeUnit.SECONDS);
            report("gatt status=" + status[0] + " connected=" + connected[0]);
            if (connected[0]) {
                g.discoverServices();
                services.await(30, TimeUnit.SECONDS);
                List<BluetoothGattService> list = g.getServices();
                report("gatt services=" + list.size());
                BluetoothGattService battery = g.getService(
                        UUID.fromString("0000180f-0000-1000-8000-00805f9b34fb"));
                if (battery != null) {
                    BluetoothGattCharacteristic level = battery.getCharacteristic(
                            UUID.fromString("00002a19-0000-1000-8000-00805f9b34fb"));
                    if (level != null && g.readCharacteristic(level)) {
                        read.await(30, TimeUnit.SECONDS);
                    }
                }
            }
        } catch (InterruptedException e) {
            Thread.currentThread().interrupt();
        }
        g.close();
    }
}
