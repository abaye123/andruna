package org.andruna.server;

import android.bluetooth.BluetoothAdapter;
import android.bluetooth.BluetoothClass;
import android.bluetooth.BluetoothDevice;
import android.content.Intent;
import android.os.Binder;
import android.os.ParcelUuid;

import java.util.ArrayList;
import java.util.HashSet;
import java.util.LinkedHashMap;
import java.util.List;
import java.util.Map;
import java.util.Set;
import java.util.UUID;
import java.util.function.IntPredicate;

/**
 * Classic discovery, pairing and devices' services (ADR 0268), with
 * Android's broadcasts for them. What is found is told to who may scan
 * ({@link BluetoothRadio#mayReceiveScanResults}), the rest to who may
 * connect.
 */
final class BluetoothDevices {
    /** Sends a broadcast to the uids that may have it. */
    interface Broadcaster {
        void send(Intent intent, IntPredicate mayReceive);
    }

    /** About as long as sysd looks for devices. */
    private static final long DISCOVERY_MS = 13_000;
    /** The most devices kept, and services asked for at once. */
    private static final int MAX_FOUND = 256;
    private static final int MAX_ASKED = 8;

    private static final class Oldest<V> extends LinkedHashMap<Long, V> {
        @Override
        protected boolean removeEldestEntry(Map.Entry<Long, V> e) {
            return size() > MAX_FOUND;
        }
    }

    private final BluetoothRadio mRadio;
    private final Runnable mBondsChanged;
    private volatile Broadcaster mBroadcaster;

    /**
     * Held while sysd is asked to start or stop a discovery, so that it hears
     * these in the order they were made. Events never wait for it.
     */
    private final Object mAskLock = new Object();

    // Guarded by this.
    private boolean mDiscovering;
    private long mDiscoveryEnd;
    private final Map<Long, BluetoothWire.Event> mFound = new Oldest<>();
    private final Map<Long, List<ParcelUuid>> mUuids = new Oldest<>();
    private final Set<Long> mAsked = new HashSet<>();
    /** The device being paired, or -1. */
    private long mBonding = -1;
    /** BOND_BONDING was told; a result before that waits. */
    private boolean mBondingTold;
    private Boolean mBondResult;

    /** @param bondsChanged runs when a device was paired */
    BluetoothDevices(BluetoothRadio radio, Runnable bondsChanged) {
        mRadio = radio;
        mBondsChanged = bondsChanged;
        radio.addListener(this::onEvent);
    }

    void setBroadcaster(Broadcaster b) {
        mBroadcaster = b;
    }

    private BluetoothWire.Response ask(int op, byte[] request) {
        int uid = Binder.getCallingUid();
        return mRadio.ask(uid, mRadio.packageOf(uid), op, request);
    }

    private void tell(Intent i, IntPredicate mayReceive) {
        Broadcaster b = mBroadcaster;
        if (b == null) {
            return;
        }
        long ident = Binder.clearCallingIdentity();
        try {
            b.send(i, mayReceive);
        } finally {
            Binder.restoreCallingIdentity(ident);
        }
    }

    // --- discovery -------------------------------------------------------------

    boolean start() {
        synchronized (mAskLock) {
            return startLocked();
        }
    }

    private boolean startLocked() {
        synchronized (this) {
            if (!mRadio.on()) {
                return false;
            }
            if (mDiscovering) {
                return true;
            }
            mDiscovering = true;
            mDiscoveryEnd = System.currentTimeMillis() + DISCOVERY_MS;
            mFound.clear();
            tell(new Intent(BluetoothAdapter.ACTION_DISCOVERY_STARTED), mRadio::mayScan);
        }
        if (ask(BluetoothWire.OP_DISCOVERY, BluetoothWire.discovery(true)).status == 0) {
            return true;
        }
        finished();
        return false;
    }

    void cancel() {
        synchronized (mAskLock) {
            // Ended at once: apps cancel and start again in one go.
            if (discovering()) {
                ask(BluetoothWire.OP_DISCOVERY, BluetoothWire.discovery(false));
                finished();
            }
        }
    }

    synchronized boolean discovering() {
        return mDiscovering;
    }

    /** The end of the discovery that runs or ran last, in wall time. */
    synchronized long discoveryEnd() {
        return mDiscoveryEnd;
    }

    private synchronized void finished() {
        if (mDiscovering) {
            mDiscovering = false;
            tell(new Intent(BluetoothAdapter.ACTION_DISCOVERY_FINISHED), mRadio::mayScan);
        }
    }

    /** What the last discovery heard of a device, or null. */
    synchronized BluetoothWire.Event found(long address) {
        return mFound.get(address);
    }

    // --- pairing ---------------------------------------------------------------

