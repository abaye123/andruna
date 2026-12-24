package org.andruna.services;

import android.accounts.AccountManager;
import android.app.Activity;
import android.app.ActivityManager;
import android.app.AppOpsManager;
import android.app.DownloadManager;
import android.app.KeyguardManager;
import android.app.LocaleManager;
import android.app.UiModeManager;
import android.app.role.RoleManager;
import android.app.usage.UsageStatsManager;
import android.content.BroadcastReceiver;
import android.content.ComponentName;
import android.content.Context;
import android.content.Intent;
import android.content.IntentFilter;
import android.content.ServiceConnection;
import android.content.pm.ActivityInfo;
import android.content.pm.PackageManager;
import android.content.res.Configuration;
import android.graphics.Rect;
import android.hardware.Sensor;
import android.hardware.SensorManager;
import android.hardware.camera2.CameraManager;
import android.hardware.input.InputManager;
import android.location.LocationManager;
import android.media.MediaRouter;
import android.media.metrics.MediaMetricsManager;
import android.net.ConnectivityManager;
import android.net.Network;
import android.net.Uri;
import android.provider.Settings;
import android.os.BatteryManager;
import android.os.Bundle;
import android.os.Environment;
import android.os.IBinder;
import android.os.LocaleList;
import android.os.Process;
import android.os.VibrationEffect;
import android.os.Vibrator;
import android.os.VibratorManager;
import android.os.storage.StorageManager;
import android.print.PrintManager;
import android.telephony.CarrierConfigManager;
import android.telephony.PhoneStateListener;
import android.telephony.PreciseDataConnectionState;
import android.telephony.ServiceState;
import android.telephony.SignalStrength;
import android.telephony.SubscriptionManager;
import android.telephony.TelephonyCallback;
import android.telephony.TelephonyDisplayInfo;
import android.telephony.TelephonyManager;
import android.telephony.ims.ImsManager;
import android.util.Log;
import android.view.LayoutInflater;
import android.view.MotionEvent;
import android.view.VelocityTracker;
import android.view.View;
import android.view.accessibility.AccessibilityManager;
import android.view.accessibility.CaptioningManager;
import android.view.textservice.SentenceSuggestionsInfo;
import android.view.textservice.SpellCheckerSession;
import android.view.textservice.SuggestionsInfo;
import android.view.textservice.TextServicesManager;

import java.util.List;
import java.util.concurrent.atomic.AtomicInteger;
import java.io.File;
import java.io.FileOutputStream;
import java.util.concurrent.CountDownLatch;
import java.util.concurrent.TimeUnit;

/**
 * Asks for every system service that apps ask for by name (the services
 * of ADR 0139) and makes the calls apps make right after: each result is
 * logged as a warning ("services: <name> ..."), which sysd's log keeps;
 * crates/andruna-sysd/tests/system_services.rs reads them. A manager that
 * is null is reported "null"; an exception is reported with its class.
 */
public class MainActivity extends Activity {
    static final String TAG = "ServicesApp";

    void report(String what) {
        Log.w(TAG, "services: " + what);
    }

    interface Probe {
        String run(Object manager) throws Exception;
    }

    /**
     * Generates an AES key needing the user's authentication and encrypts
     * with it: "ok", or the simple names of what was thrown (the cause too).
     */
    static String authKey(String alias, int timeoutSeconds, int types) {
        try {
            javax.crypto.KeyGenerator g = javax.crypto.KeyGenerator.getInstance(
                    android.security.keystore.KeyProperties.KEY_ALGORITHM_AES, "AndroidKeyStore");
            g.init(new android.security.keystore.KeyGenParameterSpec.Builder(alias,
                    android.security.keystore.KeyProperties.PURPOSE_ENCRYPT)
                    .setBlockModes(android.security.keystore.KeyProperties.BLOCK_MODE_GCM)
                    .setEncryptionPaddings(
                            android.security.keystore.KeyProperties.ENCRYPTION_PADDING_NONE)
                    .setUserAuthenticationRequired(true)
                    .setUserAuthenticationParameters(timeoutSeconds, types)
                    .build());
            javax.crypto.SecretKey k;
            try {
                k = g.generateKey();
            } catch (Throwable t) {
                return "generate:" + names(t);
            }
            javax.crypto.Cipher c = javax.crypto.Cipher.getInstance("AES/GCM/NoPadding");
            try {
                c.init(javax.crypto.Cipher.ENCRYPT_MODE, k);
            } catch (Throwable t) {
                return "init:" + names(t);
            }
            try {
                c.doFinal(new byte[16]);
                return "ok";
            } catch (Throwable t) {
                return "use:" + names(t);
            }
        } catch (Throwable t) {
            return "setup:" + names(t);
        }
    }

    static String names(Throwable t) {
        String s = t.getClass().getSimpleName();
        return t.getCause() == null ? s : s + "/" + t.getCause().getClass().getSimpleName();
    }

    void probe(String name, Probe p) {
        Object m;
        try {
            m = getSystemService(name);
        } catch (Throwable t) {
            report(name + " get threw " + t.getClass().getName() + ": " + t.getMessage());
            return;
        }
        if (m == null) {
            report(name + " null");
            return;
        }
        try {
            report(name + " " + p.run(m));
        } catch (Throwable t) {
            report(name + " threw " + t.getClass().getName() + ": " + t.getMessage());
        }
    }

    @Override
    protected void onCreate(Bundle b) {
        super.onCreate(b);
        new Thread(this::probes).start();
    }

    /** A configuration change with a new locale reached the activity. */
    volatile boolean mConfigChanged;

    @Override
    public void onConfigurationChanged(Configuration c) {
        super.onConfigurationChanged(c);
        if (hebrew(first(c))) {
            mConfigChanged = true;
        }
    }

    static String first(Configuration c) {
        LocaleList l = c.getLocales();
        return l.isEmpty() ? "-" : l.get(0).toLanguageTag();
    }

    /** The first locale of {@code c}'s configuration, as a language tag. */
    static String firstLocale(Context c) {
        return first(c.getResources().getConfiguration());
    }

    /** Hebrew, in its tag or its legacy one. */
    static boolean hebrew(String tag) {
        return tag.startsWith("he") || tag.startsWith("iw");
    }

    static boolean isHebrew(Context c) {
        return hebrew(firstLocale(c));
    }

