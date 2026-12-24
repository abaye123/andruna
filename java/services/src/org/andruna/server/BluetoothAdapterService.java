package org.andruna.server;

import android.bluetooth.BluetoothAdapter;
import android.bluetooth.BluetoothDevice;
import android.bluetooth.BluetoothProfile;
import android.bluetooth.BluetoothStatusCodes;
import android.bluetooth.IBluetooth;
import android.bluetooth.IBluetoothProfileCallback;
import android.bluetooth.IBluetoothSocketManager;
import android.content.AttributionSource;
import android.os.Binder;
import android.os.Build;
import android.os.IBinder;
import android.os.Parcel;
import android.os.ParcelUuid;
import android.os.RemoteException;

import org.andruna.server.gen.UnsupportedIBluetooth;

import java.util.ArrayList;
import java.util.Collections;
import java.util.List;

/**
 * The adapter's service (IBluetooth, ADR 0135), which {@code
 * bluetooth_manager} hands to {@code BluetoothAdapter}: the devices paired
 * with Windows, their names, types and classes, the audio profiles, the LE
 * scanner and GATT client services, and classic discovery, pairing and
 * RFCOMM sockets (ADR 0268).
 *
 * <p>Not supported, answered as by an adapter without them: profiles other
 * than A2DP and headset ({@link BluetoothAudioProfiles}), LE advertising
 * and L2CAP sockets (docs/plan/quality-debt.md).
 */
public final class BluetoothAdapterService extends UnsupportedIBluetooth {
    static final String NAME = "bluetooth";

    private final BluetoothRadio mRadio;
    private final BluetoothScanService mScan;
    private final BluetoothGattClientService mGatt;
    private final BluetoothAudioProfiles mAudio;
    private final BluetoothDevices mDevices;
    private final BluetoothSockets mSockets;
    private final Coverage mCoverage;

    public BluetoothAdapterService(BluetoothRadio radio, BluetoothScanService scan,
            BluetoothGattClientService gatt) {
        mRadio = radio;
        mScan = scan;
        mGatt = gatt;
        mAudio = new BluetoothAudioProfiles(radio, this::bonded);
        mDevices = new BluetoothDevices(radio, this::forgetBonded);
        mSockets = new BluetoothSockets(radio);
        mCoverage = new Coverage(NAME, getClass(), IBluetooth.Stub.class);
    }

    /** Sends the broadcasts about devices. */
    void setBroadcaster(BluetoothDevices.Broadcaster b) {
        mDevices.setBroadcaster(b);
    }