    /** Asks Windows to pair, which asks the user. */
    boolean bond(long address) {
        synchronized (this) {
            if (mBonding != -1) {
                return mBonding == address;
            }
            mBonding = address;
            mBondingTold = false;
            mBondResult = null;
        }
        boolean ok = ask(BluetoothWire.OP_PAIR, BluetoothWire.pair(address)).status == 0;
        synchronized (this) {
            if (!ok) {
                mBonding = -1;
                return false;
            }
            bondState(address, BluetoothDevice.BOND_NONE, BluetoothDevice.BOND_BONDING);
            mBondingTold = true;
            if (mBondResult != null) {
                bonded(address, mBondResult);
            }
            return true;
        }
    }

    synchronized boolean bonding(long address) {
        return mBonding == address;
    }

    private synchronized void bonded(long address, boolean yes) {
        if (address != mBonding) {
            return;
        }
        if (!mBondingTold) {
            mBondResult = yes;
            return;
        }
        mBonding = -1;
        mBondsChanged.run();
        bondState(address, BluetoothDevice.BOND_BONDING,
                yes ? BluetoothDevice.BOND_BONDED : BluetoothDevice.BOND_NONE);
    }

    private void bondState(long address, int before, int now) {
        Intent i = new Intent(BluetoothDevice.ACTION_BOND_STATE_CHANGED);
        i.putExtra(BluetoothDevice.EXTRA_DEVICE, BluetoothRadio.device(address, false));
        i.putExtra(BluetoothDevice.EXTRA_PREVIOUS_BOND_STATE, before);
        i.putExtra(BluetoothDevice.EXTRA_BOND_STATE, now);
        if (now == BluetoothDevice.BOND_NONE) {
            // Windows does not tell a refusal from a device that is away.
            i.putExtra(BluetoothDevice.EXTRA_UNBOND_REASON,
                    BluetoothDevice.UNBOND_REASON_AUTH_FAILED);
        }
        tell(i, mRadio::mayConnect);
    }

    // --- services --------------------------------------------------------------

    private static List<ParcelUuid> parcel(List<UUID> uuids) {
        List<ParcelUuid> out = new ArrayList<>(uuids.size());
        for (UUID u : uuids) {
            out.add(new ParcelUuid(u));
        }
        return out;
    }

    /** What a device answered last or, of a paired one, Windows knows. */
    List<ParcelUuid> uuids(long address, boolean paired) {
        synchronized (this) {
            List<ParcelUuid> l = mUuids.get(address);
            if (l != null) {
                return new ArrayList<>(l);
            }
        }
        if (!paired) {
            return new ArrayList<>();
        }
        BluetoothWire.Response r = ask(BluetoothWire.OP_UUIDS,
                BluetoothWire.uuids(address, false));
        return r.status == 0 ? parcel(r.uuids) : new ArrayList<>();
    }

    /** Asks the device; ACTION_UUID follows. */
    boolean fetchUuids(long address) {
        synchronized (this) {
            if (!mRadio.on() || (!mAsked.contains(address) && mAsked.size() >= MAX_ASKED)) {
                return false;
            }
            if (!mAsked.add(address)) {
                return true;
            }
        }
        if (ask(BluetoothWire.OP_UUIDS, BluetoothWire.uuids(address, true)).status == 0) {
            return true;
        }
        synchronized (this) {
            mAsked.remove(address);
        }
        return false;
    }

    private void fetched(long address, List<UUID> uuids) {
        List<ParcelUuid> l = parcel(uuids);
        synchronized (this) {
            mAsked.remove(address);
            if (!l.isEmpty()) {
                mUuids.put(address, l);
            }
        }
        Intent i = new Intent(BluetoothDevice.ACTION_UUID);
        i.putExtra(BluetoothDevice.EXTRA_DEVICE, BluetoothRadio.device(address, false));
        // As Android: no array when the device did not answer.
        i.putExtra(BluetoothDevice.EXTRA_UUID,
                l.isEmpty() ? null : l.toArray(new ParcelUuid[0]));
        tell(i, mRadio::mayConnect);
    }

    // --- events ----------------------------------------------------------------

    private void onEvent(BluetoothWire.Event e) {
        switch (e.kind) {
            case BluetoothWire.EV_FOUND -> {
                synchronized (this) {
                    if (!mDiscovering) {
                        return;
                    }
                    mFound.put(e.address, e);
                }
                Intent i = new Intent(BluetoothDevice.ACTION_FOUND);
                i.putExtra(BluetoothDevice.EXTRA_DEVICE, BluetoothRadio.device(e.address, false));
                i.putExtra(BluetoothDevice.EXTRA_CLASS, new BluetoothClass(e.classOfDevice));
                i.putExtra(BluetoothDevice.EXTRA_RSSI, (short) e.rssi);
                if (!e.name.isEmpty()) {
                    i.putExtra(BluetoothDevice.EXTRA_NAME, e.name);
                }
                // Of an app before API 31 the second asks for location alone.
                tell(i, uid -> mRadio.mayScan(uid) && mRadio.mayReceiveScanResults(uid));
            }
            case BluetoothWire.EV_DISCOVERY_DONE -> finished();
            case BluetoothWire.EV_BOND -> bonded(e.address, e.bonded);
            case BluetoothWire.EV_UUIDS -> fetched(e.address, e.uuids);
            default -> { }
        }
    }
}
