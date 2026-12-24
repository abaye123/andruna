package org.andruna.chat;

import android.app.Activity;
import android.bluetooth.BluetoothAdapter;
import android.bluetooth.BluetoothClass;
import android.bluetooth.BluetoothDevice;
import android.bluetooth.BluetoothManager;
import android.bluetooth.BluetoothProfile;
import android.bluetooth.BluetoothServerSocket;
import android.bluetooth.BluetoothSocket;
import android.content.BroadcastReceiver;
import android.content.Context;
import android.content.Intent;
import android.content.IntentFilter;
import android.os.Bundle;
import android.os.ParcelUuid;
import android.os.Parcelable;
import android.util.Log;

import java.io.File;
import java.io.IOException;
import java.io.InputStream;
import java.nio.file.Files;
import java.util.ArrayList;
import java.util.List;
import java.util.TreeSet;
import java.util.UUID;
import java.util.concurrent.CountDownLatch;
import java.util.concurrent.TimeUnit;

/**
 * The app of crates/andruna-sysd/tests/bluetooth_classic.rs (ADR 0268):
 * does what the test writes to files/command ("number word arguments"), and
 * says what came of it as "chat: number result".
 */
public class MainActivity extends Activity {
    private static final String TAG = "ChatTest";

    private BluetoothAdapter mAdapter;
    private volatile BluetoothSocket mSocket;
    private volatile BluetoothServerSocket mServer;

    private static void report(String s) {
        Log.w(TAG, "chat: " + s);
    }

    @Override
    protected void onCreate(Bundle state) {
        super.onCreate(state);
        mAdapter = getSystemService(BluetoothManager.class).getAdapter();
        IntentFilter f = new IntentFilter(BluetoothDevice.ACTION_FOUND);
        f.addAction(BluetoothAdapter.ACTION_DISCOVERY_STARTED);
        f.addAction(BluetoothAdapter.ACTION_DISCOVERY_FINISHED);
        f.addAction(BluetoothDevice.ACTION_BOND_STATE_CHANGED);
        f.addAction(BluetoothDevice.ACTION_UUID);
        registerReceiver(new BroadcastReceiver() {
            @Override
            public void onReceive(Context c, Intent i) {
                report("broadcast " + told(i));
            }
        }, f);
        File command = new File(getFilesDir(), "command");
        new Thread(() -> {
            String last = "";
            report("ready");
            while (true) {
                try {
                    String now = command.exists() ? new String(
                            Files.readAllBytes(command.toPath())) : "";
                    // The last character says that it was written in full.
                    if (now.endsWith(".") && !now.equals(last)) {
                        last = now;
                        String[] w = now.substring(0, now.length() - 1).split(" ");
                        String r;
                        try {
                            r = run(w);
                        } catch (Throwable e) {
                            r = "threw " + e.getClass().getSimpleName();
                            Log.w(TAG, "command failed", e);
                        }
                        report(w[0] + " " + r);
                    }
                    Thread.sleep(50);
                } catch (Exception e) {
                    report("failed " + e);
                    return;
                }
            }
        }, "commands").start();
    }

    private static String told(Intent i) {
        BluetoothDevice d = i.getParcelableExtra(BluetoothDevice.EXTRA_DEVICE);
        switch (i.getAction()) {
            case BluetoothDevice.ACTION_FOUND: {
                BluetoothClass c = i.getParcelableExtra(BluetoothDevice.EXTRA_CLASS);
                return "found " + d.getAddress() + " " + i.getStringExtra(
                        BluetoothDevice.EXTRA_NAME) + " " + Integer.toHexString(
                        c.getDeviceClass()) + " " + i.getShortExtra(BluetoothDevice.EXTRA_RSSI,
                        (short) 0);
            }
            case BluetoothDevice.ACTION_BOND_STATE_CHANGED:
                return "bond " + d.getAddress() + " "
                        + i.getIntExtra(BluetoothDevice.EXTRA_PREVIOUS_BOND_STATE, -1) + "->"
                        + i.getIntExtra(BluetoothDevice.EXTRA_BOND_STATE, -1);
            case BluetoothDevice.ACTION_UUID: {
                Parcelable[] u = i.getParcelableArrayExtra(BluetoothDevice.EXTRA_UUID);
                return "uuids " + d.getAddress() + " " + (u == null ? "none" : u.length);
            }
            default: {
                String a = i.getAction();
                return a.substring(a.lastIndexOf('.') + 1);
            }
        }
    }

    private static String shorts(ParcelUuid[] uuids) {
        TreeSet<String> out = new TreeSet<>();
        for (ParcelUuid u : uuids == null ? new ParcelUuid[0] : uuids) {
            out.add(u.toString().substring(4, 8));
        }
        return out.toString();
    }

    private static String of(BluetoothDevice d) {
        return d.getName() + "/" + d.getAddress() + "/" + d.getType() + "/"
                + Integer.toHexString(d.getBluetoothClass().getDeviceClass()) + "/"
                + d.getBondState() + "/" + shorts(d.getUuids());
    }

    private BluetoothDevice device(String address) {
        return mAdapter.getRemoteDevice(address);
    }

    /** A socket to a service (a UUID) of a device, "secure" or not. */
    private BluetoothSocket socket(String address, String uuid, boolean secure)
            throws IOException {
        UUID u = UUID.fromString(uuid);
        return secure ? device(address).createRfcommSocketToServiceRecord(u)
                : device(address).createInsecureRfcommSocketToServiceRecord(u);
    }

    private static String connected(BluetoothSocket s) {
        return "peer=" + s.getRemoteDevice().getAddress() + " connected=" + s.isConnected()
                + " type=" + s.getConnectionType() + " max=" + s.getMaxReceivePacketSize();
    }

