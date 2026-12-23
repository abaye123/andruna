package org.andruna.server;

import android.bluetooth.BluetoothDevice;
import android.bluetooth.BluetoothGatt;
import android.bluetooth.BluetoothGattCharacteristic;
import android.bluetooth.BluetoothGattDescriptor;
import android.bluetooth.BluetoothGattService;
import android.bluetooth.BluetoothProfile;
import android.bluetooth.BluetoothStatusCodes;
import android.bluetooth.IBluetoothGatt;
import android.bluetooth.IBluetoothGattCallback;
import android.bluetooth.IBluetoothGattServerCallback;
import android.content.AttributionSource;
import android.os.Binder;
import android.os.IBinder;
import android.os.Parcel;
import android.os.ParcelUuid;
import android.os.RemoteException;
import android.util.Slog;

import org.andruna.server.gen.UnsupportedIBluetoothGatt;

import java.util.ArrayList;
import java.util.HashMap;
import java.util.List;
import java.util.Map;
import java.util.UUID;
import java.util.concurrent.ExecutorService;
import java.util.concurrent.Executors;
import java.util.concurrent.atomic.AtomicInteger;

/**
 * The GATT client (IBluetoothGatt, ADR 0135): {@code connectGatt},
 * service discovery, reads and writes of characteristics and descriptors,
 * notifications and indications, the MTU, on sysd's connection to the
 * device (Windows' {@code GattSession}). Attributes are named by their
 * handles, as on Android. Each client's operations run in order on a
 * thread of its own; results come back through the client's callback.
 *
 * <p>A connection that does not come up within {@link #CONNECT_TIMEOUT_MS}
 * reports {@code GATT_ERROR} (133), as Android's does. Not supported: the
 * GATT server role (its calls fail), PHY changes (reads report LE 1M), reliable writes,
 * the remote RSSI, connection priority (accepted, no change).
 */
public final class BluetoothGattClientService extends UnsupportedIBluetoothGatt {
    private static final String TAG = "AndrunaBluetooth";
    static final String NAME = "bluetooth_gatt";
    static final long CONNECT_TIMEOUT_MS = 30_000;
    /** Android's GATT_ERROR, what apps see for a failed connection. */
    static final int GATT_ERROR = 133;

    private final BluetoothRadio mRadio;
    private final Coverage mCoverage;
    private final AtomicInteger mNextConn = new AtomicInteger(1);
    private final Object mLock = new Object();
    /** Clients by their callback's binder. */
    private final Map<IBinder, Client> mClients = new HashMap<>();

    private final class Client implements IBinder.DeathRecipient {
        final int conn = mNextConn.getAndIncrement();
        final int uid;
        final String pkg;
        final IBluetoothGattCallback callback;
        final ExecutorService queue = Executors.newSingleThreadExecutor();
        BluetoothDevice device;
        volatile boolean connected;
        volatile boolean wanted;

        Client(int uid, IBluetoothGattCallback callback) {
            this.uid = uid;
            this.pkg = mRadio.packageOf(uid);
            this.callback = callback;
        }

        @Override
        public void binderDied() {
            unregister(callback);
        }

        BluetoothWire.Response ask(int op, byte[] request) {
            return mRadio.ask(uid, pkg, op, request);
        }
    }

