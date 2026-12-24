package org.andruna.services;

import android.app.ActivityManager;
import android.app.KeyguardManager;
import android.content.ComponentName;
import android.content.Context;
import android.content.Intent;
import android.content.pm.LauncherApps;
import android.credentials.CredentialManager;
import android.credentials.CredentialOption;
import android.credentials.GetCredentialException;
import android.credentials.GetCredentialRequest;
import android.credentials.PrepareGetCredentialResponse;
import android.location.Geocoder;
import android.media.AudioAttributes;
import android.media.AudioDeviceInfo;
import android.media.AudioManager;
import android.media.MediaRoute2Info;
import android.media.MediaRouter2;
import android.media.RouteDiscoveryPreference;
import android.os.Bundle;
import android.os.CancellationSignal;
import android.os.OutcomeReceiver;
import android.os.Process;
import android.os.SystemClock;
import android.os.UserManager;
import android.os.health.SystemHealthManager;
import android.os.health.UidHealthStats;
import android.view.View;
import android.view.WindowId;

import java.util.Arrays;
import java.util.List;
import java.util.concurrent.CountDownLatch;
import java.util.concurrent.TimeUnit;

/**
 * Calls that wait for the service's answer, and calls whose answer is never
 * null on Android: without one the app blocks or gets an exception.
 */
final class AnsweredCalls {
    private AnsweredCalls() {
    }