    void probes() {
        // The system locales as the app sees them (ADR 0139), before the
        // locale probe below sets the app's own.
        Configuration loc = getResources().getConfiguration();
        report("locales config=[" + loc.getLocales().toLanguageTags() + "] default=["
                + LocaleList.getDefault().toLanguageTags() + "] java="
                + java.util.Locale.getDefault().toLanguageTag() + " icu="
                + android.icu.util.ULocale.getDefault().toLanguageTag() + " dir="
                + (loc.getLayoutDirection() == android.view.View.LAYOUT_DIRECTION_RTL ? "rtl" : "ltr")
                + " string=" + getString(R.string.locale_probe));
        probe(Context.ACCESSIBILITY_SERVICE, o -> {
            AccessibilityManager m = (AccessibilityManager) o;
            boolean added = m.addAccessibilityStateChangeListener(e -> { });
            return "enabled=" + m.isEnabled() + " touch=" + m.isTouchExplorationEnabled()
                    + " services=" + m.getEnabledAccessibilityServiceList(-1).size()
                    + " listener=" + added;
        });
        probe(Context.LAYOUT_INFLATER_SERVICE, o -> "ok=" + (o instanceof LayoutInflater));
        probe(Context.UI_MODE_SERVICE, o -> {
            UiModeManager m = (UiModeManager) o;
            int night = getResources().getConfiguration().uiMode
                    & Configuration.UI_MODE_NIGHT_MASK;
            return "type=" + m.getCurrentModeType() + " night=" + m.getNightMode()
                    + " config_night=" + (night == Configuration.UI_MODE_NIGHT_YES);
        });
        probe(Context.LOCALE_SERVICE, o -> {
            LocaleManager m = (LocaleManager) o;
            String sys = m.getSystemLocales().toLanguageTags();
            String before = m.getApplicationLocales().toLanguageTags();
            CountDownLatch announced = new CountDownLatch(1);
            BroadcastReceiver r = new BroadcastReceiver() {
                @Override
                public void onReceive(Context c, Intent i) {
                    announced.countDown();
                }
            };
            registerReceiver(r, new IntentFilter(Intent.ACTION_LOCALE_CHANGED),
                    Context.RECEIVER_NOT_EXPORTED);
            m.setApplicationLocales(LocaleList.forLanguageTags("he-IL"));
            // The app runs with them: the process's and the activity's
            // configuration (the activity handles locale, so it is not
            // relaunched), and ACTION_LOCALE_CHANGED announces them.
            long end = System.currentTimeMillis() + 10_000;
            while (System.currentTimeMillis() < end && !(isHebrew(getApplicationContext())
                    && isHebrew(this) && mConfigChanged)) {
                Thread.sleep(20);
            }
            boolean got = announced.await(10, TimeUnit.SECONDS);
            unregisterReceiver(r);
            return "system=" + (sys.isEmpty() ? "-" : "set") + " app_before=[" + before
                    + "] app_after=[" + m.getApplicationLocales().toLanguageTags()
                    + "] process=" + firstLocale(getApplicationContext())
                    + " activity=" + firstLocale(this) + " rtl=" + (getResources()
                            .getConfiguration().getLayoutDirection() == View.LAYOUT_DIRECTION_RTL)
                    + " changed=" + mConfigChanged + " broadcast=" + got;
        });
        probe(Context.PRINT_SERVICE, o -> "jobs=" + ((PrintManager) o).getPrintJobs().size());
        probe(Context.TEXT_SERVICES_MANAGER_SERVICE, o -> {
            TextServicesManager m = (TextServicesManager) o;
            SpellCheckerSession.SpellCheckerSessionListener l =
                    new SpellCheckerSession.SpellCheckerSessionListener() {
                @Override
                public void onGetSuggestions(SuggestionsInfo[] results) {
                }

                @Override
                public void onGetSentenceSuggestions(SentenceSuggestionsInfo[] results) {
                }
            };
            return "enabled=" + m.isSpellCheckerEnabled() + " current="
                    + m.getCurrentSpellCheckerInfo() + " checkers="
                    + m.getEnabledSpellCheckerInfos().size() + " session="
                    + m.newSpellCheckerSession(
                            new SpellCheckerSession.SpellCheckerSessionParams.Builder()
                                    .setShouldReferToSpellCheckerLanguageSettings(true).build(),
                            Runnable::run, l) + "/"
                    + m.newSpellCheckerSession(
                            new SpellCheckerSession.SpellCheckerSessionParams.Builder()
                                    .setLocale(java.util.Locale.US).build(), Runnable::run, l);
        });
        // Not a public name: PermissionManager asks for it in every app.
        probe("legacy_permission", o -> o.getClass().getSimpleName());
        probe(Context.SENSOR_SERVICE, o -> {
            SensorManager m = (SensorManager) o;
            return "sensors=" + m.getSensorList(Sensor.TYPE_ALL).size() + " accelerometer="
                    + (m.getDefaultSensor(Sensor.TYPE_ACCELEROMETER) != null);
        });
        probe(Context.VIBRATOR_SERVICE, o -> {
            Vibrator v = (Vibrator) o;
            v.vibrate(VibrationEffect.createOneShot(10, VibrationEffect.DEFAULT_AMPLITUDE));
            return "has=" + v.hasVibrator();
        });
        probe(Context.VIBRATOR_MANAGER_SERVICE, o -> {
            VibratorManager m = (VibratorManager) o;
            return "ids=" + m.getVibratorIds().length + " default="
                    + m.getDefaultVibrator().hasVibrator();
        });
        probe(Context.KEYGUARD_SERVICE, o -> {
            KeyguardManager m = (KeyguardManager) o;
            return "locked=" + m.isKeyguardLocked() + " secure=" + m.isDeviceSecure();
        });
        // Windows Hello (ADR 0169): what this PC offers, and keys that need
        // the user's authentication. No prompt is shown.
        probe(Context.BIOMETRIC_SERVICE, o -> {
            android.hardware.biometrics.BiometricManager m =
                    (android.hardware.biometrics.BiometricManager) o;
            int weak = android.hardware.biometrics.BiometricManager.Authenticators.BIOMETRIC_WEAK;
            int strong =
                    android.hardware.biometrics.BiometricManager.Authenticators.BIOMETRIC_STRONG;
            int cred =
                    android.hardware.biometrics.BiometricManager.Authenticators.DEVICE_CREDENTIAL;
            return "weak=" + m.canAuthenticate(weak) + " strong=" + m.canAuthenticate(strong)
                    + " credential=" + m.canAuthenticate(cred)
                    + " strong_or_credential=" + m.canAuthenticate(strong | cred);
        });
        report("auth_key timed=" + authKey("timed", 30,
                android.security.keystore.KeyProperties.AUTH_DEVICE_CREDENTIAL
                        | android.security.keystore.KeyProperties.AUTH_BIOMETRIC_STRONG)
                + " per_use=" + authKey("each", 0,
                        android.security.keystore.KeyProperties.AUTH_DEVICE_CREDENTIAL
                                | android.security.keystore.KeyProperties.AUTH_BIOMETRIC_STRONG)
                + " biometric_only=" + authKey("bio", 0,
                        android.security.keystore.KeyProperties.AUTH_BIOMETRIC_STRONG));
        probe(Context.TELEPHONY_SERVICE, o -> {
            TelephonyManager m = (TelephonyManager) o;
            return "type=" + m.getPhoneType() + " sim=" + m.getSimState() + " operator=["
                    + m.getNetworkOperatorName() + "] country=[" + m.getSimCountryIso() + "]";
        });
        probe(Context.CAPTIONING_SERVICE, o -> {
            CaptioningManager m = (CaptioningManager) o;
            return "enabled=" + m.isEnabled() + " scale=" + m.getFontScale();
        });
        probe(Context.MEDIA_METRICS_SERVICE, o -> {
            MediaMetricsManager m = (MediaMetricsManager) o;
            return "session=" + (m.createPlaybackSession().getSessionId() != null);
        });
        probe(Context.BATTERY_SERVICE, o -> {
            BatteryManager m = (BatteryManager) o;
            Intent sticky = registerReceiver(null, new IntentFilter(Intent.ACTION_BATTERY_CHANGED));
            return "capacity=" + m.getIntProperty(BatteryManager.BATTERY_PROPERTY_CAPACITY)
                    + " charging=" + m.isCharging() + " sticky=" + (sticky != null)
                    + (sticky != null ? " level=" + sticky.getIntExtra(BatteryManager.EXTRA_LEVEL, -1)
                            + " scale=" + sticky.getIntExtra(BatteryManager.EXTRA_SCALE, -1)
                            + " present=" + sticky.getBooleanExtra(BatteryManager.EXTRA_PRESENT, false)
                            : "");
        });
        probe(Context.CAMERA_SERVICE, o -> "cameras=" + ((CameraManager) o).getCameraIdList().length);
        probe(Context.DOWNLOAD_SERVICE, o -> {
            DownloadManager m = (DownloadManager) o;
            // Nothing listens at the address, so no internet is used; the
            // download is known until it is removed (download_app.rs
            // downloads for real).
            long id = m.enqueue(new DownloadManager.Request(
                    android.net.Uri.parse("http://127.0.0.1:9/file.txt")));
            android.database.Cursor c = m.query(new DownloadManager.Query().setFilterById(id));
            boolean known = c != null && c.moveToFirst();
            if (c != null) {
                c.close();
            }
            int removed = m.remove(id);
            c = m.query(new DownloadManager.Query().setFilterById(id));
            int left = c != null ? c.getCount() : -1;
            if (c != null) {
                c.close();
            }
            return "enqueued=" + (id > 0) + " known=" + known + " removed=" + removed
                    + " left=" + left;
        });
        probe(Context.MEDIA_ROUTER_SERVICE, o -> {
            MediaRouter m = (MediaRouter) o;
            return "routes=" + m.getRouteCount();
        });
        probe(Context.ROLE_SERVICE, o -> {
            RoleManager m = (RoleManager) o;
            return "home_available=" + m.isRoleAvailable(RoleManager.ROLE_HOME) + " browser_held="
                    + m.isRoleHeld(RoleManager.ROLE_BROWSER);
        });
        probe(Context.STORAGE_SERVICE, o -> {
            StorageManager m = (StorageManager) o;
            return "volumes=" + m.getStorageVolumes().size() + " primary="
                    + m.getPrimaryStorageVolume().getState();
        });
        probe(Context.USAGE_STATS_SERVICE, o -> {
            UsageStatsManager m = (UsageStatsManager) o;
            long now = System.currentTimeMillis();
            return "stats=" + m.queryUsageStats(UsageStatsManager.INTERVAL_DAILY, now - 86_400_000L, now).size()
                    + " inactive=" + m.isAppInactive(getPackageName());
        });
        telephonyListeners();
        calls();
        apacheHttp();
        netstats();
        uriHandoff();
        platformValues();
        new FrameworkApis(this).run();
        new ContactsProbe(this).run();
        stackOverflows();
        // Last: the user's answer on all files access (ADR 0146). The
        // test allows it in sysd's dialog.
        runOnUiThread(() -> {
            try {
                mAwaitingResume = true;
                startActivityForResult(new Intent(
                        Settings.ACTION_MANAGE_APP_ALL_FILES_ACCESS_PERMISSION,
                        Uri.parse("package:" + getPackageName())), ALL_FILES_REQUEST);
            } catch (Throwable t) {
                mAwaitingResume = false;
                report("all_files_open threw " + t.getClass().getName());
                report("done");
                finish();
            }
        });
    }

