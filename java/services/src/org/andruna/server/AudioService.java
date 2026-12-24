package org.andruna.server;

import android.media.AudioAttributes;
import android.media.AudioDeviceAttributes;
import android.media.AudioDevicePort;
import android.media.AudioManager;
import android.media.AudioPort;
import android.media.AudioRoutesInfo;
import android.media.AudioSystem;
import android.media.IAudioFocusDispatcher;
import android.media.IAudioModeDispatcher;
import android.content.Intent;
import android.media.IAudioService;
import android.media.ICommunicationDeviceDispatcher;
import android.media.IPlayer;
import android.media.MediaRecorder;
import android.os.Binder;
import android.os.IBinder;
import android.os.Parcel;
import android.os.Parcelable;
import android.os.RemoteException;
import android.util.Log;

import java.lang.reflect.Field;
import java.lang.reflect.Modifier;
import java.util.ArrayList;
import java.util.HashMap;
import java.util.HashSet;
import java.util.List;
import java.util.Map;
import java.util.Set;
import java.util.function.Consumer;
import java.util.concurrent.atomic.AtomicInteger;

/**
 * {@code audio}: the audio service (ADR 0106, 0115). Apps play through
 * their own WASAPI streams (andruna-media, ADR 0114); this service answers
 * AudioManager on the common paths:
 *
 * <ul>
 *   <li>volumes: the media stream (STREAM_MUSIC) is the device volume, as
 *       on a phone: its index is the default output's master volume in
 *       Windows (AudioSystem's master volume natives) scaled to AOSP's
 *       0..15, and setting or adjusting it sets that volume; muting it mutes
 *       the output. The other streams keep an index between AOSP's minimum
 *       and maximum (AudioService's MIN/MAX_STREAM_VOLUME), starting at
 *       AudioSystem.DEFAULT_STREAM_VOLUME, applied as a gain to the players
 *       of that stream (PlayerBase's volume multiplier, through each
 *       player's IPlayer; native players register an IPlayer of their
 *       own). A change of a stream's volume or mute, by an app or in
 *       Windows (Windows' endpoint volume notification), is broadcast as
 *       VOLUME_CHANGED_ACTION or STREAM_MUTE_CHANGED_ACTION. Each app also has its own entry in the
 *       Windows volume mixer.
 *   <li>modes: ringer mode normal; music is active while a player of
 *       any app has reported that it started and not that it stopped; the
 *       audio server runs
 *   <li>calls: the audio mode, the microphone's mute and the device a call
 *       plays to ({@link CallAudio})
 *   <li>devices: the route of the default output
 *       (speaker, headphones, HDMI or USB); every usage plays to Windows'
 *       default output and every source records from its default input
 *   <li>audio focus: one stack across apps. A request is granted at once;
 *       the holder it replaces is told of its loss (permanent for GAIN and
 *       removed from the stack, transient for the transient requests);
 *       when the top holder abandons, the one below regains focus. A
 *       holder whose process ends is removed. A holder told
 *       of a transient loss that may duck is ducked (its players ramp to
 *       0.2 in 250 ms, as Android's ducking volume shaper does, and back
 *       when it regains focus) unless it asked to pause
 *       instead (AUDIOFOCUS_FLAG_PAUSES_ON_DUCKABLE_LOSS) or plays speech,
 *       until it regains focus.
 *   <li>players and recorders (PlayerBase, AudioRecord) are given ids; no
 *       playback or recording configuration is reported to listeners
 *   <li>sound effects are not loaded; a request to play one is dropped
 * </ul>
 *
 * <p>Other methods: Android's unsupported path ({@link Coverage}).
 *
 * <p>The service is a plain Binder that reads and writes the parcels of
 * IAudioService's generated proxy itself, instead of extending
 * {@code IAudioService.Stub}: framework.jar's IAudioService names
 * {@code android.bluetooth.BluetoothDevice}, which the boot class path does
 * not have, and ART refuses to link a class outside the boot class loader
 * that implements an interface whose methods name a type it cannot resolve.
 * Each public method below has the name of the transaction it answers.
 */
public final class AudioService extends Binder {
    public static final String NAME = "audio";
    static final String DESCRIPTOR = "android.media.IAudioService";

    /** AudioService.MAX_STREAM_VOLUME of the pinned tag, by stream type. */
    static final int[] MAX_STREAM_VOLUME = {5, 7, 7, 15, 7, 7, 15, 7, 15, 15, 15, 15};
    /** AudioService.MIN_STREAM_VOLUME of the pinned tag, by stream type. */
    static final int[] MIN_STREAM_VOLUME = {1, 0, 0, 0, 1, 0, 0, 0, 0, 0, 1, 0};
    private static final int RETURN = Parcelable.PARCELABLE_WRITE_RETURN_VALUE;

    private final Coverage mCoverage;
    private final Map<Integer, String> mNames = new HashMap<>();
    private final int[] mVolume = new int[MAX_STREAM_VOLUME.length];
    private final AtomicInteger mNextPiid = new AtomicInteger(1);
    private final AtomicInteger mNextRiid = new AtomicInteger(1);
    /** Players that reported PLAYER_STATE_STARTED and no stop since. */
    private final Set<Integer> mActivePlayers = new HashSet<>();
    /** The focus stack, the holder last. */
    private final ArrayList<FocusHolder> mFocus = new ArrayList<>();
    /** Players by piid (their IPlayer, attributes and app). */
    private final Map<Integer, Player> mPlayers = new HashMap<>();
    /** Sends a broadcast from the system (set by SystemServer). */
    private volatile Consumer<Intent> mBroadcaster;
    private final CallAudio mCalls;
    /** The last media volume and mute seen (for the change broadcasts). */
    private int mLastMusic = -1;
    private boolean mLastMute;
    /** The parameter that waits for a volume change, and its answer. */
    static final String VOLUME_WAIT = "andruna.volume_wait";
    static final String VOLUME_GENERATION = "andruna.volume_generation";
    /** Android's ducked volume (PlaybackActivityMonitor's duck shaper). */
    static final float DUCK = 0.2f;
    static final String TAG = "AudioService";

