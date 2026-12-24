package org.andruna.server;

import android.content.Intent;
import android.content.pm.PackageManager;
import android.media.AudioDeviceAttributes;
import android.media.AudioDeviceInfo;
import android.media.AudioDevicePort;
import android.media.AudioManager;
import android.media.AudioPatch;
import android.media.AudioPort;
import android.media.AudioSystem;
import android.media.IAudioModeDispatcher;
import android.media.ICommunicationDeviceDispatcher;
import android.os.Binder;
import android.os.IBinder;
import android.os.RemoteCallbackList;
import android.os.RemoteException;
import android.util.Slog;

import java.util.ArrayList;
import java.util.HashMap;
import java.util.List;
import java.util.Map;
import java.util.NoSuchElementException;
import java.util.function.Consumer;

/**
 * What apps set for a call (ADR 0273): the audio mode, the microphone's mute
 * and the device the call plays to. One state across apps, as on a phone.
 */
final class CallAudio {
    private static final String TAG = "CallAudio";

    /** Sends a broadcast to registered receivers. */
    private final Consumer<Intent> mBroadcaster;
    /** The processes in a mode other than normal, the last to set one last. */
    private final ArrayList<ModeOwner> mModes = new ArrayList<>();
    private final RemoteCallbackList<IAudioModeDispatcher> mModeListeners =
            new RemoteCallbackList<>();
    /** The mode the listeners were told last. */
    private int mMode = AudioSystem.MODE_NORMAL;
    private final MicrophoneMute mMicrophone;
    /** The device each app chose for its call, by uid. */
    private final Map<Integer, Route> mRoutes = new HashMap<>();
    private final RemoteCallbackList<ICommunicationDeviceDispatcher> mDeviceListeners =
            new RemoteCallbackList<>();
    /** What the listeners were told last: the device's port, 0 without one. */
    private int mDevicePort;
    private boolean mSpeakerphone;
    /** Set once Windows' endpoints are followed. */
    private AudioManager mEndpoints;
    private boolean mScoByApp;

    CallAudio(Consumer<Intent> broadcaster, ProcessRuns runs) {
        mBroadcaster = broadcaster;
        mMicrophone = new MicrophoneMute(pid -> {
            ProcessRun run = runs.of(pid);
            return run != null ? run.key.packageName : null;
        }, runs::runs);
    }

    /** AudioService.checkAudioSettingsPermission: without it a call does nothing. */
    private static boolean mayChange(String method) {
        int uid = Binder.getCallingUid();
        if (Permissions.check(android.Manifest.permission.MODIFY_AUDIO_SETTINGS, uid)
                == PackageManager.PERMISSION_GRANTED) {
            return true;
        }
        Slog.w(TAG, method + " without MODIFY_AUDIO_SETTINGS from uid " + uid);
        return false;
    }

    private static void unlink(IBinder binder, IBinder.DeathRecipient recipient) {
        try {
            binder.unlinkToDeath(recipient, 0);
        } catch (NoSuchElementException e) {
            // Not linked any more.
        }
    }

    // ---- the mode

    /** A process that set a mode other than normal (SetModeDeathHandler). */
    private final class ModeOwner implements IBinder.DeathRecipient {
        final int pid;
        final IBinder client;
        int mode;

        ModeOwner(int pid, IBinder client) {
            this.pid = pid;
            this.client = client;
        }

        @Override
        public void binderDied() {
            synchronized (CallAudio.this) {
                mModes.remove(this);
                modeChanged();
            }
        }
    }

    /**
     * AudioManager.setMode: normal, ringing or in a call of the app's own.
     * The modes of a phone call and of an assistant are the system's; an app
     * that asks for one is ignored, as on Android.
     */
    void setMode(int mode, IBinder client) {
        if (!mayChange("setMode") || client == null) {
            return;
        }
        if (mode != AudioSystem.MODE_NORMAL && mode != AudioSystem.MODE_RINGTONE
                && mode != AudioSystem.MODE_IN_COMMUNICATION) {
            Slog.w(TAG, "mode " + mode + " is not an app's to set");
            return;
        }
        int pid = Binder.getCallingPid();
        synchronized (this) {
            ModeOwner owner = null;
            for (ModeOwner o : mModes) {
                if (o.pid == pid) {
                    owner = o;
                }
            }
            if (owner != null) {
                mModes.remove(owner);
            } else if (mode != AudioSystem.MODE_NORMAL) {
                owner = new ModeOwner(pid, client);
                try {
                    client.linkToDeath(owner, 0);
                } catch (RemoteException e) {
                    return;  // The process is gone.
                }
            }
            if (mode != AudioSystem.MODE_NORMAL) {
                owner.mode = mode;
                mModes.add(owner);
            } else if (owner != null) {
                unlink(owner.client, owner);
            }
            modeChanged();
        }
    }

    /** The mode of the process that set one last. */
    synchronized int mode() {
        return mModes.isEmpty() ? AudioSystem.MODE_NORMAL : mModes.get(mModes.size() - 1).mode;
    }

