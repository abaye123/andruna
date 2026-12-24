package org.andruna.services;

import android.content.BroadcastReceiver;
import android.content.Context;
import android.content.Intent;
import android.content.IntentFilter;
import android.media.AudioDeviceInfo;
import android.media.AudioManager;

import java.util.List;
import java.util.concurrent.CopyOnWriteArrayList;

/** What an app sets for a call (ADR 0273), with and without a sound device. */
final class CallAudio {
    private CallAudio() {
    }

    static void run(MainActivity a) {
        AudioManager am = a.getSystemService(AudioManager.class);
        a.call("call_mode", () -> {
            List<Integer> heard = new CopyOnWriteArrayList<>();
            AudioManager.OnModeChangedListener l = heard::add;
            am.addOnModeChangedListener(Runnable::run, l);
            StringBuilder s = new StringBuilder("modes=" + am.getMode());
            // Ringing, a call, a phone call (not an app's to set), the end.
            for (int mode : new int[] {AudioManager.MODE_RINGTONE,
                    AudioManager.MODE_IN_COMMUNICATION, AudioManager.MODE_IN_CALL,
                    AudioManager.MODE_NORMAL}) {
                am.setMode(mode);
                s.append(',').append(am.getMode());
            }
            MainActivity.waitFor(() -> heard.size() >= 3);
            am.removeOnModeChangedListener(l);
            return s + " heard=" + heard;
        });
        a.call("call_microphone", () -> {
            List<Boolean> heard = new CopyOnWriteArrayList<>();
            BroadcastReceiver r = receiver(a, AudioManager.ACTION_MICROPHONE_MUTE_CHANGED,
                    i -> heard.add(am.isMicrophoneMute()));
            boolean before = am.isMicrophoneMute();
            am.setMicrophoneMute(true);
            am.setMicrophoneMute(true);
            boolean muted = am.isMicrophoneMute();
            MainActivity.waitFor(() -> heard.size() >= 1);
            am.setMicrophoneMute(false);
            MainActivity.waitFor(() -> heard.size() >= 2);
            a.unregisterReceiver(r);
            return "muted=" + before + "," + muted + "," + am.isMicrophoneMute() + " heard="
                    + heard;
        });
        a.call("call_device", () -> {
            AudioDeviceInfo now = am.getCommunicationDevice();
            List<AudioDeviceInfo> all = am.getAvailableCommunicationDevices();
            boolean accepted = true;
            for (AudioDeviceInfo d : all) {
                accepted &= am.setCommunicationDevice(d);
            }
            am.clearCommunicationDevice();
            boolean speaker = now != null
                    && now.getType() == AudioDeviceInfo.TYPE_BUILTIN_SPEAKER;
            am.setSpeakerphoneOn(true);
            boolean on = am.isSpeakerphoneOn();
            am.setSpeakerphoneOn(false);
            return "listed=" + all.equals(now == null ? List.of() : List.of(now)) + " accepted="
                    + accepted + " speakerphone=" + (on == speaker) + " off="
                    + !am.isSpeakerphoneOn();
        });
        a.call("call_bluetooth", () -> {
            List<Integer> states = new CopyOnWriteArrayList<>();
            BroadcastReceiver r = receiver(a, AudioManager.ACTION_SCO_AUDIO_STATE_UPDATED,
                    i -> states.add(i.getIntExtra(AudioManager.EXTRA_SCO_AUDIO_STATE, -9)));
            am.startBluetoothSco();
            MainActivity.waitFor(() -> states.size() >= 2);
            am.stopBluetoothSco();
            a.unregisterReceiver(r);
            return "states=" + states + " on=" + am.isBluetoothScoOn();
        });
    }

    private static BroadcastReceiver receiver(Context c, String action,
            java.util.function.Consumer<Intent> f) {
        BroadcastReceiver r = new BroadcastReceiver() {
            @Override
            public void onReceive(Context context, Intent i) {
                f.accept(i);
            }
        };
        c.registerReceiver(r, new IntentFilter(action), Context.RECEIVER_NOT_EXPORTED);
        return r;
    }
}