    /** What resolveActivity answers for {@code i}: its package, or null. */
    String resolved(Intent i) {
        android.content.pm.ResolveInfo ri = getPackageManager().resolveActivity(i,
                PackageManager.MATCH_DEFAULT_ONLY);
        return ri == null || ri.activityInfo == null ? "null" : ri.activityInfo.packageName;
    }

    /** startActivity of {@code i}: "ok" or the exception's class. */
    String start(Intent i) {
        try {
            startActivity(i);
            return "ok";
        } catch (Throwable t) {
            return t.getClass().getName();
        }
    }

    /**
     * Implicit intents no installed app handles go to Windows' handler for
     * their scheme (ADR 0160): resolveActivity and queryIntentActivities
     * report the system handler exactly when startActivity will open the
     * URI; ACTION_CALL, Android's own schemes and denied ones resolve to
     * nothing and throw ActivityNotFoundException.
     */
    void uriHandoff() {
        PackageManager pm = getPackageManager();
        try {
            Intent web = new Intent(Intent.ACTION_VIEW,
                    Uri.parse("https://example.org/andruna-test?q=a b"))
                    .addCategory(Intent.CATEGORY_BROWSABLE);
            List<android.content.pm.ResolveInfo> all = pm.queryIntentActivities(web,
                    PackageManager.MATCH_DEFAULT_ONLY);
            android.content.pm.ResolveInfo ri = pm.resolveActivity(web,
                    PackageManager.MATCH_DEFAULT_ONLY);
            String label = ri != null ? String.valueOf(ri.loadLabel(pm)) : "";
            report("uri_view resolve=" + resolved(web) + " query=" + all.size()
                    + " labeled=" + !label.isEmpty() + " start=" + start(web));
            // Custom Tabs: no browser offers the service, so the bind fails
            // and the library falls back to a plain VIEW with its extras.
            String browser = ri != null ? ri.activityInfo.packageName : "none";
            Intent service = new Intent("android.support.customtabs.action.CustomTabsService")
                    .setPackage(browser);
            boolean bound = bindService(service, new ServiceConnection() {
                @Override
                public void onServiceConnected(ComponentName name, IBinder s) { }

                @Override
                public void onServiceDisconnected(ComponentName name) { }
            }, Context.BIND_AUTO_CREATE);
            Intent tab = new Intent(Intent.ACTION_VIEW, Uri.parse("https://example.org/custom-tab"));
            Bundle extras = new Bundle();
            extras.putBinder("android.support.customtabs.extra.SESSION", null);
            tab.putExtras(extras);
            report("uri_custom_tabs services=" + pm.queryIntentServices(service, 0).size()
                    + " bound=" + bound + " start=" + start(tab));
            Intent market = new Intent(Intent.ACTION_VIEW,
                    Uri.parse("market://details?id=" + getPackageName()));
            report("uri_market resolve=" + resolved(market) + " start=" + start(market));
            Intent sendto = new Intent(Intent.ACTION_SENDTO, Uri.parse("mailto:a@example.org"))
                    .putExtra(Intent.EXTRA_SUBJECT, "Hi there");
            Intent picture = new Intent(android.provider.MediaStore.ACTION_IMAGE_CAPTURE);
            report("image_capture resolve=" + resolved(picture) + " start=" + start(picture));
            report("uri_mailto resolve=" + resolved(sendto) + " start=" + start(sendto));
            // Windows Settings' page for the same settings (ADR 0186).
            Intent settings = new Intent(Settings.ACTION_BLUETOOTH_SETTINGS);
            report("uri_settings resolve=" + resolved(settings) + " start=" + start(settings));
            // Access no page of Windows gives: Andruna tells the user
            // (ADR 0202). Every phone has these pages.
            for (String access : new String[] {Settings.ACTION_USAGE_ACCESS_SETTINGS,
                    Settings.ACTION_MANAGE_UNKNOWN_APP_SOURCES,
                    Settings.ACTION_REQUEST_IGNORE_BATTERY_OPTIMIZATIONS}) {
                Intent page = new Intent(access, Uri.parse("package:" + getPackageName()));
                report("uri_settings_access " + access.substring(access.lastIndexOf('.') + 1)
                        + " resolve=" + resolved(page) + " start=" + start(page));
            }
            // No device has these: an unknown page, an account of a type
            // nobody adds; and an app's own use of the schemes behind it.
            Intent unknown = new Intent("android.settings.NO_SUCH_SETTINGS");
            report("uri_settings_none resolve=" + resolved(unknown) + " start=" + start(unknown));
            Intent account = new Intent(Settings.ACTION_ADD_ACCOUNT)
                    .putExtra(Settings.EXTRA_ACCOUNT_TYPES, new String[] {"org.example.account"});
            report("uri_settings_none resolve=" + resolved(account) + " start=" + start(account));
            for (String own : new String[] {"ms-settings:bluetooth",
                    "android.settings:BLUETOOTH_SETTINGS"}) {
                Intent view = new Intent(Intent.ACTION_VIEW, Uri.parse(own));
                report("uri_settings_own resolve=" + resolved(view) + " start=" + start(view));
            }
            Intent call = new Intent(Intent.ACTION_CALL, Uri.parse("tel:+97230000000"));
            report("uri_call resolve=" + resolved(call) + " start=" + start(call));
            Intent file = new Intent(Intent.ACTION_VIEW,
                    Uri.parse("file:///C:/Windows/System32/notepad.exe"));
            report("uri_file resolve=" + resolved(file) + " start=" + start(file));
            Intent denied = new Intent(Intent.ACTION_VIEW, Uri.parse("ms-msdt:/id PCWDiagnostic"));
            report("uri_denied resolve=" + resolved(denied) + " start=" + start(denied));
            Intent none = new Intent(Intent.ACTION_VIEW, Uri.parse("andruna-no-handler:x"));
            report("uri_none resolve=" + resolved(none) + " query="
                    + pm.queryIntentActivities(none, 0).size() + " start=" + start(none));
            // sysd opens at most five in ten seconds for an app.
            android.os.SystemClock.sleep(10_500);
            Intent event = new Intent(Intent.ACTION_INSERT,
                    android.provider.CalendarContract.Events.CONTENT_URI)
                    .putExtra("title", "פגישה")
                    .putExtra("beginTime", 1798102800000L)
                    .putExtra("endTime", 1798106400000L);
            report("uri_event resolve=" + resolved(event) + " start=" + start(event));
        } catch (Throwable t) {
            report("uri_view threw " + t.getClass().getName() + ": " + t.getMessage());
        }
    }