    private static long address(BluetoothDevice device) {
        return device != null ? BluetoothWire.parseAddress(device.getAddress()) : -1;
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

    /** How long a list of paired devices is reused (Windows takes seconds). */
    private static final long BONDED_TTL_MS = 5_000;
    private List<BluetoothWire.Bonded> mBonded;
    private long mBondedAt;
    /** Counts the times the list was given up, so that no older one is kept. */
    private int mBondedChanges;

    private synchronized void forgetBonded() {
        mBonded = null;
        mBondedChanges++;
    }

    /** The devices paired with Windows (empty when sysd cannot say). */
    private List<BluetoothWire.Bonded> bonded() {
        int changes;
        synchronized (this) {
            changes = mBondedChanges;
            if (mBonded != null
                    && android.os.SystemClock.elapsedRealtime() - mBondedAt < BONDED_TTL_MS) {
                return mBonded;
            }
        }
        int uid = Binder.getCallingUid();
        BluetoothWire.Response r = mRadio.ask(uid, mRadio.packageOf(uid),
                BluetoothWire.OP_BONDED, BluetoothWire.bonded());
        if (r.status != 0 || r.bonded == null) {
            return Collections.emptyList();
        }
        synchronized (this) {
            if (changes == mBondedChanges) {
                mBonded = r.bonded;
                mBondedAt = android.os.SystemClock.elapsedRealtime();
            }
        }
        return r.bonded;
    }

    private BluetoothWire.Bonded bondedOf(BluetoothDevice device) {
        if (device == null) {
            return null;
        }
        long a = address(device);
        for (BluetoothWire.Bonded b : bonded()) {
            if (b.address == a) {
                return b;
            }
        }
        return null;
    }

    @Override
    public List<BluetoothDevice> getBondedDevices(AttributionSource source) {
        mRadio.enforceConnect("getBondedDevices");
        List<BluetoothDevice> out = new ArrayList<>();
        for (BluetoothWire.Bonded b : bonded()) {
            out.add(BluetoothRadio.device(b.address, false));
        }
        return out;
    }

    @Override
    public int getBondState(BluetoothDevice device, AttributionSource source) {
        mRadio.enforceConnect("getBondState");
        if (mDevices.bonding(address(device))) {
            return BluetoothDevice.BOND_BONDING;
        }
        return bondedOf(device) != null ? BluetoothDevice.BOND_BONDED : BluetoothDevice.BOND_NONE;
    }

    @Override
    public String getRemoteName(BluetoothDevice device, AttributionSource source) {
        mRadio.enforceConnect("getRemoteName");
        BluetoothWire.Bonded b = bondedOf(device);
        if (b != null) {
            return b.name;
        }
        BluetoothWire.Event f = mDevices.found(address(device));
        return f != null && !f.name.isEmpty() ? f.name : null;
    }

    @Override
    public String getRemoteAlias(BluetoothDevice device, AttributionSource source) {
        return getRemoteName(device, source);
    }

    @Override
    public int getRemoteType(BluetoothDevice device, AttributionSource source) {
        mRadio.enforceConnect("getRemoteType");
        BluetoothWire.Bonded b = bondedOf(device);
        if (b == null) {
            if (mDevices.found(address(device)) != null) {
                return BluetoothDevice.DEVICE_TYPE_CLASSIC;
            }
            // Seen in a scan: an LE device.
            return mScan.seen(device) ? BluetoothDevice.DEVICE_TYPE_LE
                    : BluetoothDevice.DEVICE_TYPE_UNKNOWN;
        }
        return b.lowEnergy ? BluetoothDevice.DEVICE_TYPE_LE : BluetoothDevice.DEVICE_TYPE_CLASSIC;
    }

    @Override
    public int getRemoteClass(BluetoothDevice device, AttributionSource source) {
        mRadio.enforceConnect("getRemoteClass");
        BluetoothWire.Bonded b = bondedOf(device);
        if (b != null) {
            return b.classOfDevice;
        }
        BluetoothWire.Event f = mDevices.found(address(device));
        return f != null ? f.classOfDevice : 0;
    }

    @Override
    public List<ParcelUuid> getRemoteUuids(BluetoothDevice device, AttributionSource source) {
        mRadio.enforceConnect("getRemoteUuids");
        long a = address(device);
        return a < 0 ? new ArrayList<>() : mDevices.uuids(a, bondedOf(device) != null);
    }

    @Override
    public boolean fetchRemoteUuids(BluetoothDevice device, int transport,
            AttributionSource source) {
        mRadio.enforceConnect("fetchRemoteUuids");
        long a = address(device);
        return a >= 0 && transport != BluetoothDevice.TRANSPORT_LE && mDevices.fetchUuids(a);
    }

    @Override
    public boolean fetchRemoteUuidsWithSdp(BluetoothDevice device, int transport,
            AttributionSource source) {
        return fetchRemoteUuids(device, transport, source);
    }

    @Override
    public IBluetoothSocketManager getSocketManager() {
        return mSockets;
    }

    @Override
    public List<ParcelUuid> getUuids(AttributionSource source) {
        mRadio.enforceConnect("getUuids");
        return new ArrayList<>();
    }

    @Override
    public int getConnectionState(BluetoothDevice device, AttributionSource source) {
        mRadio.enforceConnect("getConnectionState");
        BluetoothWire.Bonded b = bondedOf(device);
        // BluetoothDevice's CONNECTION_STATE_* bits: 0 none, 1 connected.
        return (b != null && b.connected) || mGatt.connectedTo(device) ? 1 : 0;
    }

    @Override
    public boolean isConnected(BluetoothDevice device, AttributionSource source, int transport) {
        return getConnectionState(device, source) != 0;
    }

    @Override
    public int getScanMode(AttributionSource source) {
        mRadio.enforceScan("getScanMode");
        return BluetoothAdapter.SCAN_MODE_CONNECTABLE;
    }

    @Override
    public boolean startDiscovery(AttributionSource source) {
        mRadio.enforceScan("startDiscovery");
        return mDevices.start();
    }

    @Override
    public boolean cancelDiscovery(AttributionSource source) {
        mRadio.enforceScan("cancelDiscovery");
        if (!mRadio.on()) {
            return false;
        }
        mDevices.cancel();
        return true;
    }

    @Override
    public boolean isDiscovering(AttributionSource source) {
        mRadio.enforceScan("isDiscovering");
        return mDevices.discovering();
    }

    @Override
    public long getDiscoveryEndMillis(AttributionSource source) {
        mRadio.enforceConnect("getDiscoveryEndMillis");
        return mDevices.discoveryEnd();
    }

    @Override
    public int getAdapterConnectionState() {
        return BluetoothAdapter.STATE_DISCONNECTED;
    }

    @Override
    public int getProfileConnectionState(int profile, AttributionSource source) {
        // Android asks apps targeting API 34 or later for BLUETOOTH_CONNECT.
        if (mRadio.targetSdk(Binder.getCallingUid()) >= Build.VERSION_CODES.UPSIDE_DOWN_CAKE) {
            mRadio.enforceConnect("getProfileConnectionState");
        }
        return mAudio.connected(profile) ? BluetoothProfile.STATE_CONNECTED
                : BluetoothProfile.STATE_DISCONNECTED;
    }

    @Override
    public void getProfileOneway(int profile, IBluetoothProfileCallback callback) {
        // As Android: no reply for a profile the device does not have.
        IBinder service = mAudio.service(profile);
        if (service == null || callback == null) {
            return;
        }
        try {
            callback.getProfileReply(service);
        } catch (RemoteException ignored) {
            // The app is gone.
        }
    }

    @Override
    public boolean createBond(BluetoothDevice device, int transport, AttributionSource source) {
        mRadio.enforceConnect("createBond");
        long a = address(device);
        // As Android: false for a device that is paired already.
        return a >= 0 && mRadio.on() && bondedOf(device) == null && mDevices.bond(a);
    }

    @Override
    public int[] getSupportedProfiles(AttributionSource source) {
        return new int[] {BluetoothProfile.HEADSET, BluetoothProfile.A2DP};
    }

    @Override
    public int getBatteryLevel(BluetoothDevice device, AttributionSource source) {
        return BluetoothDevice.BATTERY_LEVEL_UNKNOWN;
    }

    @Override
    public int getMaxConnectedAudioDevices(AttributionSource source) {
        return 1;
    }

    @Override
    public List<BluetoothDevice> getMostRecentlyConnectedDevices(AttributionSource source) {
        return new ArrayList<>();
    }

    @Override
    public List<BluetoothDevice> getActiveDevices(int profile, AttributionSource source) {
        return new ArrayList<>();
    }

    @Override
    public boolean isMultiAdvertisementSupported() {
        return false;
    }

    @Override
    public boolean isOffloadedFilteringSupported() {
        return false;
    }

    @Override
    public boolean isOffloadedScanBatchingSupported() {
        return false;
    }

    @Override
    public boolean isLe2MPhySupported() {
        return false;
    }

    @Override
    public boolean isLeCodedPhySupported() {
        return false;
    }

    @Override
    public boolean isLeExtendedAdvertisingSupported() {
        return false;
    }

    @Override
    public boolean isLePeriodicAdvertisingSupported() {
        return false;
    }

    @Override
    public boolean isLeAudioSupported() {
        return false;
    }

    @Override
    public int getLeMaximumAdvertisingDataLength() {
        return 31;
    }

    @Override
    public int isDistanceMeasurementSupported(AttributionSource source) {
        return BluetoothStatusCodes.FEATURE_NOT_SUPPORTED;
    }

    @Override
    public IBinder getBluetoothGatt() {
        return mGatt;
    }

    @Override
    public IBinder getBluetoothScan() {
        return mScan;
    }
}
