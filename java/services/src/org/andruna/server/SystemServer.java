package org.andruna.server;

import android.os.Binder;
import android.os.IBinder;
import android.os.LocaleList;
import android.os.Looper;
import android.os.Process;
import android.os.ServiceManager;
import android.os.SystemClock;
import android.os.SystemProperties;
import android.util.Slog;

import java.util.ArrayList;
import java.util.LinkedHashMap;
import java.util.List;
import java.util.Map;

/**
 * Andruna's system server: the framework's Java services an app process
 * needs to launch an activity (ADR 0051, ADR 0052), registered with
 * servicemanager under Android's names. sysd starts it
 * ({@code andruna-app --host}, package {@code android}, uid 1000) through
 * {@code andruna_app_process --application}, which has started the Binder
 * thread pool; incoming calls run on its threads.
 *
 * <p>Started with sysd's control lines on standard input ({@link Control});
 * prints {@code @andruna ready} once every service is registered.
 */
public final class SystemServer {
    private static final String TAG = "AndrunaSystemServer";

    private SystemServer() {}

    /** The services, by servicemanager name, in registration order. */
    static Map<String, Binder> createServices(Control control, List<Runnable> whenRegistered) {
        Control.DisplaySpec display = control.display();
        if (display == null) {
            throw new IllegalStateException("sysd sent no display line");
        }
        Packages packages = new Packages(control);
        control.setPackageFilesListener(packages::forget);
        // Component enabled states apps set, kept across runs in the
        // system server's data, forgotten when the package is uninstalled.
        packages.setComponentStates(new ComponentStates(new java.io.File(
                android.os.Environment.getDataSystemDirectory(), "component-states.txt")));
        control.addRemovalListener(pkg -> java.util.Map.of("component-states",
                packages.componentStates().forgetPackage(pkg)));
        // The installer of record the user set (ADR 0174), kept across runs,
        // forgotten when the package is uninstalled (not on clear data).
        control.setInstallerSources(new InstallerSources(new java.io.File(
                android.os.Environment.getDataSystemDirectory(), "installer-sources.txt")));
        ActivityTaskManagerService atm = new ActivityTaskManagerService(control);
        Map<String, Binder> s = new LinkedHashMap<>();
        PackageManagerService pm = new PackageManagerService(packages, control);
        s.put(PackageManagerService.NAME, pm);
        s.put(DomainVerificationService.NAME, new DomainVerificationService(control, packages));
        s.put(PermissionManagerService.NAME, new PermissionManagerService(packages));
        AppOpsService ops = new AppOpsService(packages,
                pkg -> LocationManagerService.servedByOther(packages.uid(pkg), pkg));
        s.put(AppOpsService.NAME, ops);
        control.addPackageListener(ops::forgetPackage);
        control.setOpsListener(ops::modesMayHaveChanged);
        PermissionCheckerService checker = new PermissionCheckerService(ops);
        s.put(PermissionCheckerService.NAME, checker);
        s.put(UserManagerService.NAME, new UserManagerService(control));
        ContentService content = new ContentService();
        s.put(ContentService.NAME, content);
        s.put(StorageManagerService.NAME, new StorageManagerService(packages));
        s.put(StorageStatsService.NAME, new StorageStatsService());
        // The PC's Wi-Fi through sysd (ADR 0267).
        WifiLink wifiLink = new WifiLink();
        WifiInfos wifiInfos = new WifiInfos(control, packages, wifiLink, ops);
        WifiRequests wifiRequests = new WifiRequests(wifiLink);
        ConnectivityService connectivity =
                new ConnectivityService(control, wifiInfos, wifiRequests);
        s.put(ConnectivityService.NAME, connectivity);
        // Network service discovery on Windows' mDNS responder (ADR 0212).
        s.put(NsdService.NAME, new NsdService(control, connectivity));
        // Windows' PAC resolution for PacProxySelector (ADR 0148).
        s.put(ProxyService.NAME, new ProxyService());
        s.put(PowerManagerService.NAME, new PowerManagerService(control));
        s.put(ThermalService.NAME, new ThermalService());
        s.put(RestrictionsService.NAME, new RestrictionsService(control));
        s.put(WebViewUpdateService.NAME, new WebViewUpdateService());
        WifiService wifi = new WifiService(control, wifiLink, wifiInfos, wifiRequests);
        control.addPackageListener(wifi::forgetPackage);
        s.put(WifiService.NAME, wifi);
        // TrafficStats and NetworkStatsManager (ADR 0155).
        s.put(NetworkStatsService.NAME, new NetworkStatsService(control));
        // Apps' shortcuts; the dynamic ones are kept across runs in the system server's data.
        ShortcutService shortcuts = new ShortcutService(packages, new ShortcutStore(
                new java.io.File(android.os.Environment.getDataSystemDirectory(),
                        "shortcuts.bin")));
        control.addPackageListener(shortcuts::forgetPackage);
        s.put(ShortcutService.NAME, shortcuts);
        s.put(DevicePolicyManagerService.NAME, new DevicePolicyManagerService());
        s.put(AppWidgetService.NAME, new AppWidgetService());
        s.put(StatusBarService.NAME, new StatusBarService());
        // Windows Hello as the device credential and biometrics (ADR 0169).
        WindowsHello hello = new WindowsHello(control);
        s.put(TrustService.NAME, new TrustService(hello));
        s.put(AuthService.NAME, new AuthService(control, hello));
        s.put(GateKeeperService.NAME, new GateKeeperService(hello));
        // Passkeys on Windows' WebAuthn API (ADR 0177), and credential providers.
        CredentialManagerService credentials = new CredentialManagerService(control);
        s.put(CredentialManagerService.NAME, credentials);
        s.put(MediaSessionService.NAME, new MediaSessionService(control));
        // The services apps ask for by name (ADR 0139).
        s.put(UiModeManagerService.NAME, new UiModeManagerService());
        // Apps' own locales, kept across runs in the system server's data;
        // a change reconfigures the app's activities.
        LocaleManagerService locales = new LocaleManagerService(control, new AppLocales(
                new java.io.File(android.os.Environment.getDataSystemDirectory(),
                        "app-locales.txt")));
        locales.setChangeListener(pkg -> {
            atm.onAppLocalesChanged(pkg);
            shortcuts.publish(pkg);
        });
        control.addPackageListener(locales::forgetPackage);
        s.put(LocaleManagerService.NAME, locales);
        s.put(AccessibilityManagerService.NAME, new AccessibilityManagerService(control));
        s.put(TextServicesService.NAME, new TextServicesService());
        EmptyServices.addTo(s, control, packages);
        s.put(LegacyPermissionService.NAME, new LegacyPermissionService(control, packages));
        s.put(VibratorManagerService.NAME, new VibratorManagerService());
        BatteryService battery = new BatteryService(control);
        s.put(BatteryService.Properties.NAME, battery.properties());
        s.put(BatteryService.Stats.NAME, battery.stats());
        Broadcasts.setBatteryState(battery::stickyIntent);
        s.put(UsageStatsService.NAME, new UsageStatsService());
        s.put(TelephonyService.NAME, new TelephonyService());
        // Telephony state listeners, never notified (ADR 0147).
        s.put(TelephonyRegistryService.NAME, new TelephonyRegistryService(control));
        s.put(RoleService.NAME, new RoleService());
        LocationManagerService location = new LocationManagerService(control);
        control.addPackageListener(location::forgetPackage);
        s.put(LocationManagerService.NAME, location);
        s.put(SearchManagerService.NAME, new SearchManagerService());
        s.put(WallpaperManagerService.NAME, new WallpaperManagerService());
        s.put(LauncherAppsService.NAME, new LauncherAppsService(control, packages));
        s.put(DeviceIdleControllerService.NAME, new DeviceIdleControllerService());
        s.put(DisplayManagerService.NAME, new DisplayManagerService(control));
        s.put(InputMethodManagerService.NAME, new InputMethodManagerService());
        s.put(InputManagerService.NAME, new InputManagerService());
        KeystoreService keystore = new KeystoreService(control);
        s.put(KeystoreService.NAME, keystore);
        // Which app was granted which content address (ADR 0196); the
        // persisted grants are kept across runs in the system server's data.
        UriGrants uriGrants = new UriGrants(control, packages, new java.io.File(
                android.os.Environment.getDataSystemDirectory(), "uri-grants.txt"));
        control.addPackageListener(uriGrants::forgetPackage);
        s.put(UriGrantsManagerService.NAME, new UriGrantsManagerService(control, uriGrants));
        atm.setUriGrants(uriGrants);
        // Files and text dragged from Windows onto apps' windows (ADR 0241).
        WindowSession.setActivityWindows(atm::windowOf);
        WindowSession.setActivityOrder(atm::orderOf);
        DragDrop drags = new DragDrop(packages, uriGrants, atm::record,
                WindowSession::dropWindows);
        drags.start();
        s.put(WindowManagerService.NAME,
                new WindowManagerService(display, control, hello, drags));
        s.put(ClipboardService.NAME, new ClipboardService(control, uriGrants));
        AudioService audio = new AudioService(control.runs());
        s.put(AudioService.NAME, audio);
        s.put(MediaRouterService.NAME, new MediaRouterService(audio));
        atm.setPickers(new Pickers(control, atm));
        atm.setPermissionRequests(new PermissionRequests(control, atm));
        atm.setConfirmCredential(new ConfirmCredential(control, atm, hello));
        atm.setPackages(packages);
        s.put(ActivityTaskManagerService.NAME, atm);
        // The user's saved passwords, kept by sysd (ADR 0208).
        AutofillManagerService autofill = new AutofillManagerService(control, atm);
        atm.setAutofill(autofill);
        s.put(AutofillManagerService.NAME, autofill);
        // Apps' Settings.Secure.ANDROID_ID values, kept across runs,
        // forgotten when the package is uninstalled (not on clear data).
        AndroidIds androidIds = new AndroidIds(new java.io.File(
                android.os.Environment.getDataSystemDirectory(), "android-ids.txt"));
        control.addRemovalListener(pkg -> java.util.Map.of("android-id",
                androidIds.forgetPackage(pkg) ? 1 : 0));
        // The settings every device has say what the services say.
        DeviceSettings.Sources device = new DeviceSettings.Sources();
        device.location = () -> location.isLocationEnabledForUser(0);
        device.wifi = wifi::on;
        device.model = android.os.Build.MODEL;
        device.autoTime = control::autoTime;
        device.autoTimeZone = control::autoTimeZone;
        // Installed speech recognisers (ADR 0285).
        Recognizers recognizers = new Recognizers(packages);
        device.recognizer = () -> {
            android.content.ComponentName c = recognizers.byDefault();
            return c != null ? c.flattenToShortString() : null;
        };
        SettingsProvider settings = new SettingsProvider(control, androidIds, packages, content,
                new SystemSettings(new java.io.File(
                        android.os.Environment.getDataSystemDirectory(),
                        "system-settings.txt")),
                new DeviceSettings(device));
        ActivityManagerService am = new ActivityManagerService(control, packages, atm, settings,
                uriGrants);
        AppServices appServices = new AppServices(packages, uriGrants);
        am.setAppServices(appServices);
        // The camera, the microphone and the location are for apps in use (ADR 0248).
        ops.setInUse(am::mayUse);
        am.setUsesListener(ops::modesMayHaveChanged);
        am.setLocationUsableListener(location::usableAgain);
        location.setUsable(uid -> ops.checkOperation(android.app.AppOpsManager.OP_COARSE_LOCATION,
                uid, null) == android.app.AppOpsManager.MODE_ALLOWED);
        // Text to speech with Windows' voices, and engines that are apps
        // (ADR 0239).
        TextToSpeechManagerService speech = new TextToSpeechManagerService(control);
        speech.setEngines(new TextToSpeechManagerService.Engines() {
            @Override
            public boolean bind(android.content.Intent service,
                    android.app.IServiceConnection conn, int uid, String packageName) {
                return am.bindSpeechEngine(service, conn, uid, packageName);
            }

            @Override
            public void unbind(android.app.IServiceConnection conn, int uid) {
                am.unbindSpeechEngine(conn, uid);
            }
        });
        atm.setSpeech(speech);
        s.put(TextToSpeechManagerService.NAME, speech);
        s.put(SpeechRecognitionService.NAME, new SpeechRecognitionService(control, recognizers,
                checker, new RecognitionSession.Services() {
                    @Override
                    public boolean bind(android.content.ComponentName service, String action,
                            int uid, String packageName, android.app.IServiceConnection conn) {
                        return am.bindRecognizer(service, action, conn, uid, packageName);
                    }

                    @Override
                    public void unbind(android.app.IServiceConnection conn, int uid) {
                        am.unbindSpeechEngine(conn, uid);
                    }
                }, new android.os.Handler(android.os.Looper.getMainLooper())));
        // Which packages' manifest receivers take which broadcasts, kept
        // across runs in the system server's data (ADR 0187).
        am.broadcasts().setIndexFile(new java.io.File(
                android.os.Environment.getDataSystemDirectory(), "receivers.txt"));
        control.setPackageFilesListener(pkg -> {
            packages.forget(pkg);
            am.broadcasts().packageFilesChanged(pkg);
            content.packagesChanged();
            shortcuts.packageFilesChanged(pkg);
        });
        // Why app processes ended, kept across runs in the system server's
        // data, forgotten when the package is uninstalled (ADR 0187).
        ExitRecords exits = new ExitRecords(new java.io.File(
                android.os.Environment.getDataSystemDirectory(), "exits.bin"),
                am::importanceOf);
        am.setExitRecords(exits);
        control.setExitRecords(exits);
        control.setProcessListener(new Control.ProcessListener() {
            @Override
            public void onProcessExit(ProcessRun run, String cause, Control.Launch waiting) {
                am.processExited(run, cause, waiting);
                // After its window-opened line, if it had one.
                atm.inOrder(() -> am.windowNotUsed(run.pid));
            }

            @Override
            public void onStartFailed(ProcessKey key, long asked, String reason) {
                am.startFailed(key, asked, reason);
            }

            @Override
            public void onPackageStopped(String packageName, long number, String cause) {
                am.packageStopped(packageName, number, cause);
            }

            @Override
            public void onWindowOpened(ProcessRun run, String activity) {
                atm.inOrder(() -> {
                    // One the activities asked for, or a process's first.
                    if (run.window != AppWindows.FIRST) {
                        atm.windowOpened(run);
                    } else {
                        am.windowOpened(run, activity);
                    }
                });
            }

            @Override
            public void onWindowRefused(ProcessRun run, String reason) {
                atm.inOrder(() -> atm.windowRefused(run, reason));
            }

            @Override
            public void onWindowClosed(ProcessRun run) {
                atm.inOrder(() -> atm.windowClosed(run));
            }

            @Override
            public void onTaskWindows(String packageName, boolean several) {
                atm.setSeveralWindows(packageName, several);
            }

            @Override
            public void onLowMemory(boolean low) {
                am.states().lowMemory(low);
            }

            @Override
            public void onProcessLimits(ProcessRanking.Limits limits) {
                am.states().setLimits(limits);
            }

            @Override
            public void onOwnWindows(boolean own) {
                packages.setOwnWindows(own);
            }

            @Override
            public void onProcessMemory(ProcessRun run, long bytes) {
                am.states().setMemory(run.pid, bytes);
            }
        });
        control.addRemovalListener(pkg -> java.util.Map.of("exits", exits.forgetPackage(pkg)));
        // ACTION_PACKAGE_CHANGED, and the end of a changed package's process.
        EnabledSettings enabled = pm.enabledSettings();
        enabled.setActivities(new EnabledSettings.Activities() {
            @Override
            public void endPackage(String packageName) {
                am.endPackage(packageName);
            }

            @Override
            public void broadcast(android.content.Intent intent,
                    java.util.Collection<String> onlyPackages) {
                am.broadcasts().send(intent, null, null, 0, null, null, null, false,
                        Process.SYSTEM_UID, Packages.FRAMEWORK, null, onlyPackages,
                        Integer.MAX_VALUE, null);
            }
        });
        control.addRemovalListener(pkg -> {
            enabled.forgetPackage(pkg);
            return java.util.Map.of();
        });
        // The accounts are kept by sysd (ADR 0181).
        AccountSession.Services bindings = new AccountSession.Services() {
            @Override
            public boolean bind(android.content.ComponentName service, String action,
                    android.app.IServiceConnection conn) {
                return am.bindForSystem(service, action, conn);
            }

            @Override
            public void unbind(android.app.IServiceConnection conn) {
                am.unbindForSystem(conn);
            }
        };
        credentials.setProviders(packages, atm, bindings, am::endUnanswering);
        AccountManagerService accounts = new AccountManagerService(control, packages, bindings,
                atm::userSees, am::sendSystemBroadcast);
        s.put(AccountManagerService.NAME, accounts);
        // Background sync of the accounts (ADR 0246), in "content".
        SyncService sync = new SyncService(control, accounts, bindings,
                am::sendSystemBroadcast);
        content.setSync(sync);
        whenRegistered.add(sync::start);
        control.addRemovalListener(pkg -> {
            content.packagesChanged();
            return java.util.Map.of();
        });
        // Persisted jobs are kept across runs in the system server's data.
        JobSchedulerService jobs = new JobSchedulerService(control, packages, appServices,
                content, new JobStore(new java.io.File(android.os.Environment.getDataSystemDirectory(),
                        "jobs.bin")));
        jobs.setProcessStarter((key, asked) -> am.startProcess(key, "job",
                Broadcasts.START_TIMEOUT_MS, asked) != null);
        control.addPackageListener(jobs::forgetPackage);
        s.put(JobSchedulerService.NAME, jobs);
        BrokerProvider documents = new BrokerProvider(BrokerCodec.DOCUMENTS_AUTHORITY, control);
        documents.setGrants(uriGrants);
        am.addProvider(documents);
        am.addProvider(new BrokerProvider(BrokerCodec.CLIPBOARD_AUTHORITY, control));
        MediaStoreProvider media = new MediaStoreProvider(control, content, uriGrants,
                new java.io.File(android.os.Environment.getDataSystemDirectory(),
                        "media-index.txt"));
        am.addProvider(media);
        MediaRequests mediaRequests = new MediaRequests(media, am.intentSenders());
        media.setRequests(mediaRequests);
        atm.setMediaRequests(mediaRequests);
        control.addPackageListener(media::forgetPackage);
        // Downloads through sysd, kept across runs (ADR 0220).
        DownloadsProvider downloads = new DownloadsProvider(control, content, uriGrants,
                packages, new java.io.File(android.os.Environment.getDataSystemDirectory(),
                        "downloads.txt"));
        // A broadcast needs the registered services.
        whenRegistered.add(() -> downloads.setBroadcaster(am::sendSystemBroadcast));
        downloads.setOpener(atm::startForUser);
        am.addProvider(downloads);
        control.addPackageListener(downloads::forgetPackage);
        // Windows' contacts, through sysd (ADR 0231).
        am.addProvider(new ContactsProvider(control, content, uriGrants));
        s.put(ActivityManagerService.NAME, am);
        // Links from Windows to apps (ADR 0199).
        control.setLinks(new Links(packages, atm::startByUser));
        // Windows' proxy changes reach running apps (ADR 0148).
        Control.setProxyListener(() -> {
            connectivity.proxyChanged();
            am.proxyChanged(null, ConnectivityService.proxyInfo(control.proxy()));
            // The broadcast said Windows' to every app.
            for (String p : control.packagesWithOwnProxy()) {
                am.proxyChanged(p, ConnectivityService.proxyInfo(control.proxyOf(p)));
            }
        });
        // The user chose another adapter or proxy for one app (ADR 0250).
        control.setAppNetworkListener((p, proxy) -> new Thread(() -> {
            connectivity.appChanged(p, proxy);
            if (proxy) {
                am.proxyChanged(p, ConnectivityService.proxyInfo(control.proxyOf(p)));
            }
        }, "andruna-app-network").start());
        // CONNECTIVITY_ACTION on network changes (ADR 0188). The networks
        // are known by now, and a broadcast parses the packages to find its
        // receivers, which asks the registered permission manager.
        whenRegistered.add(() -> connectivity.setBroadcaster(am::sendConnectivityBroadcast));
        connectivity.setImportance(am::importanceOf);
        wifi.setImportance(am::importanceOf);
        whenRegistered.add(() -> wifi.setBroadcaster(am::sendSystemBroadcast,
                am::sendStickySystemBroadcast));
        // Volume change broadcasts (ADR 0115).
        audio.setBroadcaster(am::sendSystemBroadcast);
        // What the user hears does not end.
        am.setAudible(audio::playing);
        audio.setPlayerListener(am.states()::changed);
        // Windows' languages changed: running apps follow (ADR 0139).
        android.os.Handler main = new android.os.Handler(Looper.getMainLooper());
        control.setLocalesListener(tags -> main.post(() -> {
            if (LocaleManagerService.setSystemLocales(tags)) {
                am.systemLocalesChanged();
            }
        }));
        // Windows' 12 or 24 hour clock.
        control.setClockListener(hours -> main.post(() -> am.clockChanged(hours)));
        // Whether Windows sets its clock and time zone by itself.
        control.setAutoTimeListener(() -> main.post(() -> settings.globalChanged(
                android.provider.Settings.Global.AUTO_TIME,
                android.provider.Settings.Global.AUTO_TIME_ZONE)));
        // ACTION_LOCALE_CHANGED to an app whose own locales changed (ADR 0139).
        locales.setBroadcaster(am::sendSystemBroadcast);
        // The PC's Bluetooth radio through sysd (ADR 0135); without a radio
        // no bluetooth_manager runs, as on a device without Bluetooth.
        BluetoothRadio radio = new BluetoothRadio(control, packages);
        device.bluetooth = radio::on;
        if (radio.present()) {
            BluetoothScanService scan = new BluetoothScanService(radio);
            BluetoothGattClientService gatt = new BluetoothGattClientService(radio);
            BluetoothAdapterService adapter = new BluetoothAdapterService(radio, scan, gatt);
            adapter.setBroadcaster(am.broadcasts()::sendTo);
            BluetoothManagerService bluetooth = new BluetoothManagerService(radio, adapter);
            bluetooth.setBroadcaster(am::sendSystemBroadcast);
            radio.follow();
            s.put(BluetoothManagerService.NAME, bluetooth);
        }
        // The PC's sensors through sysd (ADR 0167); a PC without sensors
        // lists none.
        SensorService sensors = new SensorService(control, packages);
        sensors.setProcessStates(am::processState);
        // Contactless cards on a PC/SC reader (ADR 0230); without a reader
        // no nfc service runs, as on a device without NFC.
        NfcService nfc = control.awaitFeatures(10_000)
                .contains(android.content.pm.PackageManager.FEATURE_NFC)
                ? new NfcService(control) : null;
        if (nfc != null) {
            nfc.setBroadcaster(am::sendSystemBroadcast);
            nfc.setWindows(atm::windowCalling);
            s.put(NfcService.NAME, nfc);
        }
        am.setProcessDeaths(pid -> {
            sensors.processDied(pid);
            audio.processDied(pid);
            keystore.processDied(pid);
            if (nfc != null) {
                nfc.processDied(pid);
            }
        });
        s.put(SensorService.NAME, sensors);
        location.setIntentSenders(am.intentSenders());
        control.addPackageListener(am.broadcasts()::forgetPackage);
        NotificationManagerService nms =
                new NotificationManagerService(control, packages, am.intentSenders());
        nms.setDownloadClicks(downloads::notificationClicked);
        nms.start(new NotificationStore(new java.io.File(
                android.os.Environment.getDataSystemDirectory(), "notifications.bin")),
                authority -> am.getContentProvider(null, Packages.FRAMEWORK, authority,
                        Packages.USER, true));
        am.setNotifications(nms);
        // Installs and uninstalls apps ask for (ADR 0211): the APK of an
        // intent is read as the app from its provider.
        InstallRequests installs = new InstallRequests(control, uriGrants,
                authority -> am.getContentProvider(null, Packages.FRAMEWORK, authority,
                        Packages.USER, true));
        pm.installer().start(control, installs, pm);
        atm.setInstallRequests(installs);
        // Windows' share sheet (ADR 0229): what an app shares is read with
        // its access.
        atm.setWindowsShare(new WindowsShare(uriGrants,
                authority -> am.getContentProvider(null, Packages.FRAMEWORK, authority,
                        Packages.USER, true)));
        // The camera window for apps that ask the camera app for a picture
        // (ADR 0240), which goes to an address of the app's.
        atm.setPictureCapture(new PictureCapture(packages, uriGrants,
                authority -> am.getContentProvider(null, Packages.FRAMEWORK, authority,
                        Packages.USER, true)));
        // Windows' printers (ADR 0242).
        PrintManagerService printing = new PrintManagerService(packages, am.intentSenders());
        atm.setPrinting(printing);
        s.put(PrintManagerService.NAME, printing);
        control.addRemovalListener(installs::forgetPackage);
        control.addRemovalListener(pm.installer()::forgetPackage);
        // A click on a notification sends its content intent.
        nms.setApps(new NotificationManagerService.Apps() {
            @Override
            public void touched(int uid) {
                atm.touched(uid);
            }

            @Override
            public void open(String packageName) {
                atm.openApp(packageName, null, false);
            }

            @Override
            public boolean inFront(String packageName) {
                return atm.inFront(packageName);
            }

            @Override
            public void later(Runnable r) {
                atm.inOrder(r);
            }
        });
        // The app's own shortcuts in its jump list (ADR 0251).
        shortcuts.start(new NotificationImages(
                authority -> am.getContentProvider(null, Packages.FRAMEWORK, authority,
                        Packages.USER, true)),
                new ShortcutService.Starter() {
                    @Override
                    public int start(int uid, String packageName,
                            android.content.Intent[] intents) {
                        return atm.startForUser(uid, packageName, intents);
                    }

                    @Override
                    public void open(String packageName) {
                        atm.openApp(packageName, null, false);
                    }
                });
        control.setShortcuts(shortcuts::open);
        // What this version of Andruna, or Windows' language now, shows.
        am.setAppCreatedListener(shortcuts::publish);
        control.setClickListener(nms);
        control.addPackageListener(nms::forgetPackage);
        control.addRemovalListener(nms::packageRemoved);
        s.put(NotificationManagerService.NAME, nms);
        // Kept across runs in the system server's data (ADR 0234).
        AlarmManagerService alarms = new AlarmManagerService(control, packages,
                am.intentSenders(), new AlarmStore(new java.io.File(
                        android.os.Environment.getDataSystemDirectory(), "alarms.bin")));
        control.addPackageListener(alarms::forgetPackage);
        // After the services that hold pending intents: a cancelled one
        // takes its alarm along, which would then not be counted as dropped.
        control.addPackageListener(am.intentSenders()::forgetPackage);
        // A due alarm is delivered at once, which needs the other services.
        whenRegistered.add(alarms::start);
        s.put(AlarmManagerService.NAME, alarms);
        return s;
    }