    static int sDepth;

    static void recurse() {
        sDepth++;
        recurse();
    }

    /**
     * Endless recursion ends in a StackOverflowError the app can catch, not
     * in the end of its process (ADR 0205). The interpreter throws it by
     * itself; compiled code gets it from a fault below the stack pointer,
     * which Windows' exception dispatch must have room for. Compiled frames
     * are many times smaller, so the depth tells which of the two ran: the
     * recursion repeats until it is compiled, and then a few times more.
     */
    void stackOverflows() {
        int[] caught = new int[2];
        int[] deepest = new int[1];
        Thread t = new Thread(() -> {
            long end = System.nanoTime() + 30_000_000_000L;
            while (caught[1] < 5 && System.nanoTime() < end) {
                sDepth = 0;
                try {
                    recurse();
                } catch (StackOverflowError e) {
                    caught[sDepth > 20_000 ? 1 : 0]++;
                    deepest[0] = Math.max(deepest[0], sDepth);
                }
            }
        }, "overflow");
        t.start();
        try {
            t.join();
        } catch (InterruptedException e) {
            report("stack_overflow interrupted");
            return;
        }
        report("stack_overflow compiled=" + caught[1] + " interpreted=" + caught[0]
                + " deepest=" + deepest[0]);
    }

    /** Platform values whose absence ended users' apps. */
    void platformValues() {
        StringBuilder unset = new StringBuilder();
        for (String name : new String[] {"ANDROID_ROOT", "ANDROID_DATA", "ANDROID_ASSETS",
                "ANDROID_STORAGE", "ANDROID_ART_ROOT", "ANDROID_I18N_ROOT",
                "ANDROID_TZDATA_ROOT", "EXTERNAL_STORAGE", "ASEC_MOUNTPOINT", "DOWNLOAD_CACHE",
                "BOOTCLASSPATH", "PATH", "TMPDIR"}) {
            if (System.getenv(name) == null) {
                unset.append(' ').append(name);
            }
        }
        report("environment unset=[" + unset + "] external="
                + new java.io.File(String.valueOf(System.getenv("EXTERNAL_STORAGE")))
                        .isDirectory());
        try {
            // A process starts with its standard descriptors open, so no
            // file of the app gets number 0.
            report("stdin open=" + !android.system.Os.readlink("/proc/self/fd/0").isEmpty());
        } catch (Throwable t) {
            report("stdin threw " + t);
        }
        String id = Settings.Secure.getString(getContentResolver(), Settings.Secure.ANDROID_ID);
        String again = Settings.Secure.getString(getContentResolver(),
                Settings.Secure.ANDROID_ID);
        report("android_id valid=" + (id != null && id.matches("[0-9a-f]{16}"))
                + " stable=" + (id != null && id.equals(again)));
        try {
            android.content.pm.PackageInstaller i = getPackageManager().getPackageInstaller();
            String created;
            try {
                created = "session " + i.createSession(
                        new android.content.pm.PackageInstaller.SessionParams(
                                android.content.pm.PackageInstaller.SessionParams
                                        .MODE_FULL_INSTALL));
            } catch (Throwable t) {
                created = t.getClass().getName();
            }
            report("package_installer all=" + i.getAllSessions().size() + " mine="
                    + i.getMySessions().size() + " create=" + created);
        } catch (Throwable t) {
            report("package_installer threw " + t);
        }
        try {
            java.net.NetworkInterface lo = java.net.NetworkInterface.getByName("lo");
            int others = 0;
            boolean named = true;
            for (java.net.NetworkInterface n : java.util.Collections.list(
                    java.net.NetworkInterface.getNetworkInterfaces())) {
                named &= n.getName().matches("lo|(wlan|eth|rmnet|tun|lo)[0-9]+")
                        && n.isUp() && n.getHardwareAddress() == null;
                others += n.isLoopback() ? 0 : 1;
            }
            report("interfaces lo=" + (lo != null && lo.isLoopback() && lo.isUp()
                    && java.util.Collections.list(lo.getInetAddresses()).contains(
                            java.net.InetAddress.getByName("127.0.0.1")))
                    + " named=" + named + " others=" + others);
        } catch (Throwable t) {
            report("interfaces threw " + t);
        }
        probe(Context.RESTRICTIONS_SERVICE, o -> {
            android.content.RestrictionsManager m = (android.content.RestrictionsManager) o;
            return "empty=" + m.getApplicationRestrictions().isEmpty() + " provider="
                    + m.hasRestrictionsProvider();
        });
    }

    static final int ALL_FILES_REQUEST = 7;
    static final int ADD_ACCOUNT_REQUEST = 8;
    static final int CHOOSE_ACCOUNT_REQUEST = 9;
    int mAccountsClosed;

    private int accounts() {
        return AccountManager.get(this).getAccountsByType("com.google").length;
    }