    public BluetoothGattClientService(BluetoothRadio radio) {
        mRadio = radio;
        mCoverage = new Coverage(NAME, getClass(), IBluetoothGatt.Stub.class);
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

    boolean connectedTo(BluetoothDevice d) {
        synchronized (mLock) {
            for (Client c : mClients.values()) {
                if (c.connected && c.device != null && c.device.equals(d)) {
                    return true;
                }
            }
        }
        return false;
    }

    private Client client(IBluetoothGattCallback cb) {
        synchronized (mLock) {
            return cb != null ? mClients.get(cb.asBinder()) : null;
        }
    }

    private Client clientOfConn(int conn) {
        synchronized (mLock) {
            for (Client c : mClients.values()) {
                if (c.conn == conn) {
                    return c;
                }
            }
        }
        return null;
    }

    private void onEvent(BluetoothWire.Event e) {
        if (e.kind == BluetoothWire.EV_CONNECTION) {
            Client c = clientOfConn(e.conn);
            if (c == null || c.device == null || c.connected == e.connected) {
                return;
            }
            c.connected = e.connected;
            Slog.i(TAG, "GATT " + c.conn + " " + (e.connected ? "connected" : "disconnected"));
            try {
                c.callback.onClientConnectionState(BluetoothGatt.GATT_SUCCESS, e.connected,
                        c.device);
            } catch (RemoteException ex) {
                unregister(c.callback);
            }
        } else if (e.kind == BluetoothWire.EV_VALUE) {
            Client c = clientOfConn(e.conn);
            if (c == null || c.device == null) {
                return;
            }
            try {
                c.callback.onNotify(c.device, e.handle, e.value);
            } catch (RemoteException ex) {
                unregister(c.callback);
            }
        }
    }

    @Override
    public void registerClient(ParcelUuid appId, IBluetoothGattCallback callback,
            boolean eattSupport, int transport, AttributionSource source) {
        mRadio.enforceConnect("registerClient");
        Client c = new Client(Binder.getCallingUid(), callback);
        synchronized (mLock) {
            mClients.put(callback.asBinder(), c);
        }
        try {
            callback.asBinder().linkToDeath(c, 0);
            callback.onClientRegistered(BluetoothGatt.GATT_SUCCESS);
        } catch (RemoteException e) {
            unregister(callback);
        }
    }

    @Override
    public void unregisterClient(IBluetoothGattCallback callback, AttributionSource source) {
        unregister(callback);
    }

    /**
     * There is no GATT server, and each of its calls fails at once.
     * {@code openGattServer} waits for this answer on the app's thread, 10 s
     * without one. Android's client hands the server out with any status, so
     * the app learns of the failure when it adds a service.
     */
    @Override
    public void registerServer(IBluetoothGattServerCallback callback, boolean eattSupport,
            int transport, AttributionSource source) throws RemoteException {
        mRadio.enforceConnect("registerServer");
        callback.onServerRegistered(BluetoothGatt.GATT_FAILURE);
    }

    @Override
    public void addService(IBluetoothGattServerCallback callback, BluetoothGattService service,
            AttributionSource source) throws RemoteException {
        mRadio.enforceConnect("addService");
        callback.onServiceAdded(BluetoothGatt.GATT_FAILURE, service);
    }

    @Override
    public void serverConnect(IBluetoothGattServerCallback callback, BluetoothDevice device,
            int addressType, boolean isDirect, int transport, AttributionSource source)
            throws RemoteException {
        mRadio.enforceConnect("serverConnect");
        callback.onServerConnectionState(BluetoothGatt.GATT_FAILURE, false, device);
    }

    private void unregister(IBluetoothGattCallback callback) {
        Client c;
        synchronized (mLock) {
            c = callback != null ? mClients.remove(callback.asBinder()) : null;
        }
        if (c == null) {
            return;
        }
        callback.asBinder().unlinkToDeath(c, 0);
        c.queue.execute(() -> c.ask(BluetoothWire.OP_DISCONNECT,
                BluetoothWire.disconnect(c.conn)));
        c.queue.shutdown();
    }

    @Override
    public void clientConnect(IBluetoothGattCallback callback, BluetoothDevice device,
            int addressType, boolean isDirect, int transport, boolean opportunistic,
            boolean isAutoMtuEnabled, AttributionSource source) {
        mRadio.enforceConnect("clientConnect");
        Client c = client(callback);
        if (c == null || device == null) {
            return;
        }
        long address = BluetoothWire.parseAddress(device.getAddress());
        boolean random = addressType == BluetoothDevice.ADDRESS_TYPE_RANDOM
                || device.getAddressType() == BluetoothDevice.ADDRESS_TYPE_RANDOM;
        c.device = device;
        c.wanted = true;
        c.queue.execute(() -> {
            BluetoothWire.Response r = c.ask(BluetoothWire.OP_CONNECT,
                    BluetoothWire.connect(c.conn, address, random));
            if (r.status != 0) {
                fail(c);
                return;
            }
            long end = System.currentTimeMillis() + CONNECT_TIMEOUT_MS;
            while (!c.connected && c.wanted && System.currentTimeMillis() < end) {
                try {
                    Thread.sleep(50);
                } catch (InterruptedException e) {
                    return;
                }
            }
            if (!c.connected && c.wanted) {
                c.ask(BluetoothWire.OP_DISCONNECT, BluetoothWire.disconnect(c.conn));
                fail(c);
            }
        });
    }

    private void fail(Client c) {
        Slog.i(TAG, "GATT " + c.conn + ": no connection to " + c.device);
        try {
            c.callback.onClientConnectionState(GATT_ERROR, false, c.device);
        } catch (RemoteException e) {
            unregister(c.callback);
        }
    }

    @Override
    public void clientDisconnect(IBluetoothGattCallback callback, BluetoothDevice device,
            AttributionSource source) {
        mRadio.enforceConnect("clientDisconnect");
        Client c = client(callback);
        if (c == null) {
            return;
        }
        c.wanted = false;
        c.queue.execute(() -> {
            c.ask(BluetoothWire.OP_DISCONNECT, BluetoothWire.disconnect(c.conn));
            if (c.connected) {
                c.connected = false;
                try {
                    c.callback.onClientConnectionState(BluetoothGatt.GATT_SUCCESS, false,
                            c.device);
                } catch (RemoteException e) {
                    unregister(c.callback);
                }
            }
        });
    }

    @Override
    public void discoverServices(IBluetoothGattCallback callback, BluetoothDevice device,
            AttributionSource source) {
        mRadio.enforceConnect("discoverServices");
        Client c = client(callback);
        if (c == null) {
            return;
        }
        c.queue.execute(() -> {
            BluetoothWire.Response r = c.ask(BluetoothWire.OP_DISCOVER,
                    BluetoothWire.discover(c.conn));
            List<BluetoothGattService> services = new ArrayList<>();
            if (r.status == 0 && r.services != null) {
                for (BluetoothWire.Service s : r.services) {
                    BluetoothGattService gs = new BluetoothGattService(UUID.fromString(s.uuid),
                            s.handle, BluetoothGattService.SERVICE_TYPE_PRIMARY);
                    for (BluetoothWire.Characteristic ch : s.characteristics) {
                        BluetoothGattCharacteristic gc = new BluetoothGattCharacteristic(
                                UUID.fromString(ch.uuid), ch.handle, ch.properties, 0);
                        for (BluetoothWire.Descriptor d : ch.descriptors) {
                            gc.addDescriptor(new BluetoothGattDescriptor(
                                    UUID.fromString(d.uuid), d.handle, 0));
                        }
                        gs.addCharacteristic(gc);
                    }
                    services.add(gs);
                }
            }
            try {
                c.callback.onSearchComplete(c.device, services,
                        r.status == 0 ? BluetoothGatt.GATT_SUCCESS : BluetoothGatt.GATT_FAILURE);
            } catch (RemoteException e) {
                unregister(c.callback);
            }
        });
    }

    private interface ReadResult {
        void deliver(BluetoothDevice d, int status, int handle, byte[] value)
                throws RemoteException;
    }

    private void read(IBluetoothGattCallback callback, int handle, boolean descriptor) {
        Client c = client(callback);
        if (c == null) {
            return;
        }
        ReadResult out = descriptor ? callback::onDescriptorRead : callback::onCharacteristicRead;
        c.queue.execute(() -> {
            BluetoothWire.Response r = c.ask(BluetoothWire.OP_READ,
                    BluetoothWire.read(c.conn, handle));
            int status = r.status == 0 ? r.gattStatus : BluetoothGatt.GATT_FAILURE;
            try {
                out.deliver(c.device, status, handle,
                        r.value != null ? r.value : new byte[0]);
            } catch (RemoteException e) {
                unregister(callback);
            }
        });
    }

    private int write(IBluetoothGattCallback callback, int handle, boolean descriptor,
            boolean withResponse, byte[] value) {
        Client c = client(callback);
        if (c == null || !c.connected) {
            return BluetoothStatusCodes.ERROR_DEVICE_NOT_CONNECTED;
        }
        byte[] v = value != null ? value : new byte[0];
        ReadResult out = descriptor ? callback::onDescriptorWrite
                : callback::onCharacteristicWrite;
        c.queue.execute(() -> {
            BluetoothWire.Response r = c.ask(BluetoothWire.OP_WRITE,
                    BluetoothWire.write(c.conn, handle, withResponse, v));
            int status = r.status == 0 ? r.gattStatus : BluetoothGatt.GATT_FAILURE;
            try {
                out.deliver(c.device, status, handle, v);
            } catch (RemoteException e) {
                unregister(callback);
            }
        });
        return BluetoothStatusCodes.SUCCESS;
    }

    @Override
    public void readCharacteristic(IBluetoothGattCallback callback, BluetoothDevice device,
            int handle, int authReq, AttributionSource source) {
        mRadio.enforceConnect("readCharacteristic");
        read(callback, handle, false);
    }

    @Override
    public void readDescriptor(IBluetoothGattCallback callback, BluetoothDevice device,
            int handle, int authReq, AttributionSource source) {
        mRadio.enforceConnect("readDescriptor");
        read(callback, handle, true);
    }

    @Override
    public int writeCharacteristic(IBluetoothGattCallback callback, BluetoothDevice device,
            int handle, int writeType, int authReq, byte[] value, AttributionSource source) {
        mRadio.enforceConnect("writeCharacteristic");
        return write(callback, handle, false,
                writeType != BluetoothGattCharacteristic.WRITE_TYPE_NO_RESPONSE, value);
    }

    @Override
    public int writeDescriptor(IBluetoothGattCallback callback, BluetoothDevice device,
            int handle, int authReq, byte[] value, AttributionSource source) {
        mRadio.enforceConnect("writeDescriptor");
        // A Client Characteristic Configuration write turns notifications
        // on or off in sysd (Windows writes it itself).
        return write(callback, handle, true, true, value);
    }

    @Override
    public void registerForNotification(IBluetoothGattCallback callback, BluetoothDevice device,
            int handle, boolean enable, AttributionSource source) {
        // Android's stack only routes the characteristic's notifications to
        // the client here; the app's CCCD write starts them (sysd).
        mRadio.enforceConnect("registerForNotification");
    }

    @Override
    public void configureMTU(IBluetoothGattCallback callback, BluetoothDevice device, int mtu,
            AttributionSource source) {
        mRadio.enforceConnect("configureMTU");
        Client c = client(callback);
        if (c == null) {
            return;
        }
        c.queue.execute(() -> {
            // Windows negotiates the MTU itself: its value is the answer.
            BluetoothWire.Response r = c.ask(BluetoothWire.OP_MTU, BluetoothWire.mtu(c.conn));
            try {
                c.callback.onConfigureMTU(c.device, r.status == 0 ? r.mtu : 23,
                        r.status == 0 ? BluetoothGatt.GATT_SUCCESS : BluetoothGatt.GATT_FAILURE);
            } catch (RemoteException e) {
                unregister(c.callback);
            }
        });
    }

    @Override
    public void clientReadPhy(IBluetoothGattCallback callback, BluetoothDevice device,
            AttributionSource source) {
        mRadio.enforceConnect("clientReadPhy");
        try {
            callback.onPhyRead(device, BluetoothDevice.PHY_LE_1M, BluetoothDevice.PHY_LE_1M,
                    BluetoothGatt.GATT_SUCCESS);
        } catch (RemoteException ignored) {
            // Gone.
        }
    }

    @Override
    public void clientSetPreferredPhy(IBluetoothGattCallback callback, BluetoothDevice device,
            int txPhy, int rxPhy, int phyOptions, AttributionSource source) {
        mRadio.enforceConnect("clientSetPreferredPhy");
        try {
            callback.onPhyUpdate(device, BluetoothDevice.PHY_LE_1M, BluetoothDevice.PHY_LE_1M,
                    BluetoothGatt.GATT_SUCCESS);
        } catch (RemoteException ignored) {
            // Gone.
        }
    }

    @Override
    public void connectionParameterUpdate(IBluetoothGattCallback callback,
            BluetoothDevice device, int connectionPriority, AttributionSource source) {
        mRadio.enforceConnect("connectionParameterUpdate");
    }

    @Override
    public void refreshDevice(IBluetoothGattCallback callback, BluetoothDevice device,
            AttributionSource source) {
        // Discovery always reads the device (no cache).
        mRadio.enforceConnect("refreshDevice");
    }

    @Override
    public boolean readRemoteRssi(IBluetoothGattCallback callback, BluetoothDevice device,
            AttributionSource source) {
        mRadio.enforceConnect("readRemoteRssi");
        return false;
    }

    @Override
    public List<BluetoothDevice> getDevicesMatchingConnectionStates(int[] states,
            AttributionSource source) {
        mRadio.enforceConnect("getDevicesMatchingConnectionStates");
        List<BluetoothDevice> out = new ArrayList<>();
        boolean wantConnected = false;
        for (int s : states != null ? states : new int[0]) {
            wantConnected |= s == BluetoothProfile.STATE_CONNECTED;
        }
        if (wantConnected) {
            synchronized (mLock) {
                for (Client c : mClients.values()) {
                    if (c.connected && c.device != null && !out.contains(c.device)) {
                        out.add(c.device);
                    }
                }
            }
        }
        return out;
    }
}