    /**
     * The system locales are the user's Windows languages (ADR 0139): sysd
     * puts the list in {@code ro.andruna.locales} (the runtime already
     * started with its first locale, {@code persist.sys.locale}). The
     * default locale list is what the display's global configuration, and
     * with it every app's configuration, carries.
     */
    static void applySystemLocales() {
        String tags = SystemProperties.get("ro.andruna.locales", "");
        LocaleList list = LocaleList.forLanguageTags(tags);
        if (!list.isEmpty()) {
            LocaleList.setDefault(list);
        }
        Slog.i(TAG, "system locales " + LocaleList.getDefault().toLanguageTags());
    }

    /** What an isolated service's process finds, as on Android. */
    private static final java.util.Set<String> FOR_ISOLATED =
            java.util.Set.of("activity", "display", "webviewupdate");

    public static void main(String[] args) {
        // An uncaught exception ends the process, as Android's
        // KillApplicationHandler does: the Binder threads would otherwise
        // keep it alive with no services. sysd sees the exit.
        Thread.setDefaultUncaughtExceptionHandler((t, e) -> {
            Slog.e(TAG, "fatal exception in thread " + t.getName(), e);
            Control.end(10);
        });
        long t0 = SystemClock.elapsedRealtime();
        applySystemLocales();
        Looper.prepareMainLooper();
        Control control = new Control();
        control.startReader();
        Missing.start(control);
        Permissions.init(control);
        SystemFeatures.init(control);
        List<Runnable> whenRegistered = new ArrayList<>();
        Map<String, Binder> services = createServices(control, whenRegistered);
        control.servicesCreated();
        int registered = 0;
        for (Map.Entry<String, Binder> e : services.entrySet()) {
            // input and input_method belong to andruna_inputd when sysd
            // runs it (ADR 0054); these answer only on a system without it
            // (ADR 0154).
            if ((e.getKey().equals(InputMethodManagerService.NAME)
                    || e.getKey().equals(InputManagerService.NAME))
                    && ServiceManager.checkService(e.getKey()) != null) {
                Slog.i(TAG, e.getKey() + " is provided by andruna_inputd");
                continue;
            }
            // The default dump priority.
            ServiceManager.addService(e.getKey(), (IBinder) e.getValue(),
                    FOR_ISOLATED.contains(e.getKey()));
            registered++;
        }
        whenRegistered.forEach(Runnable::run);
        Slog.i(TAG, registered + " services registered in "
                + (SystemClock.elapsedRealtime() - t0) + " ms (pid " + Process.myPid() + ")");
        Control.reply("ready");
        Looper.loop();
    }
}