    private void chooseAccount() {
        Intent choose = AccountManager.newChooseAccountIntent(null, null,
                new String[] {"com.google"}, null, null, null, null);
        report("choose_account resolve=" + resolved(choose) + " sees=" + accounts());
        startActivityForResult(choose, CHOOSE_ACCOUNT_REQUEST);
    }

    boolean mAwaitingResume;
    boolean mResultSeen;
    long mAccountAsked;

    @Override
    protected void onActivityResult(int requestCode, int resultCode, Intent data) {
        if (requestCode == EmptyManagers.VPN_REQUEST) {
            EmptyManagers.VPN_ANSWER.complete(resultCode);
            return;
        }
        if (requestCode == ADD_ACCOUNT_REQUEST) {
            report("add_account_result code=" + resultCode + " waited="
                    + (android.os.SystemClock.uptimeMillis() - mAccountAsked >= 1000));
            // The app sees the account once the user chose it (ADR 0238).
            // The first question is closed without a choice.
            chooseAccount();
            return;
        }
        if (requestCode == CHOOSE_ACCOUNT_REQUEST) {
            report("choose_account code=" + resultCode + " name="
                    + (data != null ? data.getStringExtra(AccountManager.KEY_ACCOUNT_NAME) : null)
                    + " type="
                    + (data != null ? data.getStringExtra(AccountManager.KEY_ACCOUNT_TYPE) : null)
                    + " sees=" + accounts());
            if (resultCode == RESULT_CANCELED && ++mAccountsClosed < 2) {
                chooseAccount();
                return;
            }
            report("done");
            finish();
            return;
        }
        if (requestCode == ALL_FILES_REQUEST) {
            mResultSeen = true;
            report("all_files_result code=" + resultCode + " data=" + (data != null)
                    + " manager=" + Environment.isExternalStorageManager());
        }
    }

    @Override
    protected void onResume() {
        super.onResume();
        if (mAwaitingResume && mResultSeen) {
            mAwaitingResume = false;
            report("all_files_resumed manager=" + Environment.isExternalStorageManager());
            // Andruna's Google sign-in (ADR 0202), waited for.
            Intent account = new Intent(Settings.ACTION_ADD_ACCOUNT).putExtra(
                    Settings.EXTRA_ACCOUNT_TYPES, new String[] {"org.example", "com.google"});
            report("add_account resolve=" + resolved(account));
            mAccountAsked = android.os.SystemClock.uptimeMillis();
            try {
                startActivityForResult(account, ADD_ACCOUNT_REQUEST);
                return;
            } catch (android.content.ActivityNotFoundException e) {
                report("add_account threw " + e.getClass().getName());
            }
            report("done");
            finish();
        }
    }

    /** Counts the calls of every telephony state listener. */
    static final class StateCallback extends TelephonyCallback implements
            TelephonyCallback.ServiceStateListener, TelephonyCallback.SignalStrengthsListener,
            TelephonyCallback.DataConnectionStateListener, TelephonyCallback.DisplayInfoListener,
            TelephonyCallback.CallStateListener {
        final AtomicInteger calls = new AtomicInteger();
        final StringBuffer seen = new StringBuffer();

        void saw(String what) {
            calls.incrementAndGet();
            seen.append(' ').append(what);
        }

        @Override
        public void onServiceStateChanged(ServiceState s) {
            saw("service=" + s.getState());
        }

        @Override
        public void onSignalStrengthsChanged(SignalStrength s) {
            saw("signal=" + s.getLevel());
        }

        @Override
        public void onDataConnectionStateChanged(int state, int networkType) {
            saw("data=" + state);
        }

        @Override
        public void onDisplayInfoChanged(TelephonyDisplayInfo info) {
            saw("display=" + info.getNetworkType());
        }

        @Override
        public void onCallStateChanged(int state) {
            saw("call=" + state);
        }
    }

    static final class PreciseCallback extends TelephonyCallback implements
            TelephonyCallback.PreciseDataConnectionStateListener {
        @Override
        public void onPreciseDataConnectionStateChanged(PreciseDataConnectionState s) {
        }
    }

    /**
     * The telephony listeners apps register at startup (media libraries'
     * network type observers, subscription and carrier configuration
     * listeners): each is accepted, and on a device without telephony
     * none is called, not even with an initial state.
     */
    void telephonyListeners() {
        TelephonyManager tm = getSystemService(TelephonyManager.class);
        try {
            StateCallback cb = new StateCallback();
            tm.registerTelephonyCallback(Runnable::run, cb);
            AtomicInteger legacy = new AtomicInteger();
            PhoneStateListener l = new PhoneStateListener(Runnable::run) {
                @Override
                public void onServiceStateChanged(ServiceState s) {
                    legacy.incrementAndGet();
                }

                @Override
                public void onDataConnectionStateChanged(int state) {
                    legacy.incrementAndGet();
                }
            };
            tm.listen(l, PhoneStateListener.LISTEN_SERVICE_STATE
                    | PhoneStateListener.LISTEN_DATA_CONNECTION_STATE);
            Thread.sleep(1500);
            tm.unregisterTelephonyCallback(cb);
            tm.listen(l, PhoneStateListener.LISTEN_NONE);
            report("telephony_callback registered=true calls=" + cb.calls.get() + cb.seen
                    + " legacy=" + legacy.get());
        } catch (Throwable t) {
            report("telephony_callback threw " + t.getClass().getName() + ": " + t.getMessage());
        }
        try {
            tm.registerTelephonyCallback(Runnable::run, new PreciseCallback());
            report("telephony_precise accepted");
        } catch (Throwable t) {
            report("telephony_precise threw " + t.getClass().getName());
        }
        try {
            SubscriptionManager sm = getSystemService(SubscriptionManager.class);
            AtomicInteger changed = new AtomicInteger();
            SubscriptionManager.OnSubscriptionsChangedListener sl =
                    new SubscriptionManager.OnSubscriptionsChangedListener() {
                        @Override
                        public void onSubscriptionsChanged() {
                            changed.incrementAndGet();
                        }
                    };
            sm.addOnSubscriptionsChangedListener(Runnable::run, sl);
            java.util.List<?> active = sm.getActiveSubscriptionInfoList();
            int count = sm.getActiveSubscriptionInfoCount();
            Thread.sleep(500);
            sm.removeOnSubscriptionsChangedListener(sl);
            report("isub active=" + (active == null ? "null" : active.size()) + " count="
                    + count + " default_data=" + SubscriptionManager.getDefaultDataSubscriptionId()
                    + " changed=" + changed.get());
        } catch (Throwable t) {
            report("isub threw " + t.getClass().getName() + ": " + t.getMessage());
        }
        try {
            CarrierConfigManager cc = getSystemService(CarrierConfigManager.class);
            if (cc == null) {
                // Android builds it only with FEATURE_TELEPHONY_SUBSCRIPTION.
                report("carrier_config null");
            } else {
                AtomicInteger changed = new AtomicInteger();
                CarrierConfigManager.CarrierConfigChangeListener cl =
                        (slot, sub, carrier, specific) -> changed.incrementAndGet();
                cc.registerCarrierConfigChangeListener(Runnable::run, cl);
                android.os.PersistableBundle config = cc.getConfig();
                Thread.sleep(500);
                cc.unregisterCarrierConfigChangeListener(cl);
                report("carrier_config config=" + (config == null ? "null" : "set")
                        + " changed=" + changed.get());
            }
        } catch (Throwable t) {
            report("carrier_config threw " + t.getClass().getName() + ": " + t.getMessage());
        }
        try {
            ImsManager im = getSystemService(ImsManager.class);
            report("telephony_ims " + (im == null ? "null" : "set"));
        } catch (Throwable t) {
            report("telephony_ims threw " + t.getClass().getName() + ": " + t.getMessage());
        }
    }