    /** Tells the listeners of a new mode; called with the lock held. */
    private void modeChanged() {
        int mode = mode();
        if (mode == mMode) {
            return;
        }
        mMode = mode;
        Slog.i(TAG, "mode " + mode);
        for (int i = mModeListeners.beginBroadcast() - 1; i >= 0; i--) {
            try {
                mModeListeners.getBroadcastItem(i).dispatchAudioModeChanged(mode);
            } catch (RemoteException e) {
                // The list drops it.
            }
        }
        mModeListeners.finishBroadcast();
    }

    void registerModeListener(IAudioModeDispatcher listener) {
        mModeListeners.register(listener);
    }

    void unregisterModeListener(IAudioModeDispatcher listener) {
        mModeListeners.unregister(listener);
    }

    // ---- the microphone

    /**
     * AudioManager.setMicrophoneMute: sysd, which captures for the apps,
     * delivers silence to all of them until an app turns it on again or the
     * one that muted it ends.
     */
    void setMicrophoneMute(boolean on) {
        if (!mayChange("setMicrophoneMute")) {
            return;
        }
        synchronized (mMicrophone) {
            if (!mMicrophone.set(Binder.getCallingPid(), on)) {
                return;
            }
            tellMicrophone();
        }
        mBroadcaster.accept(new Intent(AudioManager.ACTION_MICROPHONE_MUTE_CHANGED));
    }

    /** With the lock of {@link #mMicrophone}: sysd hears the changes in their order. */
    private void tellMicrophone() {
        Control.reply("microphone " + (mMicrophone.muted() ? "muted" : "open"));
    }

    boolean microphoneMuted() {
        return mMicrophone.muted();
    }

    /** An app process ended: with the last one of an app, so does its mute. */
    void processDied() {
        synchronized (mMicrophone) {
            if (!mMicrophone.ended()) {
                return;
            }
            tellMicrophone();
        }
        mBroadcaster.accept(new Intent(AudioManager.ACTION_MICROPHONE_MUTE_CHANGED));
    }

    // ---- the device

    /** An app's choice of its call's device (AudioDeviceBroker's RouteClient). */
    private final class Route implements IBinder.DeathRecipient {
        final int uid;
        final IBinder client;
        /** An AudioDeviceInfo.TYPE_*. */
        final int type;

        Route(int uid, IBinder client, int type) {
            this.uid = uid;
            this.client = client;
            this.type = type;
        }

        @Override
        public void binderDied() {
            synchronized (CallAudio.this) {
                mRoutes.remove(uid, this);
                deviceChanged();
            }
        }
    }

    /** AudioDeviceBroker.VALID_COMMUNICATION_DEVICE_TYPES. */
    private static boolean fitsCall(int type) {
        switch (type) {
            case AudioDeviceInfo.TYPE_BUILTIN_SPEAKER:
            case AudioDeviceInfo.TYPE_BLUETOOTH_SCO:
            case AudioDeviceInfo.TYPE_WIRED_HEADSET:
            case AudioDeviceInfo.TYPE_USB_HEADSET:
            case AudioDeviceInfo.TYPE_BUILTIN_EARPIECE:
            case AudioDeviceInfo.TYPE_WIRED_HEADPHONES:
            case AudioDeviceInfo.TYPE_HEARING_AID:
            case AudioDeviceInfo.TYPE_BLE_HEADSET:
            case AudioDeviceInfo.TYPE_USB_DEVICE:
            case AudioDeviceInfo.TYPE_BLE_SPEAKER:
            case AudioDeviceInfo.TYPE_LINE_ANALOG:
            case AudioDeviceInfo.TYPE_HDMI:
            case AudioDeviceInfo.TYPE_AUX_LINE:
            case AudioDeviceInfo.TYPE_BUS:
            case AudioDeviceInfo.TYPE_BLE_HEARING_AID:
                return true;
            default:
                return false;
        }
    }

    /**
     * Where a call plays: Windows' default output, as everything else does.
     * Null without one, or when it is none that Android offers for calls.
     */
    private static AudioDevicePort callPort() {
        AudioDevicePort p = AudioService.defaultPort(false);
        return p != null && fitsCall(AudioService.attributes(p).getType()) ? p : null;
    }

    AudioDeviceAttributes device() {
        AudioDevicePort p = callPort();
        return p != null ? AudioService.attributes(p) : null;
    }

    /** What an app can choose: the user chooses the output, in Windows. */
    List<AudioDeviceAttributes> devices() {
        AudioDeviceAttributes d = device();
        return d != null ? List.of(d) : List.of();
    }

    /**
     * AudioManager.setCommunicationDevice, and clearCommunicationDevice with
     * null: accepted when the call plays there.
     */
    boolean setDevice(IBinder client, AudioDeviceAttributes wanted) {
        if (wanted == null) {
            setRoute(client, null);
            return true;
        }
        if (wanted.getRole() != AudioDeviceAttributes.ROLE_OUTPUT
                || !AudioService.connected(wanted.getInternalType())) {
            return false;
        }
        if (!fitsCall(wanted.getType())) {
            throw new IllegalArgumentException("invalid device type: " + wanted.getType());
        }
        AudioDeviceAttributes d = device();
        if (d == null || d.getType() != wanted.getType()
                || !(wanted.getAddress().isEmpty() || wanted.getAddress().equals(d.getAddress()))) {
            Slog.i(TAG, "a call cannot play to " + wanted + ": Windows' output is " + d);
            return false;
        }
        return setRoute(client, wanted.getType());
    }