    AudioService(ProcessRuns runs) {
        mCalls = new CallAudio(this::broadcast, runs);
        attachInterface(null, DESCRIPTOR);
        mCoverage = new Coverage(NAME, getClass(), IAudioService.Stub.class);
        for (Field f : IAudioService.Stub.class.getDeclaredFields()) {
            if (f.getName().startsWith("TRANSACTION_") && f.getType() == int.class
                    && Modifier.isStatic(f.getModifiers())) {
                try {
                    f.setAccessible(true);
                    mNames.put(f.getInt(null), f.getName().substring("TRANSACTION_".length()));
                } catch (IllegalAccessException e) {
                    throw new IllegalStateException(e);
                }
            }
        }
        for (int i = 0; i < mVolume.length; i++) {
            mVolume[i] = Math.max(MIN_STREAM_VOLUME[i],
                    Math.min(MAX_STREAM_VOLUME[i], AudioSystem.DEFAULT_STREAM_VOLUME[i]));
        }
    }

    public Coverage coverage() {
        return mCoverage;
    }

    @Override
    protected boolean onTransact(int code, Parcel data, Parcel reply, int flags)
            throws RemoteException {
        if (code < FIRST_CALL_TRANSACTION || code > LAST_CALL_TRANSACTION) {
            return super.onTransact(code, data, reply, flags);
        }
        if (mCoverage.unsupported(code)) {
            return false;
        }
        data.enforceInterface(DESCRIPTOR);
        String name = mNames.get(code);
        switch (name) {
            case "trackPlayer": trackPlayer(data, reply); break;
            case "playerAttributes": playerAttributes(data, reply); break;
            case "playerEvent": playerEvent(data, reply); break;
            case "releasePlayer": releasePlayer(data, reply); break;
            case "playerSessionId": playerSessionId(data, reply); break;
            case "trackRecorder": trackRecorder(data, reply); break;
            case "recorderEvent": recorderEvent(data, reply); break;
            case "releaseRecorder": releaseRecorder(data, reply); break;
            case "registerPlaybackCallback": registerPlaybackCallback(data, reply); break;
            case "unregisterPlaybackCallback": unregisterPlaybackCallback(data, reply); break;
            case "getActivePlaybackConfigurations":
                getActivePlaybackConfigurations(data, reply);
                break;
            case "registerRecordingCallback": registerRecordingCallback(data, reply); break;
            case "unregisterRecordingCallback": unregisterRecordingCallback(data, reply); break;
            case "getActiveRecordingConfigurations":
                getActiveRecordingConfigurations(data, reply);
                break;
            case "getStreamVolume": getStreamVolume(data, reply); break;
            case "getStreamMinVolume": getStreamMinVolume(data, reply); break;
            case "getStreamMaxVolume": getStreamMaxVolume(data, reply); break;
            case "setStreamVolume": setStreamVolume(data, reply); break;
            case "setStreamVolumeWithAttribution":
                setStreamVolumeWithAttribution(data, reply);
                break;
            case "adjustStreamVolume": adjustStreamVolume(data, reply); break;
            case "adjustVolume": adjustVolume(data, reply); break;
            case "adjustSuggestedStreamVolume": adjustSuggestedStreamVolume(data, reply); break;
            case "isStreamMute": isStreamMute(data, reply); break;
            case "isMasterMute": isMasterMute(data, reply); break;
            case "isStreamAffectedByRingerMode": isStreamAffectedByRingerMode(data, reply); break;
            case "isStreamAffectedByMute": isStreamAffectedByMute(data, reply); break;
            case "isStreamMutableByUi": isStreamMutableByUi(data, reply); break;
            case "isVolumeFixed": isVolumeFixed(data, reply); break;
            case "getUiSoundsStreamType": getUiSoundsStreamType(data, reply); break;
            case "getRingerModeExternal": getRingerModeExternal(data, reply); break;
            case "getRingerModeInternal": getRingerModeInternal(data, reply); break;
            case "isValidRingerMode": isValidRingerMode(data, reply); break;
            case "setMode": setMode(data, reply); break;
            case "getMode": getMode(data, reply); break;
            case "registerModeDispatcher": registerModeDispatcher(data, reply); break;
            case "unregisterModeDispatcher": unregisterModeDispatcher(data, reply); break;
            case "setSpeakerphoneOn": setSpeakerphoneOn(data, reply); break;
            case "isSpeakerphoneOn": isSpeakerphoneOn(data, reply); break;
            case "startBluetoothSco": startBluetoothSco(data, reply); break;
            case "startBluetoothScoVirtualCall": startBluetoothScoVirtualCall(data, reply); break;
            case "stopBluetoothSco": stopBluetoothSco(data, reply); break;
            case "setBluetoothScoOn": setBluetoothScoOn(data, reply); break;
            case "isBluetoothScoOn": isBluetoothScoOn(data, reply); break;
            case "isBluetoothA2dpOn": isBluetoothA2dpOn(data, reply); break;
            case "setMicrophoneMute": setMicrophoneMute(data, reply); break;
            case "isMicrophoneMuted": isMicrophoneMuted(data, reply); break;
            case "isMusicActive": isMusicActive(data, reply); break;
            case "isCameraSoundForced": isCameraSoundForced(data, reply); break;
            case "isAudioServerRunning": isAudioServerRunning(data, reply); break;
            case "registerAudioServerStateDispatcher":
                registerAudioServerStateDispatcher(data, reply);
                break;
            case "unregisterAudioServerStateDispatcher":
                unregisterAudioServerStateDispatcher(data, reply);
                break;
            case "getAvailableCommunicationDevices":
                getAvailableCommunicationDevices(data, reply);
                break;
            case "setCommunicationDevice": setCommunicationDevice(data, reply); break;
            case "getCommunicationDevice": getCommunicationDevice(data, reply); break;
            case "registerCommunicationDeviceDispatcher":
                registerCommunicationDeviceDispatcher(data, reply);
                break;
            case "unregisterCommunicationDeviceDispatcher":
                unregisterCommunicationDeviceDispatcher(data, reply);
                break;
            case "startWatchingRoutes": startWatchingRoutes(data, reply); break;
            case "getDevicesForAttributesUnprotected":
                getDevicesForAttributesUnprotected(data, reply);
                break;
            case "getRingtonePlayer": getRingtonePlayer(data, reply); break;
            case "requestAudioFocus": requestAudioFocus(data, reply); break;
            case "abandonAudioFocus": abandonAudioFocus(data, reply); break;
            case "unregisterAudioFocusClient": unregisterAudioFocusClient(data, reply); break;
            case "getCurrentAudioFocus": getCurrentAudioFocus(data, reply); break;
            case "loadSoundEffects": loadSoundEffects(data, reply); break;
            case "unloadSoundEffects": unloadSoundEffects(data, reply); break;
            case "playSoundEffect": playSoundEffect(data, reply); break;
            case "playSoundEffectVolume": playSoundEffectVolume(data, reply); break;
            case "isHomeSoundEffectEnabled": isHomeSoundEffectEnabled(data, reply); break;
            case "areNavigationRepeatSoundEffectsEnabled":
                areNavigationRepeatSoundEffectsEnabled(data, reply);
                break;
            default:
                // A public method without a case: a programming error here.
                throw new IllegalStateException("audio: no handler for " + name);
        }
        return true;
    }

