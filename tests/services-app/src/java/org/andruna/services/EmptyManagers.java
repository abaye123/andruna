package org.andruna.services;

import android.app.GameManager;
import android.app.GameState;
import android.app.GrammaticalInflectionManager;
import android.content.ComponentName;
import android.content.Intent;
import android.content.pm.CrossProfileApps;
import android.hardware.SensorPrivacyManager;
import android.hardware.usb.UsbManager;
import android.net.VpnService;
import android.os.DropBoxManager;
import android.os.UserHandle;
import android.security.FileIntegrityManager;

import java.util.concurrent.CompletableFuture;
import java.util.concurrent.TimeUnit;

/**
 * Managers every phone has, which apps use without a check, for things this
 * device has nothing of: a null manager is a NullPointerException here.
 */
final class EmptyManagers {
    static final int VPN_REQUEST = 31;
    /** The result code of the VPN question. */
    static final CompletableFuture<Integer> VPN_ANSWER = new CompletableFuture<>();

    private EmptyManagers() {
    }

    static void run(MainActivity a) {
        a.call("cross_profile", () -> {
            CrossProfileApps m = a.getSystemService(CrossProfileApps.class);
            String other = "started";
            try {
                m.startMainActivity(new ComponentName(a, MainActivity.class),
                        UserHandle.getUserHandleForUid(1_010_000));
            } catch (SecurityException e) {
                other = "SecurityException";
            }
            return "targets=" + m.getTargetUserProfiles().size() + " can="
                    + m.canInteractAcrossProfiles() + "/" + m.canRequestInteractAcrossProfiles()
                    + " other=" + other;
        });
        a.call("sensor_privacy", () -> {
            SensorPrivacyManager m = a.getSystemService(SensorPrivacyManager.class);
            return "camera=" + m.supportsSensorToggle(SensorPrivacyManager.Sensors.CAMERA)
                    + " microphone="
                    + m.supportsSensorToggle(SensorPrivacyManager.Sensors.MICROPHONE);
        });
        a.call("usb", () -> {
            UsbManager m = a.getSystemService(UsbManager.class);
            return "devices=" + m.getDeviceList().size() + " accessories="
                    + (m.getAccessoryList() == null ? "null" : "some");
        });
        a.call("vpn", () -> {
            Intent ask = VpnService.prepare(a);
            a.runOnUiThread(() -> a.startActivityForResult(ask, VPN_REQUEST));
            return "asks=true answer=" + VPN_ANSWER.get(10, TimeUnit.SECONDS);
        });
        // The manifest says that this app is a game.
        a.call("game", () -> {
            GameManager m = a.getSystemService(GameManager.class);
            m.setGameState(new GameState(false, GameState.MODE_CONTENT));
            return "mode=" + m.getGameMode();
        });
        a.call("grammar", () -> {
            GrammaticalInflectionManager m =
                    a.getSystemService(GrammaticalInflectionManager.class);
            return "own=" + m.getApplicationGrammaticalGender();
        });
        a.call("dropbox", () -> {
            DropBoxManager m = a.getSystemService(DropBoxManager.class);
            m.addText("andruna", "text");
            return "enabled=" + m.isTagEnabled("andruna") + " entry="
                    + (m.getNextEntry("andruna", 0) == null ? "null" : "some");
        });
        a.call("fs_verity", () -> "supported="
                + a.getSystemService(FileIntegrityManager.class).isApkVeritySupported());
    }
}