    /**
     * org.apache.http.legacy, declared not required in the manifest: its
     * classes load through the app's class loader, as on Android.
     */
    /**
     * TrafficStats and NetworkStatsManager (ADR 0155): the PC's totals are
     * counted, per-app counters are UNSUPPORTED, there is no mobile
     * interface, and no usage history.
     */
    void netstats() {
        try {
            long rx = android.net.TrafficStats.getTotalRxBytes();
            long tx = android.net.TrafficStats.getTotalTxBytes();
            long rxp = android.net.TrafficStats.getTotalRxPackets();
            report("netstats total_counted=" + (rx >= 0 && tx >= 0 && rxp >= 0)
                    + " uid_rx=" + android.net.TrafficStats.getUidRxBytes(android.os.Process.myUid())
                    + " mobile_rx=" + android.net.TrafficStats.getMobileRxBytes());
        } catch (Throwable t) {
            report("netstats threw " + t.getClass().getName() + ": " + t.getMessage());
        }
        try {
            android.app.usage.NetworkStatsManager m =
                    getSystemService(android.app.usage.NetworkStatsManager.class);
            android.app.usage.NetworkStats.Bucket b = m.querySummaryForDevice(
                    android.net.ConnectivityManager.TYPE_WIFI, null, 0,
                    System.currentTimeMillis());
            report("netstats_device rx=" + b.getRxBytes() + " tx=" + b.getTxBytes());
        } catch (Throwable t) {
            report("netstats_device threw " + t.getClass().getName() + ": " + t.getMessage());
        }
    }

    void apacheHttp() {
        try {
            Class<?> c = Class.forName("org.apache.http.HttpHost", true, getClassLoader());
            Object host = c.getConstructor(String.class, int.class).newInstance("example.org", 80);
            String[] files = getApplicationInfo().sharedLibraryFiles;
            report("apache_http loaded host=" + host + " files="
                    + (files == null ? 0 : files.length));
        } catch (Throwable t) {
            report("apache_http threw " + t.getClass().getName() + ": " + t.getMessage());
        }
    }

    interface Call {
        String run() throws Exception;
    }

    /** Reports {@code name} with the call's answer, or the exception it threw. */
    void call(String name, Call c) {
        try {
            report(name + " " + c.run());
        } catch (Throwable t) {
            report(name + " threw " + t.getClass().getName());
        }
    }

    static boolean waitFor(java.util.function.BooleanSupplier cond) throws InterruptedException {
        for (int i = 0; i < 100 && !cond.getAsBoolean(); i++) {
            Thread.sleep(50);
        }
        return cond.getAsBoolean();
    }

    static final class Connection implements ServiceConnection {
        final CountDownLatch connected = new CountDownLatch(1);
        volatile IBinder binder;

        @Override
        public void onServiceConnected(ComponentName name, IBinder service) {
            binder = service;
            connected.countDown();
        }

        @Override
        public void onServiceDisconnected(ComponentName name) {
        }
    }