    private static void returnInt(Parcel reply, int v) {
        reply.writeNoException();
        reply.writeInt(v);
    }

    private static void returnBoolean(Parcel reply, boolean v) {
        reply.writeNoException();
        reply.writeBoolean(v);
    }

    private static void returnVoid(Parcel reply) {
        if (reply != null) {
            reply.writeNoException();
        }
    }

    /** An empty List of parcelables, as writeTypedList writes it. */
    private static void returnEmptyList(Parcel reply) {
        reply.writeNoException();
        reply.writeInt(0);
    }

    private static int stream(int streamType) {
        if (streamType < 0 || streamType >= MAX_STREAM_VOLUME.length) {
            throw new IllegalArgumentException("Bad stream type " + streamType);
        }
        return streamType;
    }

    private static boolean isStream(int streamType) {
        return streamType >= 0 && streamType < MAX_STREAM_VOLUME.length;
    }

    // ---- players and recorders

    /** A player of an app (PlayerBase). */
    private static final class Player {
        final int uid;
        final IPlayer player;
        AudioAttributes attributes;
        float sent = 1.0f;
        /** The player's app is ducked (the multiplier includes DUCK). */
        boolean ducked;
        /** Bumped for each ramp, so that a newer one stops an older one. */
        int ramp;

        Player(int uid, IPlayer player, AudioAttributes attributes) {
            this.uid = uid;
            this.player = player;
            this.attributes = attributes;
        }
    }

    /** trackPlayer(PlayerIdCard): type, attributes, IPlayer, session id. */
    public void trackPlayer(Parcel data, Parcel reply) {
        int piid = mNextPiid.getAndIncrement();
        if (data.readInt() != 0) {
            data.readInt();  // player type
            AudioAttributes aa = AudioAttributes.CREATOR.createFromParcel(data);
            IPlayer p = IPlayer.Stub.asInterface(data.readStrongBinder());
            if (p != null) {
                synchronized (mPlayers) {
                    mPlayers.put(piid, new Player(Binder.getCallingUid(), p, aa));
                }
                applyGains();
            }
        }
        returnInt(reply, piid);
    }

    /** playerAttributes(piid, attributes), one-way. */
    public void playerAttributes(Parcel data, Parcel reply) {
        int piid = data.readInt();
        AudioAttributes aa = data.readTypedObject(AudioAttributes.CREATOR);
        synchronized (mPlayers) {
            Player p = mPlayers.get(piid);
            if (p != null && aa != null) {
                p.attributes = aa;
            }
        }
        applyGains();
    }

    /** The gain of a stream's index (AOSP-like: 40 dB over the range). */
    static float gainOf(int index, int min, int max) {
        if (index <= 0 || max <= 0) {
            return 0f;
        }
        double db = -40.0 * (1.0 - (double) Math.min(index, max) / max);
        return (float) Math.pow(10.0, db / 20.0);
    }

    /** Uids whose players are ducked now. */
    private Set<Integer> duckedUids() {
        Set<Integer> out = new HashSet<>();
        synchronized (mFocus) {
            for (FocusHolder h : mFocus) {
                if (h.mDucked) {
                    out.add(h.mUid);
                }
            }
        }
        return out;
    }