    /** AudioManager.setSpeakerphoneOn: on when Windows plays to the speakers. */
    void setSpeakerphone(IBinder client, boolean on) {
        if (!mayChange("setSpeakerphoneOn")) {
            return;
        }
        int speaker = AudioDeviceInfo.TYPE_BUILTIN_SPEAKER;
        synchronized (this) {
            Route r = mRoutes.get(Binder.getCallingUid());
            if (!on && (r == null || r.type != speaker)) {
                return;
            }
        }
        AudioDeviceAttributes d = device();
        if (on && (d == null || d.getType() != speaker)) {
            Slog.i(TAG, "no speakerphone: Windows' output is " + d);
            return;
        }
        setRoute(client, on ? speaker : null);
    }

    private synchronized boolean setRoute(IBinder client, Integer type) {
        int uid = Binder.getCallingUid();
        Route old = mRoutes.remove(uid);
        if (old != null) {
            unlink(old.client, old);
        }
        boolean set = type != null && client != null;
        if (set) {
            Route r = new Route(uid, client, type);
            try {
                client.linkToDeath(r, 0);
                mRoutes.put(uid, r);
            } catch (RemoteException e) {
                set = false;  // The process is gone.
            }
        }
        deviceChanged();
        return set;
    }

    /** An app chose the speaker, and the call plays there. */
    synchronized boolean speakerphone() {
        AudioDeviceAttributes d = device();
        int speaker = AudioDeviceInfo.TYPE_BUILTIN_SPEAKER;
        return d != null && d.getType() == speaker
                && mRoutes.values().stream().anyMatch(r -> r.type == speaker);
    }

    /** Tells of another device or speakerphone state; called with the lock held. */
    private void deviceChanged() {
        AudioDevicePort p = callPort();
        int port = p != null ? p.id() : 0;
        if (port != mDevicePort) {
            mDevicePort = port;
            for (int i = mDeviceListeners.beginBroadcast() - 1; i >= 0; i--) {
                try {
                    mDeviceListeners.getBroadcastItem(i).dispatchCommunicationDeviceChanged(port);
                } catch (RemoteException e) {
                    // The list drops it.
                }
            }
            mDeviceListeners.finishBroadcast();
        }
        boolean speakerphone = speakerphone();
        if (speakerphone != mSpeakerphone) {
            mSpeakerphone = speakerphone;
            mBroadcaster.accept(new Intent(AudioManager.ACTION_SPEAKERPHONE_STATE_CHANGED));
        }
    }

    synchronized void registerDeviceListener(ICommunicationDeviceDispatcher listener) {
        if (mEndpoints == null) {
            AudioDevicePort p = callPort();
            mDevicePort = p != null ? p.id() : 0;
            mEndpoints = new AudioManager();
            mEndpoints.registerAudioPortUpdateListener(new AudioManager.OnAudioPortUpdateListener() {
                @Override
                public void onAudioPortListUpdate(AudioPort[] ports) {
                    synchronized (CallAudio.this) {
                        deviceChanged();
                    }
                }

                @Override
                public void onAudioPatchListUpdate(AudioPatch[] patches) {}

                @Override
                public void onServiceDied() {}
            });
        }
        mDeviceListeners.register(listener);
    }

    void unregisterDeviceListener(ICommunicationDeviceDispatcher listener) {
        mDeviceListeners.unregister(listener);
    }

    // ---- a Bluetooth headset's call link

    /**
     * AudioManager.startBluetoothSco: Windows opens a headset's call link
     * itself, when a program records from it. An app's request fails, as on
     * Android without a headset that takes calls: connecting, then not.
     */
    void startSco() {
        if (mayChange("startBluetoothSco")) {
            sco(AudioManager.SCO_AUDIO_STATE_CONNECTING,
                    AudioManager.SCO_AUDIO_STATE_DISCONNECTED);
            sco(AudioManager.SCO_AUDIO_STATE_DISCONNECTED,
                    AudioManager.SCO_AUDIO_STATE_CONNECTING);
        }
    }

    private void sco(int state, int previous) {
        mBroadcaster.accept(new Intent(AudioManager.ACTION_SCO_AUDIO_STATE_UPDATED)
                .putExtra(AudioManager.EXTRA_SCO_AUDIO_STATE, state)
                .putExtra(AudioManager.EXTRA_SCO_AUDIO_PREVIOUS_STATE, previous));
    }

    /** setBluetoothScoOn of an app is only what isBluetoothScoOn tells apps. */
    void setScoOn(boolean on) {
        if (mayChange("setBluetoothScoOn")) {
            synchronized (this) {
                mScoByApp = on;
            }
        }
    }

    synchronized boolean scoOn() {
        return mScoByApp;
    }
}