    static void run(MainActivity a) {
        // No geocoder: no addresses, at once (the wait for an answer is 15 s).
        a.call("geocoder", () -> {
            Geocoder g = new Geocoder(a);
            long t0 = SystemClock.elapsedRealtime();
            int from = g.getFromLocation(31.7767, 35.2345, 1).size();
            int name = g.getFromLocationName("Jerusalem", 1).size();
            return "from=" + from + " name=" + name + " at_once="
                    + (SystemClock.elapsedRealtime() - t0 < 5_000);
        });
        // No measurement of the app; the wait for an answer is 10 s.
        a.call("health_stats", () -> {
            SystemHealthManager m = a.getSystemService(SystemHealthManager.class);
            boolean measured = m.takeMyUidSnapshot().hasMeasurement(
                    UidHealthStats.MEASUREMENT_REALTIME_BATTERY_MS);
            String other;
            try {
                other = "" + m.takeUidSnapshot(Process.SYSTEM_UID);
            } catch (SecurityException e) {
                other = "SecurityException";
            }
            return "measured=" + measured + " other=" + other;
        });
        a.call("keyguard_dismiss", () -> {
            CountDownLatch done = new CountDownLatch(1);
            String[] answer = {"none"};
            a.getSystemService(KeyguardManager.class).requestDismissKeyguard(a,
                    new KeyguardManager.KeyguardDismissCallback() {
                        @Override
                        public void onDismissError() {
                            answer[0] = "error";
                            done.countDown();
                        }

                        @Override
                        public void onDismissSucceeded() {
                            answer[0] = "succeeded";
                            done.countDown();
                        }
                    });
            done.await(5, TimeUnit.SECONDS);
            return "answer=" + answer[0];
        });
        a.call("prepare_credential", () -> "password="
                + prepare(a, "android.credentials.TYPE_PASSWORD_CREDENTIAL") + " passkey="
                + prepare(a, "androidx.credentials.TYPE_PUBLIC_KEY_CREDENTIAL"));
        a.call("running_services", () -> {
            Intent echo = new Intent(a, EchoService.class);
            MainActivity.Connection c = new MainActivity.Connection();
            a.bindService(echo, c, Context.BIND_AUTO_CREATE);
            c.connected.await(5, TimeUnit.SECONDS);
            ComponentName name = new ComponentName(a, EchoService.class);
            ActivityManager am = a.getSystemService(ActivityManager.class);
            ActivityManager.RunningServiceInfo found = null;
            boolean own = true;
            for (ActivityManager.RunningServiceInfo i : am.getRunningServices(100)) {
                own &= i.uid == Process.myUid();
                found = name.equals(i.service) ? i : found;
            }
            String s = found == null ? "null" : "pid=" + (found.pid == Process.myPid())
                    + " process=" + a.getPackageName().equals(found.process)
                    + " started=" + found.started + " foreground=" + found.foreground
                    + " clients=" + found.clientCount + " since=" + (found.activeSince > 0
                            && found.activeSince <= SystemClock.elapsedRealtime());
            a.unbindService(c);
            boolean gone = MainActivity.waitFor(() -> am.getRunningServices(100).stream()
                    .noneMatch(i -> name.equals(i.service)));
            return s + " own=" + own + " none=" + am.getRunningServices(0).size()
                    + " gone=" + gone;
        });
        a.call("user_restrictions", () -> {
            UserManager um = a.getSystemService(UserManager.class);
            String other;
            try {
                other = "" + um.getApplicationRestrictions("android");
            } catch (SecurityException e) {
                other = "SecurityException";
            }
            return "user=" + um.getUserRestrictions().size() + " app="
                    + um.getApplicationRestrictions(a.getPackageName()).size()
                    + " other=" + other;
        });
        // The output the media usage plays to, when the PC has one.
        a.call("audio_routing", () -> {
            AudioManager am = a.getSystemService(AudioManager.class);
            List<AudioDeviceInfo> all = Arrays.asList(
                    am.getDevices(AudioManager.GET_DEVICES_OUTPUTS));
            List<AudioDeviceInfo> to = am.getAudioDevicesForAttributes(
                    new AudioAttributes.Builder().setUsage(AudioAttributes.USAGE_MEDIA).build());
            return "routed=" + (to.isEmpty() == all.isEmpty()) + " listed="
                    + all.containsAll(to);
        });
        a.call("media_router2", () -> {
            MediaRouter2 r = MediaRouter2.getInstance(a);
            MediaRouter2.RouteCallback cb = new MediaRouter2.RouteCallback() {
            };
            // Registers the router with the service.
            r.registerRouteCallback(a.getMainExecutor(), cb, new RouteDiscoveryPreference.Builder(
                    List.of(MediaRoute2Info.FEATURE_LIVE_AUDIO), false).build());
            MediaRouter2.RoutingController c = r.getSystemController();
            List<MediaRoute2Info> l = c.getSelectedRoutes();
            MediaRoute2Info route = l.get(0);
            String s = "routes=" + l.size() + " system=" + route.isSystemRoute() + " named="
                    + (route.getName().length() > 0) + " volume=" + (route.getVolume() >= 0
                            && route.getVolume() <= route.getVolumeMax()) + "/"
                    + route.getVolumeMax() + " released=" + c.isReleased();
            boolean discovered = MainActivity.waitFor(() -> r.getRoutes().size() == 1);
            r.unregisterRouteCallback(cb);
            return s + " discovered=" + discovered;
        });
        a.call("profiles", () -> "own=" + List.of(Process.myUserHandle()).equals(
                a.getSystemService(LauncherApps.class).getProfiles()));
        a.call("window_id", () -> {
            View v = a.getWindow().getDecorView();
            MainActivity.waitFor(v::isAttachedToWindow);
            WindowId id = v.getWindowId();
            return "same=" + id.equals(v.findViewById(android.R.id.content).getWindowId());
        });
    }

    /** What preparing a request for one credential of {@code type} answers. */
    private static String prepare(MainActivity a, String type) throws InterruptedException {
        CountDownLatch done = new CountDownLatch(1);
        String[] answer = {"none"};
        Bundle data = new Bundle();
        data.putString("androidx.credentials.BUNDLE_KEY_REQUEST_JSON", "{}");
        GetCredentialRequest request = new GetCredentialRequest.Builder(new Bundle())
                .addCredentialOption(new CredentialOption.Builder(type, data, new Bundle())
                        .build())
                .build();
        a.getSystemService(CredentialManager.class).prepareGetCredential(request,
                new CancellationSignal(), a.getMainExecutor(),
                new OutcomeReceiver<PrepareGetCredentialResponse, GetCredentialException>() {
                    @Override
                    public void onResult(PrepareGetCredentialResponse r) {
                        answer[0] = "prepared";
                        done.countDown();
                    }

                    @Override
                    public void onError(GetCredentialException e) {
                        answer[0] = e.getType().substring(e.getType().lastIndexOf('.') + 1);
                        done.countDown();
                    }
                });
        done.await(5, TimeUnit.SECONDS);
        return answer[0];
    }
}