    /**
     * Gives every player its multiplier: its stream's gain (the media stream
     * is the output's own volume: 1) times the duck. Only changes are sent.
     */
    private void applyGains() {
        Set<Integer> ducked = duckedUids();
        float[] gains = new float[MAX_STREAM_VOLUME.length];
        synchronized (mVolume) {
            for (int s = 0; s < gains.length; s++) {
                gains[s] = s == AudioSystem.STREAM_MUSIC ? 1f
                        : gainOf(mVolume[s], MIN_STREAM_VOLUME[s], MAX_STREAM_VOLUME[s]);
            }
        }
        List<Map.Entry<IPlayer, Float>> send = new ArrayList<>();
        synchronized (mPlayers) {
            for (Player p : mPlayers.values()) {
                int s = p.attributes.getVolumeControlStream();
                float g = isStream(s) ? gains[s] : 1f;
                boolean duck = ducked.contains(p.uid);
                if (duck) {
                    g *= DUCK;
                }
                if (Math.abs(g - p.sent) > 1e-4f) {
                    if (duck != p.ducked) {
                        // Ducking and its end ramp, as Android's ducking
                        // volume shaper does.
                        ramp(p, p.sent, g);
                    } else {
                        p.ramp++;  // a ramp in progress stops
                        send.add(Map.entry(p.player, g));
                    }
                    p.sent = g;
                }
                p.ducked = duck;
            }
        }
        for (Map.Entry<IPlayer, Float> e : send) {
            setPlayerVolume(e.getKey(), e.getValue());
        }
    }

    private static void setPlayerVolume(IPlayer p, float v) {
        try {
            p.setVolume(v);
        } catch (RemoteException ex) {
            // The player's process is gone; releasePlayer or nothing follows.
        }
    }

    /** How long ducking (and its end) takes, in steps of DUCK_STEP_MS. */
    static final int DUCK_RAMP_MS = 250;
    static final int DUCK_STEP_MS = 25;
    private final java.util.concurrent.ScheduledExecutorService mRamps =
            java.util.concurrent.Executors.newSingleThreadScheduledExecutor(r -> {
                Thread t = new Thread(r, "AudioDuckRamp");
                t.setDaemon(true);
                return t;
            });

    /** Moves `p`'s multiplier from `from` to `to` in DUCK_RAMP_MS (mPlayers held). */
    private void ramp(Player p, float from, float to) {
        int id = ++p.ramp;
        int steps = DUCK_RAMP_MS / DUCK_STEP_MS;
        for (int k = 1; k <= steps; k++) {
            float v = from + (to - from) * k / steps;
            mRamps.schedule(() -> {
                synchronized (mPlayers) {
                    if (p.ramp != id) {
                        return;
                    }
                }
                setPlayerVolume(p.player, v);
            }, (long) k * DUCK_STEP_MS, java.util.concurrent.TimeUnit.MILLISECONDS);
        }
    }

    /** Sets the function that sends system broadcasts (the activity manager's). */
    public void setBroadcaster(Consumer<Intent> b) {
        mBroadcaster = b;
        synchronized (mVolume) {
            mLastMusic = musicFromMaster();
            mLastMute = AudioSystem.getMasterMute();
        }
        // Woken by Windows' endpoint volume notification
        // (IAudioEndpointVolumeCallback, through AudioSystem's parameter
        // "andruna.volume_wait": audio_wasapi.cpp).
        Thread t = new Thread(() -> {
            long gen = 0;
            while (true) {
                String r = AudioSystem.getParameters(VOLUME_WAIT + "=" + gen);
                if (r == null || !r.startsWith(VOLUME_GENERATION + "=")) {
                    return;  // no audio host: the volume never changes
                }
                long next = Long.parseLong(r.substring(VOLUME_GENERATION.length() + 1));
                if (gen != 0 && next != gen) {
                    checkMusic();
                }
                gen = next;
            }
        }, "AudioVolumeWatch");
        t.setDaemon(true);
        t.start();
    }

    private void broadcast(Intent i) {
        Consumer<Intent> b = mBroadcaster;
        if (b != null) {
            i.addFlags(Intent.FLAG_RECEIVER_REGISTERED_ONLY);
            b.accept(i);
        }
    }

    private void volumeChanged(int stream, int prev, int value) {
        broadcast(new Intent(AudioManager.VOLUME_CHANGED_ACTION)
                .putExtra(AudioManager.EXTRA_VOLUME_STREAM_TYPE, stream)
                .putExtra(AudioManager.EXTRA_VOLUME_STREAM_TYPE_ALIAS, stream)
                .putExtra(AudioManager.EXTRA_VOLUME_STREAM_VALUE, value)
                .putExtra(AudioManager.EXTRA_PREV_VOLUME_STREAM_VALUE, prev));
    }

    /** The media volume and mute against the last seen: broadcasts changes. */
    private void checkMusic() {
        int v = musicFromMaster();
        boolean mute = AudioSystem.getMasterMute();
        int prev;
        boolean prevMute;
        synchronized (mVolume) {
            prev = mLastMusic;
            prevMute = mLastMute;
            mLastMusic = v;
            mLastMute = mute;
        }
        if (v >= 0 && prev >= 0 && v != prev) {
            volumeChanged(AudioSystem.STREAM_MUSIC, prev, v);
            mMusicVolumeListener.run();
        }
        if (mute != prevMute) {
            broadcast(new Intent(AudioManager.STREAM_MUTE_CHANGED_ACTION)
                    .putExtra(AudioManager.EXTRA_VOLUME_STREAM_TYPE, AudioSystem.STREAM_MUSIC)
                    .putExtra(AudioManager.EXTRA_STREAM_VOLUME_MUTED, mute));
        }
    }

    /** Runs after the media volume changed. */
    private volatile Runnable mMusicVolumeListener = () -> {};

    void setMusicVolumeListener(Runnable listener) {
        mMusicVolumeListener = listener;
    }

    /** The media volume, 0 to {@code MAX_STREAM_VOLUME[STREAM_MUSIC]}. */
    int musicVolume() {
        return volume(AudioSystem.STREAM_MUSIC);
    }

    /** Runs after a player started or stopped. */
    private volatile Runnable mPlayerListener = () -> {};

    void setPlayerListener(Runnable listener) {
        mPlayerListener = listener;
    }