    /** The system server calls apps make that Andruna used to count as missing. */
    void calls() {
        call("memory", () -> {
            // The activity is resumed (reported to the system) shortly after onCreate.
            ActivityManager.RunningAppProcessInfo info = new ActivityManager.RunningAppProcessInfo();
            waitFor(() -> {
                ActivityManager.getMyMemoryState(info);
                return info.importance == ActivityManager.RunningAppProcessInfo.IMPORTANCE_FOREGROUND;
            });
            return "importance=" + info.importance + " own=" + (info.pid == Process.myPid()
                    && info.uid == Process.myUid());
        });
        call("running", () -> {
            List<ActivityManager.RunningAppProcessInfo> procs =
                    ((ActivityManager) getSystemService(ACTIVITY_SERVICE)).getRunningAppProcesses();
            ActivityManager.RunningAppProcessInfo p = procs.get(0);
            return "count=" + procs.size() + " own=" + (p.pid == Process.myPid()
                    && p.uid == Process.myUid() && getPackageName().equals(p.processName))
                    + " importance=" + p.importance;
        });
        call("meminfo", () -> {
            ActivityManager.MemoryInfo mi = new ActivityManager.MemoryInfo();
            ((ActivityManager) getSystemService(ACTIVITY_SERVICE)).getMemoryInfo(mi);
            return "sane=" + (mi.totalMem > (256L << 20) && mi.availMem > 0
                    && mi.availMem <= mi.totalMem && mi.threshold > 0 && mi.threshold < mi.totalMem);
        });
        // The process's own memory by heap, from /proc/self/smaps.
        call("debug_memory", () -> {
            android.os.Debug.MemoryInfo mi = new android.os.Debug.MemoryInfo();
            android.os.Debug.getMemoryInfo(mi);
            int total = mi.getTotalPss();
            byte[] held = new byte[16 << 20];
            java.util.Arrays.fill(held, (byte) 1);
            android.os.Debug.MemoryInfo more = new android.os.Debug.MemoryInfo();
            android.os.Debug.getMemoryInfo(more);
            // In kB; the summary is of the same numbers.
            return "heaps=" + (mi.dalvikPss > 0 && mi.nativePss > 0 && mi.otherPss > 0)
                    + " total=" + (total == mi.dalvikPss + mi.nativePss + mi.otherPss
                            && total > (10 << 10) && total < (4 << 20))
                    + " code=" + (Integer.parseInt(mi.getMemoryStat("summary.code")) > 0)
                    + " grows=" + (more.dalvikPss - mi.dalvikPss >= (12 << 10))
                    + " held=" + held[held.length - 1];
        });
        call("data_saver", () -> "status=" + getSystemService(android.net.ConnectivityManager.class)
                .getRestrictBackgroundStatus());
        call("user_serial", () -> {
            android.os.UserManager um = getSystemService(android.os.UserManager.class);
            android.os.UserHandle me = Process.myUserHandle();
            return "same=" + me.equals(um.getUserForSerialNumber(um.getSerialNumberForUser(me)))
                    + " other=" + um.getUserForSerialNumber(7);
        });
        call("receiver_info", () -> {
            ActivityInfo ri = getPackageManager().getReceiverInfo(
                    new ComponentName(this, ProbeReceiver.class), 0);
            return "name=" + ri.name + " exported=" + ri.exported;
        });
        call("installer", () -> "name=" + getPackageManager().getInstallerPackageName(getPackageName()));
        call("exit_reasons", () -> "count=" + ((ActivityManager) getSystemService(ACTIVITY_SERVICE))
                .getHistoricalProcessExitReasons(null, 0, 0).size());
        call("orientation", () -> {
            int before = getRequestedOrientation();
            setRequestedOrientation(ActivityInfo.SCREEN_ORIENTATION_LANDSCAPE);
            int set = getRequestedOrientation();
            setRequestedOrientation(ActivityInfo.SCREEN_ORIENTATION_UNSPECIFIED);
            return "before=" + before + " set=" + set + " after=" + getRequestedOrientation();
        });
        call("task_description", () -> {
            setTaskDescription(new ActivityManager.TaskDescription("Services probe"));
            return "ok";
        });
        call("bind", () -> {
            Intent echo = new Intent(this, EchoService.class);
            Connection a = new Connection();
            Connection b = new Connection();
            boolean boundA = bindService(echo, a, BIND_AUTO_CREATE);
            // The same service by its filter, within the package.
            boolean boundB = bindService(new Intent("org.andruna.services.ECHO")
                    .setPackage(getPackageName()), b, BIND_AUTO_CREATE);
            boolean connected = a.connected.await(5, TimeUnit.SECONDS)
                    && b.connected.await(5, TimeUnit.SECONDS);
            EchoService s = EchoService.sInstance;
            boolean same = s != null && a.binder == s.mBinder;
            unbindService(a);
            Thread.sleep(200);
            boolean aliveAfterOne = EchoService.sDestroyed == 0;
            unbindService(b);
            boolean destroyed = waitFor(() -> EchoService.sDestroyed == 1);
            return "bound=" + boundA + "/" + boundB + " connected=" + connected + " same=" + same
                    + " created=" + EchoService.sCreated + " alive_after_one=" + aliveAfterOne
                    + " unbinds=" + EchoService.sUnbinds + " destroyed=" + destroyed;
        });
        call("component", () -> {
            PackageManager pm = getPackageManager();
            ComponentName extra = new ComponentName(this, ExtraActivity.class);
            ComponentName echo = new ComponentName(this, EchoService.class);
            Intent q = new Intent("org.andruna.services.EXTRA").setPackage(getPackageName());
            int before = pm.queryIntentActivities(q, 0).size();
            int s0 = pm.getComponentEnabledSetting(extra);
            pm.setComponentEnabledSetting(extra, PackageManager.COMPONENT_ENABLED_STATE_ENABLED,
                    PackageManager.DONT_KILL_APP);
            int enabled = pm.queryIntentActivities(q, 0).size();
            int s1 = pm.getComponentEnabledSetting(extra);
            pm.setComponentEnabledSetting(extra, PackageManager.COMPONENT_ENABLED_STATE_DEFAULT,
                    PackageManager.DONT_KILL_APP);
            int restored = pm.queryIntentActivities(q, 0).size();
            pm.setComponentEnabledSetting(echo, PackageManager.COMPONENT_ENABLED_STATE_DISABLED,
                    PackageManager.DONT_KILL_APP);
            Connection c = new Connection();
            boolean bindDisabled = bindService(new Intent(this, EchoService.class), c,
                    BIND_AUTO_CREATE);
            unbindService(c);
            pm.setComponentEnabledSetting(echo, PackageManager.COMPONENT_ENABLED_STATE_DEFAULT,
                    PackageManager.DONT_KILL_APP);
            String unknown = "none";
            try {
                pm.setComponentEnabledSetting(new ComponentName(getPackageName(), "x.Nope"),
                        PackageManager.COMPONENT_ENABLED_STATE_DISABLED,
                        PackageManager.DONT_KILL_APP);
            } catch (RuntimeException e) {
                unknown = e.getClass().getSimpleName();
            }
            return "extra=" + before + "/" + enabled + "/" + restored + " state=" + s0 + "/" + s1
                    + " disabled_service_bind=" + bindDisabled + " unknown=" + unknown;
        });
        call("providers", () -> "count=" + getPackageManager().queryIntentContentProviders(
                new Intent("org.andruna.services.PROVIDER"), 0).size());
        call("location_extra", () -> "sent=" + ((LocationManager) getSystemService(LOCATION_SERVICE))
                .sendExtraCommand(LocationManager.NETWORK_PROVIDER, "force_time_injection", null));
        call("external_files", () -> {
            File f = getExternalFilesDir(null);
            return f == null ? "null" : "dir";
        });
        // Every directory the framework names is there and writable; the
        // cache directory, which only the system makes, also after the app
        // deleted it.
        call("external_dirs", () -> {
            File cache = getExternalCacheDir();
            boolean gone = cache != null && cache.delete();
            File again = getExternalCacheDir();
            StringBuilder sb = new StringBuilder("deleted=" + gone);
            File[] dirs = {again, getExternalCacheDirs()[0], getExternalMediaDirs()[0],
                    getObbDir(), getExternalFilesDir(Environment.DIRECTORY_MUSIC)};
            for (File d : dirs) {
                File f = new File(d == null ? new File("/none") : d, "probe");
                try (FileOutputStream out = new FileOutputStream(f)) {
                    out.write(1);
                } catch (java.io.IOException e) {
                    sb.append(' ').append(d).append(':').append(e.getMessage());
                }
                sb.append(f.delete() ? " ok" : " failed");
            }
            return sb.toString();
        });
        call("signatures", () -> {
            PackageManager pm = getPackageManager();
            android.content.pm.PackageInfo pi = pm.getPackageInfo(getPackageName(),
                    PackageManager.GET_SIGNATURES | PackageManager.GET_SIGNING_CERTIFICATES);
            byte[] cert = pi.signatures[0].toByteArray();
            byte[] sha = java.security.MessageDigest.getInstance("SHA-256").digest(cert);
            // The same certificate read from the APK in the app's process.
            android.content.pm.PackageInfo file = pm.getPackageArchiveInfo(
                    getApplicationInfo().sourceDir, PackageManager.GET_SIGNING_CERTIFICATES);
            return "count=" + pi.signatures.length
                    + " info=" + pi.signingInfo.getApkContentsSigners()[0]
                            .equals(pi.signatures[0])
                    + " archive=" + (file != null && file.signingInfo != null
                            && file.signingInfo.getApkContentsSigners()[0]
                                    .equals(pi.signatures[0]))
                    + " sha=" + pm.hasSigningCertificate(getPackageName(), sha,
                            PackageManager.CERT_INPUT_SHA256)
                    + " other=" + pm.hasSigningCertificate(getPackageName(), new byte[32],
                            PackageManager.CERT_INPUT_SHA256)
                    + " self=" + pm.checkSignatures(getPackageName(), getPackageName())
                    + " platform=" + pm.checkSignatures(getPackageName(), "android");
        });
        call("receivers", () -> {
            PackageManager pm = getPackageManager();
            Intent own = new Intent(this, ProbeReceiver.class);
            return "own=" + pm.queryBroadcastReceivers(own, 0).size()
                    + " none=" + pm.queryBroadcastReceivers(
                            new Intent("org.andruna.services.NO_SUCH"), 0).size()
                    + " instant=" + pm.isInstantApp();
        });
        call("process_memory", () -> "records=" + ((ActivityManager) getSystemService(
                ACTIVITY_SERVICE)).getProcessMemoryInfo(new int[] {Process.myPid(), 1}).length);
        call("cancellation", () -> {
            // A query with a cancellation signal, as loaders and Glide make.
            try (android.database.Cursor c = getContentResolver().query(
                    android.provider.MediaStore.Images.Media.EXTERNAL_CONTENT_URI, null, null,
                    null, null, new android.os.CancellationSignal())) {
                return "cursor=" + (c != null);
            }
        });
        // What apps, crash reporters and engines read of the kernel, and
        // the attributes and groups the framework sets on cache directories.
        call("kernel_files", () -> {
            String mem = new String(java.nio.file.Files.readAllBytes(
                    java.nio.file.Paths.get("/proc/meminfo")));
            String cpu = new String(java.nio.file.Files.readAllBytes(
                    java.nio.file.Paths.get("/proc/cpuinfo")));
            String refused = "read";
            try (java.io.FileInputStream in = new java.io.FileInputStream("/proc/stat")) {
                in.read();
            } catch (java.io.IOException e) {
                refused = String.valueOf(e.getMessage()).contains("EACCES") ? "EACCES"
                        : e.getMessage();
            }
            byte[] inode = android.system.Os.getxattr(getDataDir().getPath(), "user.inode_cache");
            int gid = android.system.Os.stat(getCacheDir().getPath()).st_gid;
            return "mem=" + mem.startsWith("MemTotal:") + " cpu=" + cpu.startsWith("processor")
                    + " stat=" + refused + " inode=" + inode.length
                    + " cache_group=" + (gid - Process.myUid());
        });
        call("storage_stats", () -> {
            android.app.usage.StorageStatsManager ssm =
                    (android.app.usage.StorageStatsManager) getSystemService(
                            STORAGE_STATS_SERVICE);
            java.util.UUID uuid = android.os.storage.StorageManager.UUID_DEFAULT;
            long total = ssm.getTotalBytes(uuid);
            long free = ssm.getFreeBytes(uuid);
            String own = "measured";
            try {
                ssm.queryStatsForPackage(uuid, getPackageName(), Process.myUserHandle());
            } catch (java.io.IOException e) {
                own = "IOException";
            }
            return "sane=" + (free > 0 && free < total) + " own=" + own;
        });
        call("shared_storage", () -> {
            File down = Environment.getExternalStoragePublicDirectory(
                    Environment.DIRECTORY_DOWNLOADS);
            File f = new File(down, "andruna-probe.txt");
            try (FileOutputStream out = new FileOutputStream(f)) {
                out.write(7);
            }
            boolean wrote = f.length() == 1 && f.delete();
            // A file finished elsewhere on the volume moves into place, by
            // any of the names the directory has.
            File part = new File(getExternalFilesDir(null), "part");
            try (FileOutputStream out = new FileOutputStream(part)) {
                out.write(new byte[] {'k', 'e', 'p', 't'});
            }
            File kept = new File(down, "andruna-kept.txt");
            boolean moved = part.renameTo(kept);
            boolean names = new File("/storage/emulated/0/Download/andruna-kept.txt").length() == 4
                    && new File("/sdcard/download/andruna-kept.txt").length() == 4;
            boolean listed = java.util.Arrays.asList(
                    Environment.getExternalStorageDirectory().list()).contains("Download")
                    && java.util.Arrays.asList(down.list()).contains("andruna-kept.txt");
            return "state=" + Environment.getExternalStorageState() + " download="
                    + down.isDirectory() + " wrote=" + wrote + " moved=" + moved
                    + " names=" + names + " listed=" + listed
                    + " path=" + kept.getCanonicalPath();
        });
        // Declared, not allowed by the user yet: no access (ADR 0146).
        call("all_files", () -> {
            AppOpsManager ops = (AppOpsManager) getSystemService(APP_OPS_SERVICE);
            int mode = ops.unsafeCheckOpNoThrow("android:manage_external_storage",
                    Process.myUid(), getPackageName());
            return "mode=" + mode + " manager=" + Environment.isExternalStorageManager()
                    + " permission=" + checkSelfPermission(
                            android.Manifest.permission.MANAGE_EXTERNAL_STORAGE);
        });
        // Started ops through the real service (the client library reads the
        // answer's mode without a null check): its own, one with this app as
        // the proxy of another uid, and another uid's without the permission.
        call("app_ops_start", () -> {
            AppOpsManager ops = (AppOpsManager) getSystemService(APP_OPS_SERVICE);
            String op = AppOpsManager.OPSTR_PICTURE_IN_PICTURE;
            int uid = Process.myUid();
            String pkg = getPackageName();
            int own = ops.startOpNoThrow(op, uid, pkg, null, "test");
            boolean during = ops.isOpActive(op, uid, pkg);
            ops.finishOp(op, uid, pkg, null);
            boolean after = ops.isOpActive(op, uid, pkg);
            int proxy = ops.startProxyOpNoThrow(op, Process.SYSTEM_UID, "android", null, "test");
            boolean proxying = ops.isOpActive(op, uid, pkg);
            ops.finishProxyOp(op, Process.SYSTEM_UID, "android", null);
            String other;
            try {
                other = "mode " + ops.startOpNoThrow(op, Process.SYSTEM_UID, "android", null,
                        "test");
            } catch (SecurityException e) {
                other = "SecurityException";
            }
            return "own=" + own + " during=" + during + " after=" + after + " proxy=" + proxy
                    + " proxying=" + proxying + " ended=" + !ops.isOpActive(op, uid, pkg)
                    + " other=" + other;
        });
        call("network_callback", () -> {
            ConnectivityManager cm = (ConnectivityManager) getSystemService(CONNECTIVITY_SERVICE);
            ConnectivityManager.NetworkCallback cb = new ConnectivityManager.NetworkCallback() {
                @Override
                public void onAvailable(Network network) {
                }
            };
            cm.registerDefaultNetworkCallback(cb);
            cm.unregisterNetworkCallback(cb);
            return "ok";
        });
        call("rectangle", () -> {
            CountDownLatch done = new CountDownLatch(1);
            runOnUiThread(() -> {
                getWindow().getDecorView().requestRectangleOnScreen(new Rect(0, 0, 10, 10));
                done.countDown();
            });
            return "ok=" + done.await(5, TimeUnit.SECONDS);
        });
        call("dex_load", () -> {
            // BaseDexClassLoader reports the load to the package manager.
            ClassLoader l = new dalvik.system.PathClassLoader(getApplicationInfo().sourceDir,
                    null);
            return "ok=" + (l.loadClass(EchoService.class.getName()) != null);
        });
        // The input service (ADR 0054, ADR 0154): scrolling views and
        // switches obtain a VelocityTracker, which asks it for the strategy.
        call("input", () -> {
            InputManager im = (InputManager) getSystemService(INPUT_SERVICE);
            return "devices=" + (im == null ? "null" : im.getInputDeviceIds().length > 0);
        });
        call("velocity_tracker", () -> {
            VelocityTracker vt = VelocityTracker.obtain();
            long t0 = android.os.SystemClock.uptimeMillis();
            for (int i = 0; i < 5; i++) {
                MotionEvent e = MotionEvent.obtain(t0, t0 + i * 10L,
                        i == 0 ? MotionEvent.ACTION_DOWN : MotionEvent.ACTION_MOVE,
                        100f * i, 0f, 0);
                vt.addMovement(e);
                e.recycle();
            }
            vt.computeCurrentVelocity(1000);
            // 100 px every 10 ms: 10000 px/s to the right.
            float x = vt.getXVelocity();
            vt.recycle();
            return "moving_right=" + (x > 5000f);
        });
        AnsweredCalls.run(this);
        EmptyManagers.run(this);
        CallAudio.run(this);
    }
}
