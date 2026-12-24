package org.andruna.server;

import android.bluetooth.BluetoothDevice;
import android.bluetooth.BluetoothSocket;
import android.bluetooth.IBluetoothSocketManager;
import android.content.AttributionSource;
import android.os.Binder;
import android.os.Parcel;
import android.os.ParcelFileDescriptor;
import android.os.ParcelUuid;
import android.os.RemoteException;
import android.util.Slog;

import org.andruna.server.gen.UnsupportedIBluetoothSocketManager;

import java.io.IOException;
import java.util.UUID;

/**
 * Apps' RFCOMM sockets (ADR 0268). sysd makes the socket and answers with
 * one end of a pipe, which goes on to the app as the stream that {@code
 * BluetoothSocket} reads: the channel, a signal for each connection, then
 * the bytes. Nothing of it passes through the system server.
 *
 * <p>There are no L2CAP sockets (Windows gives apps none): null, which the
 * app gets as an IOException.
 */
final class BluetoothSockets extends UnsupportedIBluetoothSocketManager {
    private static final String TAG = "AndrunaBluetooth";

    /** {@code BluetoothSocket}'s SEC_FLAG_ENCRYPT and SEC_FLAG_AUTH. */
    private static final int SECURE = 1 | 2;
    private static final int MAX_CHANNEL = 30;
    private static final UUID NONE = new UUID(0, 0);

    private final BluetoothRadio mRadio;
    private final Coverage mCoverage;

    BluetoothSockets(BluetoothRadio radio) {
        mRadio = radio;
        mCoverage = new Coverage("bluetooth.sockets", getClass(),
                IBluetoothSocketManager.Stub.class);
    }

    @Override
    public boolean onTransact(int code, Parcel data, Parcel reply, int flags)
            throws RemoteException {
        return !mCoverage.unsupported(code) && super.onTransact(code, data, reply, flags);
    }

    private ParcelFileDescriptor socket(int op, byte[] request) {
        int uid = Binder.getCallingUid();
        BluetoothWire.Response r = mRadio.ask(uid, mRadio.packageOf(uid), op, request);
        if (r.status != 0) {
            Slog.i(TAG, "no socket for uid " + uid + ": " + r.status);
            return null;
        }
        try {
            return new ParcelFileDescriptor(Broker.openStream(r.handle));
        } catch (IOException e) {
            Slog.w(TAG, "no socket for uid " + uid, e);
            return null;
        }
    }

    @Override
    public ParcelFileDescriptor connectSocket(BluetoothDevice device, int type, ParcelUuid uuid,
            int port, int flag, AttributionSource source) {
        mRadio.enforceConnect("connectSocket");
        long address = device != null ? BluetoothWire.parseAddress(device.getAddress()) : -1;
        boolean channel = port >= 1 && port <= MAX_CHANNEL;
        // BluetoothSocket says 0 for a socket to a channel.
        UUID service = uuid != null && !uuid.getUuid().equals(NONE) ? uuid.getUuid() : null;
        if (type != BluetoothSocket.TYPE_RFCOMM || address < 0 || (service == null && !channel)) {
            return null;
        }
        return socket(BluetoothWire.OP_SOCKET_CONNECT, BluetoothWire.socketConnect(address,
                service, service == null ? port : 0, (flag & SECURE) != 0));
    }

    @Override
    public ParcelFileDescriptor createSocketChannel(int type, String serviceName, ParcelUuid uuid,
            int port, int flag, AttributionSource source) {
        mRadio.enforceConnect("createSocketChannel");
        // A negative port asks for any that is free.
        if (type != BluetoothSocket.TYPE_RFCOMM || port > MAX_CHANNEL) {
            return null;
        }
        return socket(BluetoothWire.OP_SOCKET_LISTEN, BluetoothWire.socketListen(
                uuid != null ? uuid.getUuid() : null, Math.max(port, 0), (flag & SECURE) != 0,
                serviceName != null ? serviceName : ""));
    }
}