    /** The uids of the apps that play something now. */
    Set<Integer> playing() {
        Set<Integer> active;
        synchronized (mActivePlayers) {
            active = new HashSet<>(mActivePlayers);
        }
        Set<Integer> uids = new HashSet<>();
        synchronized (mPlayers) {
            for (int piid : active) {
                Player p = mPlayers.get(piid);
                if (p != null) {
                    uids.add(p.uid);
                }
            }
        }
        return uids;
    }

    /** playerEvent(piid, event, eventValues), one-way. */
    public void playerEvent(Parcel data, Parcel reply) {
        int piid = data.readInt();
        int event = data.readInt();
        synchronized (mActivePlayers) {
            if (event == 2) {  // AudioPlaybackConfiguration.PLAYER_STATE_STARTED
                mActivePlayers.add(piid);
            } else if (event == 0 || event == 3 || event == 4) {  // released, paused, stopped
                mActivePlayers.remove(piid);
            }
        }
        mPlayerListener.run();
    }

    /** releasePlayer(piid), one-way. */
    public void releasePlayer(Parcel data, Parcel reply) {
        int piid = data.readInt();
        synchronized (mActivePlayers) {
            mActivePlayers.remove(piid);
        }
        synchronized (mPlayers) {
            mPlayers.remove(piid);
        }
        mPlayerListener.run();
    }

    public void playerSessionId(Parcel data, Parcel reply) {}  // one-way

    public void trackRecorder(Parcel data, Parcel reply) {
        returnInt(reply, mNextRiid.getAndIncrement());
    }

    public void recorderEvent(Parcel data, Parcel reply) {}  // one-way

    public void releaseRecorder(Parcel data, Parcel reply) {}  // one-way

    /** Nothing ever plays: no configuration change will be sent. */
    public void registerPlaybackCallback(Parcel data, Parcel reply) {
        returnVoid(reply);
    }

    public void unregisterPlaybackCallback(Parcel data, Parcel reply) {}  // one-way

    public void getActivePlaybackConfigurations(Parcel data, Parcel reply) {
        returnEmptyList(reply);
    }

    public void registerRecordingCallback(Parcel data, Parcel reply) {
        returnVoid(reply);
    }

    public void unregisterRecordingCallback(Parcel data, Parcel reply) {}  // one-way

    public void getActiveRecordingConfigurations(Parcel data, Parcel reply) {
        returnEmptyList(reply);
    }

    // ---- volumes

    /** The media stream's index from the output's master volume, or -1. */
    private static int musicFromMaster() {
        float v = AudioSystem.getMasterVolume();
        if (!(v >= 0f && v <= 1f)) {
            return -1;
        }
        return Math.round(v * MAX_STREAM_VOLUME[AudioSystem.STREAM_MUSIC]);
    }

    private int volume(int s) {
        if (s == AudioSystem.STREAM_MUSIC) {
            int v = musicFromMaster();
            if (v >= 0) {
                return v;
            }
        }
        synchronized (mVolume) {
            return mVolume[s];
        }
    }

    private void setVolume(int s, int index) {
        int v = Math.max(MIN_STREAM_VOLUME[s], Math.min(MAX_STREAM_VOLUME[s], index));
        if (s == AudioSystem.STREAM_MUSIC) {
            int r = AudioSystem.setMasterVolume(v / (float) MAX_STREAM_VOLUME[s]);
            if (r != AudioSystem.SUCCESS) {
                Log.w(TAG, "the output volume cannot be set (" + r + ")");
            }
            synchronized (mVolume) {
                mVolume[s] = v;
            }
            checkMusic();
            return;
        }
        int prev;
        synchronized (mVolume) {
            prev = mVolume[s];
            mVolume[s] = v;
        }
        if (prev != v) {
            volumeChanged(s, prev, v);
            applyGains();
        }
    }

    public void getStreamVolume(Parcel data, Parcel reply) {
        returnInt(reply, volume(stream(data.readInt())));
    }

    public void getStreamMinVolume(Parcel data, Parcel reply) {
        returnInt(reply, MIN_STREAM_VOLUME[stream(data.readInt())]);
    }

    public void getStreamMaxVolume(Parcel data, Parcel reply) {
        returnInt(reply, MAX_STREAM_VOLUME[stream(data.readInt())]);
    }

    /** setStreamVolume(streamType, index, flags, callingPackage). */
    public void setStreamVolume(Parcel data, Parcel reply) {
        int s = stream(data.readInt());
        setVolume(s, data.readInt());
        returnVoid(reply);
    }

    /**
     * setStreamVolumeWithAttribution(streamType, index, flags, callingPackage,
     * attributionTag): AudioManager.setStreamVolume's call.
     */
    public void setStreamVolumeWithAttribution(Parcel data, Parcel reply) {
        setStreamVolume(data, reply);
    }

    /** adjustStreamVolume(streamType, direction, flags, callingPackage). */
    public void adjustStreamVolume(Parcel data, Parcel reply) {
        int s = stream(data.readInt());
        adjust(s, data.readInt());
        returnVoid(reply);
    }

    /** adjustVolume(direction, flags), one-way. */
    public void adjustVolume(Parcel data, Parcel reply) {
        adjust(AudioSystem.STREAM_MUSIC, data.readInt());
    }

    /** adjustSuggestedStreamVolume(direction, suggestedStreamType, flags), one-way. */
    public void adjustSuggestedStreamVolume(Parcel data, Parcel reply) {
        int direction = data.readInt();
        int suggested = data.readInt();
        int s = suggested == AudioManager.USE_DEFAULT_STREAM_TYPE
                ? AudioSystem.STREAM_MUSIC : suggested;
        if (isStream(s)) {
            adjust(s, direction);
        }
    }

