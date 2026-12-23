package org.andruna.server;

import android.bluetooth.BluetoothClass;
import android.bluetooth.BluetoothDevice;
import android.bluetooth.BluetoothProfile;
import android.bluetooth.IBluetoothA2dp;
import android.bluetooth.IBluetoothHeadset;
import android.content.AttributionSource;
import android.os.IBinder;
import android.os.Parcel;
import android.os.RemoteException;

import com.android.internal.util.ArrayUtils;

import org.andruna.server.gen.UnsupportedIBluetoothA2dp;
import org.andruna.server.gen.UnsupportedIBluetoothHeadset;

import java.util.ArrayList;
import java.util.List;
import java.util.function.Supplier;

/**
 * The audio profiles A2DP and headset (ADR 0135), for what apps ask them:
 * which headphones and speakers are paired and connected. Windows connects
 * these devices and plays through them itself, so nothing here connects,
 * chooses or controls one (the methods not implemented are Android's
 * unsupported path, {@link Coverage}).
 *
 * <p>Windows tells whether a device is connected, not with which profile:
 * a connected device is connected with each audio profile its class of
 * device stands for ({@link BluetoothClass#doesClassMatch}).
 */
final class BluetoothAudioProfiles {
    private final BluetoothRadio mRadio;
    private final Supplier<List<BluetoothWire.Bonded>> mBonded;
    private final A2dp mA2dp = new A2dp();
    private final Headset mHeadset = new Headset();

    /** @param bonded the devices paired with Windows */
    BluetoothAudioProfiles(BluetoothRadio radio, Supplier<List<BluetoothWire.Bonded>> bonded) {
        mRadio = radio;
        mBonded = bonded;
    }

    /** The service of {@code profile}, or null for a profile there is none of. */
    IBinder service(int profile) {
        switch (profile) {
            case BluetoothProfile.A2DP:
                return mA2dp;
            case BluetoothProfile.HEADSET:
                return mHeadset;
            default:
                return null;
        }
    }

    /** Whether a device is connected with {@code profile}. */
    boolean connected(int profile) {
        for (BluetoothWire.Bonded b : mBonded.get()) {
            if (b.connected && has(b, profile)) {
                return true;
            }
        }
        return false;
    }

    private static boolean has(BluetoothWire.Bonded b, int profile) {
        BluetoothClass c = new BluetoothClass(b.classOfDevice);
        switch (profile) {
            case BluetoothProfile.A2DP:
                return !b.lowEnergy && c.doesClassMatch(BluetoothClass.PROFILE_A2DP);
            case BluetoothProfile.HEADSET:
                return !b.lowEnergy && c.doesClassMatch(BluetoothClass.PROFILE_HEADSET);
            default:
                return false;
        }
    }

    private static int state(BluetoothWire.Bonded b) {
        return b.connected ? BluetoothProfile.STATE_CONNECTED : BluetoothProfile.STATE_DISCONNECTED;
    }

    private List<BluetoothDevice> devices(int profile, int[] states) {
        List<BluetoothDevice> out = new ArrayList<>();
        for (BluetoothWire.Bonded b : mBonded.get()) {
            if (has(b, profile) && ArrayUtils.contains(states, state(b))) {
                out.add(BluetoothRadio.device(b.address, false));
            }
        }
        return out;
    }

    private int stateOf(int profile, BluetoothDevice device) {
        long address = BluetoothWire.parseAddress(device.getAddress());
        for (BluetoothWire.Bonded b : mBonded.get()) {
            if (b.address == address && has(b, profile)) {
                return state(b);
            }
        }
        return BluetoothProfile.STATE_DISCONNECTED;
    }

    private static final int[] CONNECTED = {BluetoothProfile.STATE_CONNECTED};

    private final class A2dp extends UnsupportedIBluetoothA2dp {
        private final Coverage mCoverage =
                new Coverage("bluetooth.a2dp", getClass(), IBluetoothA2dp.Stub.class);

        @Override
        public boolean onTransact(int code, Parcel data, Parcel reply, int flags)
                throws RemoteException {
            return !mCoverage.unsupported(code) && super.onTransact(code, data, reply, flags);
        }

        @Override
        public List<BluetoothDevice> getConnectedDevices(AttributionSource source) {
            mRadio.enforceConnect("getConnectedDevices");
            return devices(BluetoothProfile.A2DP, CONNECTED);
        }

        @Override
        public List<BluetoothDevice> getDevicesMatchingConnectionStates(int[] states,
                AttributionSource source) {
            mRadio.enforceConnect("getDevicesMatchingConnectionStates");
            return devices(BluetoothProfile.A2DP, states);
        }

        @Override
        public int getConnectionState(BluetoothDevice device, AttributionSource source) {
            mRadio.enforceConnect("getConnectionState");
            return stateOf(BluetoothProfile.A2DP, device);
        }
    }

    private final class Headset extends UnsupportedIBluetoothHeadset {
        private final Coverage mCoverage =
                new Coverage("bluetooth.headset", getClass(), IBluetoothHeadset.Stub.class);

        @Override
        public boolean onTransact(int code, Parcel data, Parcel reply, int flags)
                throws RemoteException {
            return !mCoverage.unsupported(code) && super.onTransact(code, data, reply, flags);
        }

        @Override
        public List<BluetoothDevice> getConnectedDevices(AttributionSource source) {
            mRadio.enforceConnect("getConnectedDevices");
            return devices(BluetoothProfile.HEADSET, CONNECTED);
        }

        @Override
        public List<BluetoothDevice> getDevicesMatchingConnectionStates(int[] states,
                AttributionSource source) {
            mRadio.enforceConnect("getDevicesMatchingConnectionStates");
            return devices(BluetoothProfile.HEADSET, states);
        }

        @Override
        public int getConnectionState(BluetoothDevice device, AttributionSource source) {
            mRadio.enforceConnect("getConnectionState");
            return stateOf(BluetoothProfile.HEADSET, device);
        }
    }
}