    /** Runs {@code what} on another thread in a moment. */
    private static void soon(AutoCloseable what) {
        new Thread(() -> {
            try {
                Thread.sleep(400);
                what.close();
            } catch (Exception e) {
                report("failed to close " + e);
            }
        }).start();
    }

    private String run(String[] w) throws Exception {
        switch (w[1]) {
            case "bonded": {
                TreeSet<String> out = new TreeSet<>();
                for (BluetoothDevice d : mAdapter.getBondedDevices()) {
                    out.add(of(d));
                }
                return "bonded=" + out;
            }
            case "device":
                return of(device(w[2]));
            case "discover":
                return "started=" + mAdapter.startDiscovery() + " " + mAdapter.isDiscovering();
            case "discover-again": {
                boolean first = mAdapter.startDiscovery();
                mAdapter.cancelDiscovery();
                return "started=" + first + " " + mAdapter.startDiscovery() + " "
                        + mAdapter.isDiscovering();
            }
            case "cancel":
                return "cancelled=" + mAdapter.cancelDiscovery();
            case "bond":
                return "bonding=" + device(w[2]).createBond();
            case "fetch":
                return "asked=" + device(w[2]).fetchUuidsWithSdp();
            case "connect":
                mSocket = socket(w[2], w[3], w[4].equals("secure"));
                try {
                    mSocket.connect();
                } catch (IOException e) {
                    mSocket.close();
                    return "refused " + e.getClass().getSimpleName();
                }
                return connected(mSocket);
            case "connect-channel": {
                // The hidden way to a channel that serial apps fall back to.
                BluetoothDevice d = device(w[2]);
                mSocket = (BluetoothSocket) d.getClass().getMethod("createRfcommSocket", int.class)
                        .invoke(d, Integer.parseInt(w[3]));
                mSocket.connect();
                return connected(mSocket);
            }
            case "connect-close": {
                BluetoothSocket s = socket(w[2], w[3], false);
                soon(s);
                try {
                    s.connect();
                    return "connected";
                } catch (IOException e) {
                    return "ended";
                }
            }
            case "echo": {
                byte[] out = new byte[Integer.parseInt(w[2])];
                for (int i = 0; i < out.length; i++) {
                    out[i] = (byte) (i * 7);
                }
                BluetoothSocket s = mSocket;
                Thread t = new Thread(() -> {
                    try {
                        s.getOutputStream().write(out);
                        s.getOutputStream().flush();
                    } catch (IOException e) {
                        report("failed to write " + e);
                    }
                });
                t.start();
                InputStream in = s.getInputStream();
                int i = 0;
                while (i < out.length) {
                    byte[] b = new byte[5000];
                    int n = in.read(b, 0, Math.min(b.length, out.length - i));
                    if (n <= 0) {
                        return "ended at " + i;
                    }
                    for (int k = 0; k < n; k++, i++) {
                        if (b[k] != out[i]) {
                            return "wrong at " + i;
                        }
                    }
                }
                t.join();
                return "echoed";
            }
            case "read-close": {
                soon(mSocket);
                try {
                    int n = mSocket.getInputStream().read();
                    return "read=" + n;
                } catch (IOException e) {
                    return "ended connected=" + mSocket.isConnected();
                }
            }
            case "read": {
                byte[] b = new byte[64];
                try {
                    int n = mSocket.getInputStream().read(b);
                    return "read=" + (n < 0 ? "end" : new String(b, 0, n));
                } catch (IOException e) {
                    return "read=ended";
                }
            }
            case "write":
                mSocket.getOutputStream().write(w[2].getBytes());
                return "written";
            case "close":
                mSocket.close();
                return "closed";
            case "listen":
                mServer = w[3].equals("secure")
                        ? mAdapter.listenUsingRfcommWithServiceRecord("Chat", UUID.fromString(w[2]))
                        : mAdapter.listenUsingInsecureRfcommWithServiceRecord("Chat",
                                UUID.fromString(w[2]));
                return "listening";
            case "accept":
                try {
                    mSocket = mServer.accept(Integer.parseInt(w[2]));
                    return connected(mSocket);
                } catch (IOException e) {
                    return "nobody";
                }
            case "accept-close":
                soon(mServer);
                try {
                    mServer.accept();
                    return "somebody";
                } catch (IOException e) {
                    return "ended";
                }
            case "profiles":
                return "a2dp=" + profile(BluetoothProfile.A2DP) + " headset="
                        + profile(BluetoothProfile.HEADSET);
            case "die":
                android.os.Process.killProcess(android.os.Process.myPid());
                return "";
            default:
                return "unknown";
        }
    }

    /** The connected devices of a profile, and the state of each paired one. */
    private String profile(int id) throws Exception {
        CountDownLatch got = new CountDownLatch(1);
        BluetoothProfile[] p = new BluetoothProfile[1];
        mAdapter.getProfileProxy(this, new BluetoothProfile.ServiceListener() {
            @Override
            public void onServiceConnected(int profile, BluetoothProfile proxy) {
                p[0] = proxy;
                got.countDown();
            }

            @Override
            public void onServiceDisconnected(int profile) {}
        }, id);
        if (!got.await(20, TimeUnit.SECONDS)) {
            return "none";
        }
        List<String> connected = new ArrayList<>();
        for (BluetoothDevice d : p[0].getConnectedDevices()) {
            connected.add(d.getName());
        }
        TreeSet<String> states = new TreeSet<>();
        for (BluetoothDevice d : mAdapter.getBondedDevices()) {
            states.add(d.getName() + ":" + p[0].getConnectionState(d));
        }
        String r = "" + mAdapter.getProfileConnectionState(id) + connected + states;
        mAdapter.closeProfileProxy(id, p[0]);
        return r.replace(" ", "");
    }
}