    private void adjust(int s, int direction) {
        int step;
        switch (direction) {
            case AudioManager.ADJUST_RAISE:
                step = 1;
                break;
            case AudioManager.ADJUST_LOWER:
                step = -1;
                break;
            case AudioManager.ADJUST_MUTE:
            case AudioManager.ADJUST_UNMUTE:
            case AudioManager.ADJUST_TOGGLE_MUTE:
                if (s == AudioSystem.STREAM_MUSIC) {
                    boolean mute = direction == AudioManager.ADJUST_MUTE
                            || (direction == AudioManager.ADJUST_TOGGLE_MUTE
                                    && !AudioSystem.getMasterMute());
                    AudioSystem.setMasterMute(mute);
                    checkMusic();
                }
                return;  // the other streams are not muted here
            default:
                return;  // ADJUST_SAME
        }
        setVolume(s, volume(s) + step);
    }

    /** The media stream is muted when the output is. */
    public void isStreamMute(Parcel data, Parcel reply) {
        int s = data.readInt();
        returnBoolean(reply, s == AudioSystem.STREAM_MUSIC && AudioSystem.getMasterMute());
    }

    public void isMasterMute(Parcel data, Parcel reply) {
        returnBoolean(reply, AudioSystem.getMasterMute());
    }

    public void isStreamAffectedByRingerMode(Parcel data, Parcel reply) {
        int s = data.readInt();
        returnBoolean(reply, s == AudioSystem.STREAM_RING
                || s == AudioSystem.STREAM_NOTIFICATION || s == AudioSystem.STREAM_SYSTEM);
    }

    public void isStreamAffectedByMute(Parcel data, Parcel reply) {
        returnBoolean(reply, isStream(data.readInt()));
    }

    public void isStreamMutableByUi(Parcel data, Parcel reply) {
        int s = data.readInt();
        returnBoolean(reply, isStream(s) && MIN_STREAM_VOLUME[s] == 0);
    }

    public void isVolumeFixed(Parcel data, Parcel reply) {
        returnBoolean(reply, false);
    }

    public void getUiSoundsStreamType(Parcel data, Parcel reply) {
        returnInt(reply, AudioSystem.STREAM_SYSTEM);
    }

    // ---- modes

    public void getRingerModeExternal(Parcel data, Parcel reply) {
        returnInt(reply, AudioManager.RINGER_MODE_NORMAL);
    }

    public void getRingerModeInternal(Parcel data, Parcel reply) {
        returnInt(reply, AudioManager.RINGER_MODE_NORMAL);
    }

    public void isValidRingerMode(Parcel data, Parcel reply) {
        int m = data.readInt();
        returnBoolean(reply,
                m >= AudioManager.RINGER_MODE_SILENT && m <= AudioManager.RINGER_MODE_NORMAL);
    }

    /** setMode(mode, cb, callingPackage). */
    public void setMode(Parcel data, Parcel reply) {
        int mode = data.readInt();
        mCalls.setMode(mode, data.readStrongBinder());
        returnVoid(reply);
    }

    public void getMode(Parcel data, Parcel reply) {
        returnInt(reply, mCalls.mode());
    }

    public void registerModeDispatcher(Parcel data, Parcel reply) {
        mCalls.registerModeListener(
                IAudioModeDispatcher.Stub.asInterface(data.readStrongBinder()));
        returnVoid(reply);
    }

    /** One-way. */
    public void unregisterModeDispatcher(Parcel data, Parcel reply) {
        mCalls.unregisterModeListener(
                IAudioModeDispatcher.Stub.asInterface(data.readStrongBinder()));
    }

    /** setSpeakerphoneOn(cb, on, attributionSource). */
    public void setSpeakerphoneOn(Parcel data, Parcel reply) {
        IBinder client = data.readStrongBinder();
        mCalls.setSpeakerphone(client, data.readBoolean());
        returnVoid(reply);
    }

    public void isSpeakerphoneOn(Parcel data, Parcel reply) {
        returnBoolean(reply, mCalls.speakerphone());
    }

    public void startBluetoothSco(Parcel data, Parcel reply) {
        mCalls.startSco();
        returnVoid(reply);
    }

    public void startBluetoothScoVirtualCall(Parcel data, Parcel reply) {
        mCalls.startSco();
        returnVoid(reply);
    }

    /** None was opened for an app. */
    public void stopBluetoothSco(Parcel data, Parcel reply) {
        returnVoid(reply);
    }

    public void setBluetoothScoOn(Parcel data, Parcel reply) {
        mCalls.setScoOn(data.readBoolean());
        returnVoid(reply);
    }

    public void isBluetoothScoOn(Parcel data, Parcel reply) {
        returnBoolean(reply, mCalls.scoOn());
    }

    public void isBluetoothA2dpOn(Parcel data, Parcel reply) {
        returnBoolean(reply, false);
    }

    /** setMicrophoneMute(on, callingPackage, userId, attributionTag). */
    public void setMicrophoneMute(Parcel data, Parcel reply) {
        mCalls.setMicrophoneMute(data.readBoolean());
        returnVoid(reply);
    }

    /** The app process {@code pid} ended. */
    void processDied(int pid) {
        mCalls.processDied(pid);
    }

    public void isMicrophoneMuted(Parcel data, Parcel reply) {
        returnBoolean(reply, mCalls.microphoneMuted());
    }

    public void isMusicActive(Parcel data, Parcel reply) {
        boolean remotely = data.readBoolean();
        synchronized (mActivePlayers) {
            returnBoolean(reply, !remotely && !mActivePlayers.isEmpty());
        }
    }

    public void isCameraSoundForced(Parcel data, Parcel reply) {
        returnBoolean(reply, false);
    }

    /** Windows' audio service: running while the output answers. */
    public void isAudioServerRunning(Parcel data, Parcel reply) {
        returnBoolean(reply, AudioSystem.getPrimaryOutputSamplingRate() > 0);
    }

    /** The audio server does not restart under the apps: no state change is sent. */
    public void registerAudioServerStateDispatcher(Parcel data, Parcel reply) {
        returnVoid(reply);
    }

    public void unregisterAudioServerStateDispatcher(Parcel data, Parcel reply) {}  // one-way

    // ---- devices

    public void getAvailableCommunicationDevices(Parcel data, Parcel reply) {
        reply.writeNoException();
        reply.writeTypedList(mCalls.devices());
    }

    /** setCommunicationDevice(cb, device, attributionSource). */
    public void setCommunicationDevice(Parcel data, Parcel reply) {
        IBinder client = data.readStrongBinder();
        returnBoolean(reply, mCalls.setDevice(client,
                data.readTypedObject(AudioDeviceAttributes.CREATOR)));
    }

    public void getCommunicationDevice(Parcel data, Parcel reply) {
        reply.writeNoException();
        reply.writeTypedObject(mCalls.device(), RETURN);
    }

    public void registerCommunicationDeviceDispatcher(Parcel data, Parcel reply) {
        mCalls.registerDeviceListener(
                ICommunicationDeviceDispatcher.Stub.asInterface(data.readStrongBinder()));
        returnVoid(reply);
    }

    /** One-way. */
    public void unregisterCommunicationDeviceDispatcher(Parcel data, Parcel reply) {
        mCalls.unregisterDeviceListener(
                ICommunicationDeviceDispatcher.Stub.asInterface(data.readStrongBinder()));
    }

    /** The route of the default output; no change is sent. */
    public void startWatchingRoutes(Parcel data, Parcel reply) {
        AudioRoutesInfo r = new AudioRoutesInfo();
        if (connected(AudioSystem.DEVICE_OUT_WIRED_HEADPHONE)) {
            r.mainType = AudioRoutesInfo.MAIN_HEADPHONES;
        } else if (connected(AudioSystem.DEVICE_OUT_WIRED_HEADSET)) {
            r.mainType = AudioRoutesInfo.MAIN_HEADSET;
        } else if (connected(AudioSystem.DEVICE_OUT_HDMI)) {
            r.mainType = AudioRoutesInfo.MAIN_HDMI;
        } else if (connected(AudioSystem.DEVICE_OUT_USB_DEVICE)
                || connected(AudioSystem.DEVICE_OUT_USB_HEADSET)) {
            r.mainType = AudioRoutesInfo.MAIN_USB;
        } else {
            r.mainType = AudioRoutesInfo.MAIN_SPEAKER;
        }
        reply.writeNoException();
        reply.writeTypedObject(r, RETURN);
    }

    /**
     * AudioManager.getAudioDevicesForAttributes(attributes): the device they
     * are routed to; none on a PC without one. Never null, which apps get as
     * an exception.
     */
    public void getDevicesForAttributesUnprotected(Parcel data, Parcel reply) {
        AudioAttributes aa = data.readTypedObject(AudioAttributes.CREATOR);
        boolean input = aa != null
                && aa.getCapturePreset() != MediaRecorder.AudioSource.AUDIO_SOURCE_INVALID;
        AudioDeviceAttributes d = defaultDevice(input);
        reply.writeNoException();
        reply.writeTypedList(d != null ? List.of(d) : List.of());
    }

    /**
     * Windows' default output or input, or null without one: the first port
     * of its direction (crates/andruna-media/src/devices.rs lists it first).
     */
    static AudioDevicePort defaultPort(boolean input) {
        ArrayList<AudioPort> ports = new ArrayList<>();
        AudioSystem.listAudioPorts(ports, new int[1]);
        for (AudioPort p : ports) {
            if (p instanceof AudioDevicePort
                    && p.role() == (input ? AudioPort.ROLE_SOURCE : AudioPort.ROLE_SINK)) {
                return (AudioDevicePort) p;
            }
        }
        return null;
    }

    static AudioDeviceAttributes defaultDevice(boolean input) {
        AudioDevicePort p = defaultPort(input);
        return p != null ? attributes(p) : null;
    }

    static AudioDeviceAttributes attributes(AudioDevicePort p) {
        return new AudioDeviceAttributes(p.type(), p.address());
    }

    static boolean connected(int device) {
        return AudioSystem.getDeviceConnectionState(device, "")
                == AudioSystem.DEVICE_STATE_AVAILABLE;
    }

    public void getRingtonePlayer(Parcel data, Parcel reply) {
        reply.writeNoException();
        reply.writeStrongBinder(null);
    }

    // ---- focus

    /** One entry of the focus stack. */
    private final class FocusHolder implements IBinder.DeathRecipient {
        final String mClientId;
        final IBinder mClient;
        final IAudioFocusDispatcher mDispatcher;
        final int mGain;
        final int mUid;
        /** The holder is ducked by the system (not by itself). */
        boolean mDucked;
        /** It may be ducked: it did not ask to pause, and it plays no speech. */
        final boolean mDuckable;

        FocusHolder(String clientId, IBinder client, IAudioFocusDispatcher d, int gain, int uid,
                boolean duckable) {
            mClientId = clientId;
            mClient = client;
            mDispatcher = d;
            mGain = gain;
            mUid = uid;
            mDuckable = duckable;
        }

        @Override
        public void binderDied() {
            synchronized (mFocus) {
                removeFocus(mClientId, true);
            }
            applyGains();
        }

        void dispatch(int change) {
            if (mDispatcher == null) {
                return;
            }
            try {
                mDispatcher.dispatchAudioFocusChange(change, mClientId);
            } catch (RemoteException e) {
                // The client is gone; binderDied removes it.
            }
        }
    }

    /** The loss the holder below a new request is told of. */
    private static int lossFor(int gain) {
        switch (gain) {
            case AudioManager.AUDIOFOCUS_GAIN_TRANSIENT:
            case AudioManager.AUDIOFOCUS_GAIN_TRANSIENT_EXCLUSIVE:
                return AudioManager.AUDIOFOCUS_LOSS_TRANSIENT;
            case AudioManager.AUDIOFOCUS_GAIN_TRANSIENT_MAY_DUCK:
                return AudioManager.AUDIOFOCUS_LOSS_TRANSIENT_CAN_DUCK;
            default:
                return AudioManager.AUDIOFOCUS_LOSS;
        }
    }

    /** Removes `clientId`; when it held focus, the one below regains it. */
    private void removeFocus(String clientId, boolean restore) {
        for (int i = mFocus.size() - 1; i >= 0; i--) {
            FocusHolder h = mFocus.get(i);
            if (h.mClientId.equals(clientId)) {
                boolean top = i == mFocus.size() - 1;
                mFocus.remove(i);
                try {
                    h.mClient.unlinkToDeath(h, 0);
                } catch (java.util.NoSuchElementException e) {
                    // Not linked.
                }
                if (top && restore && !mFocus.isEmpty()) {
                    FocusHolder next = mFocus.get(mFocus.size() - 1);
                    next.mDucked = false;
                    next.dispatch(AudioManager.AUDIOFOCUS_GAIN);
                }
                return;
            }
        }
    }

    /**
     * requestAudioFocus(aa, focusReqType, cb, fd, clientId, callingPackageName,
     * attributionTag, flags, pcb, sdk, focusEnvToken).
     */
    public void requestAudioFocus(Parcel data, Parcel reply) {
        AudioAttributes aa = data.readTypedObject(AudioAttributes.CREATOR);
        int gain = data.readInt();
        IBinder cb = data.readStrongBinder();
        IAudioFocusDispatcher fd = IAudioFocusDispatcher.Stub.asInterface(data.readStrongBinder());
        String clientId = data.readString();
        data.readString();  // callingPackageName
        data.readString();  // attributionTag
        int flags = data.readInt();
        boolean duckable = (flags & AudioManager.AUDIOFOCUS_FLAG_PAUSES_ON_DUCKABLE_LOSS) == 0
                && (aa == null || aa.getContentType() != AudioAttributes.CONTENT_TYPE_SPEECH);
        if (cb == null || clientId == null || gain < AudioManager.AUDIOFOCUS_GAIN
                || gain > AudioManager.AUDIOFOCUS_GAIN_TRANSIENT_EXCLUSIVE) {
            returnInt(reply, AudioManager.AUDIOFOCUS_REQUEST_FAILED);
            return;
        }
        FocusHolder h = new FocusHolder(clientId, cb, fd, gain, Binder.getCallingUid(),
                duckable);
        try {
            cb.linkToDeath(h, 0);
        } catch (RemoteException e) {
            returnInt(reply, AudioManager.AUDIOFOCUS_REQUEST_FAILED);
            return;
        }
        synchronized (mFocus) {
            removeFocus(clientId, false);
            if (!mFocus.isEmpty()) {
                FocusHolder top = mFocus.get(mFocus.size() - 1);
                int loss = lossFor(gain);
                top.dispatch(loss);
                if (loss == AudioManager.AUDIOFOCUS_LOSS) {
                    removeFocus(top.mClientId, false);
                } else if (loss == AudioManager.AUDIOFOCUS_LOSS_TRANSIENT_CAN_DUCK
                        && top.mDuckable && top.mUid != h.mUid) {
                    top.mDucked = true;
                }
            }
            mFocus.add(h);
        }
        applyGains();
        returnInt(reply, AudioManager.AUDIOFOCUS_REQUEST_GRANTED);
    }

    /** abandonAudioFocus(fd, clientId, aa, callingPackageName, focusEnvToken). */
    public void abandonAudioFocus(Parcel data, Parcel reply) {
        data.readStrongBinder();
        String clientId = data.readString();
        if (clientId != null) {
            synchronized (mFocus) {
                removeFocus(clientId, true);
            }
        }
        applyGains();
        returnInt(reply, AudioManager.AUDIOFOCUS_REQUEST_GRANTED);
    }

    /** unregisterAudioFocusClient(clientId). */
    public void unregisterAudioFocusClient(Parcel data, Parcel reply) {
        String clientId = data.readString();
        if (clientId != null) {
            synchronized (mFocus) {
                removeFocus(clientId, false);
            }
        }
        returnVoid(reply);
    }

    public void getCurrentAudioFocus(Parcel data, Parcel reply) {
        synchronized (mFocus) {
            returnInt(reply, mFocus.isEmpty()
                    ? AudioManager.AUDIOFOCUS_NONE : mFocus.get(mFocus.size() - 1).mGain);
        }
    }

    // ---- sound effects

    /** No output to play them on. */
    public void loadSoundEffects(Parcel data, Parcel reply) {
        returnBoolean(reply, false);
    }

    public void unloadSoundEffects(Parcel data, Parcel reply) {}  // one-way

    /** Not loaded: dropped, as AudioService drops an effect it could not load. */
    public void playSoundEffect(Parcel data, Parcel reply) {}  // one-way

    public void playSoundEffectVolume(Parcel data, Parcel reply) {}  // one-way

    public void isHomeSoundEffectEnabled(Parcel data, Parcel reply) {
        returnBoolean(reply, false);
    }

    public void areNavigationRepeatSoundEffectsEnabled(Parcel data, Parcel reply) {
        returnBoolean(reply, false);
    }
}
