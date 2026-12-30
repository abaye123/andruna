package org.andruna.answers;

import android.app.Activity;
import android.app.ActivityManager;
import android.app.job.JobInfo;
import android.app.job.JobScheduler;
import android.content.ComponentName;
import android.content.Intent;
import android.content.ServiceConnection;
import android.content.pm.PackageInfo;
import android.content.pm.PackageManager;
import android.content.pm.ProviderInfo;
import android.content.pm.VersionedPackage;
import android.net.ConnectivityManager;
import android.net.Uri;
import android.net.wifi.WifiManager;
import android.os.Binder;
import android.os.Bundle;
import android.os.Handler;
import android.os.IBinder;
import android.os.Looper;
import android.os.Parcel;
import android.os.Process;
import android.os.StatFs;
import android.os.UserManager;
import android.os.storage.StorageManager;
import android.system.OsConstants;
import android.util.Log;
import android.view.Display;
import android.window.InputTransferToken;

import java.io.File;
import java.io.IOException;
import java.io.RandomAccessFile;
import java.lang.reflect.InvocationTargetException;
import java.net.InetSocketAddress;
import java.util.Arrays;
import java.util.List;
import java.util.Map;
import java.util.TreeMap;
import java.util.UUID;

/**
 * Asks the system server what an app may ask it on any Android device, and
 * logs each answer as a warning ("answers-app: <question>: <answer>"),
 * which sysd's log keeps; crates/andruna-sysd/tests/answers_app.rs reads
 * them. A question that throws is logged with the exception.
 */
public class MainActivity extends Activity {
    static final String TAG = "AnswersApp";
    static final String NOT_INSTALLED = "org.andruna.not.installed";
    static final long MIB = 1024 * 1024;

    interface Question {
        Object ask() throws Exception;
    }

    static void ask(String what, Question question) {
        String answer;
        try {
            answer = String.valueOf(question.ask());
        } catch (Exception e) {
            answer = e.getClass().getSimpleName();
        }
        Log.w(TAG, "answers-app: " + what + ": " + answer);
    }

    @Override
    protected void onCreate(Bundle b) {
        super.onCreate(b);
        storage();
        packages();
        jobs();
        network();
        user();
        display();
        ask("a provider not created yet", () -> SecondProvider.first);
        ask("bind a native service", () -> binds("NativeOnlyService"));
        ask("start a native service", () -> startService(service("NativeOnlyService")));
        ask("bind an isolated service", () -> binds("IsolatedService"));
        // An app may not; the system, which may, once got an exception that
        // the call is unsupported.
        ask("turn the freezer off", () -> {
            Object am = ActivityManager.class.getMethod("getService").invoke(null);
            try {
                return am.getClass().getMethod("enableAppFreezer", boolean.class)
                        .invoke(am, false);
            } catch (InvocationTargetException e) {
                return e.getCause().getClass().getSimpleName();
            }
        });
        // The last ones, as they take a while.
        ask("schedule a triggered job", () -> TriggeredJob.schedule(this));
        Handler later = new Handler(Looper.getMainLooper());
        later.postDelayed(() -> {
            ask("runs without a change", () -> TriggeredJob.runs);
            getContentResolver().notifyChange(
                    Uri.withAppendedPath(TriggeredJob.ITEMS, "7"), null);
        }, 3000);
        later.postDelayed(() -> {
            ask("runs after a change", () -> TriggeredJob.runs);
            ask("told", () -> TriggeredJob.told);
            getSystemService(JobScheduler.class).cancelAll();
            input();
            Log.w(TAG, "answers-app: done");
        }, 8000);
    }

    void storage() {
        StorageManager storage = getSystemService(StorageManager.class);
        UUID internal = StorageManager.UUID_DEFAULT;
        ask("volume of internal storage", () -> storage.getUuidForPath(getFilesDir())
                .equals(internal));
        ask("volume of shared storage", () -> storage.getUuidForPath(getExternalFilesDir(null))
                .equals(internal));
        // The free space less 5% of the volume, at most 500 MiB; other
        // programs write on the drive meanwhile.
        ask("allocatable", () -> {
            StatFs data = new StatFs(getFilesDir().getPath());
            long low = Math.min(data.getTotalBytes() * 5 / 100, 500 * MIB);
            long want = Math.max(0, data.getAvailableBytes() - low);
            long got = storage.getAllocatableBytes(internal);
            return Math.abs(got - want) < 256 * MIB ? "free space" : got + " not " + want;
        });
        ask("allocate 1 MiB", () -> {
            storage.allocateBytes(internal, MIB);
            return "ok";
        });
        ask("allocate more than there is", () -> {
            storage.allocateBytes(internal, Long.MAX_VALUE / 2);
            return "ok";
        });
        ask("allocate a file", () -> {
            File f = new File(getExternalFilesDir(null), "allocated");
            try (RandomAccessFile file = new RandomAccessFile(f, "rw")) {
                storage.allocateBytes(file.getFD(), MIB);
            }
            return f.length();
        });
        ask("cache size", () -> storage.getCacheSizeBytes(internal));
    }

    void packages() {
        PackageManager packages = getPackageManager();
        String own = getPackageName();
        ask("own uid", () -> packages.getPackageUid(own, 0) == Process.myUid());
        ask("platform uid", () -> packages.getPackageUid("android", 0));
        ask("uid of no package", () -> packages.getPackageUid(NOT_INSTALLED, 0));
        ask("own target", () -> packages.getTargetSdkVersion(own)
                == getApplicationInfo().targetSdkVersion);
        ask("target of no package", () -> packages.getTargetSdkVersion(NOT_INSTALLED));
        ask("own groups", () -> Arrays.toString(packages.getPackageGids(own)));
        ask("groups of no package", () -> Arrays.toString(packages.getPackageGids(NOT_INSTALLED)));
        ask("versioned", () -> {
            PackageInfo p = packages.getPackageInfo(
                    new VersionedPackage(own, PackageManager.VERSION_CODE_HIGHEST), 0);
            return p.packageName;
        });
        String process = getApplicationInfo().processName;
        ask("own providers", () -> names(packages.queryContentProviders(process,
                Process.myUid(), 0)));
        ask("another uid's providers", () -> names(packages.queryContentProviders(process,
                Process.myUid() + 1, 0)));
        ask("all providers", () -> names(packages.queryContentProviders(null, 0, 0)));
        ask("sees the platform", () -> packages.canPackageQuery(own, "android"));
        ask("sees no package", () -> packages.canPackageQuery(own, NOT_INSTALLED));
        ask("canonical", () -> Arrays.toString(packages.currentToCanonicalPackageNames(
                new String[] {own, NOT_INSTALLED})));
        ask("current", () -> Arrays.toString(packages.canonicalToCurrentPackageNames(
                new String[] {own})));
    }

    private static String names(List<ProviderInfo> providers) {
        StringBuilder b = new StringBuilder();
        for (ProviderInfo p : providers) {
            b.append(b.length() == 0 ? "" : ",").append(p.name.substring(p.name.lastIndexOf('.') + 1));
        }
        return b.length() == 0 ? "none" : b.toString();
    }

    private JobInfo job(int id) {
        return new JobInfo.Builder(id, new ComponentName(this, WaitingJob.class))
                .setMinimumLatency(60 * 60 * 1000)
                .setRequiresDeviceIdle(true)
                .build();
    }

    void jobs() {
        JobScheduler jobs = getSystemService(JobScheduler.class);
        ask("schedule", () -> jobs.schedule(job(1)) + " " + jobs.schedule(job(2)) + " "
                + jobs.forNamespace("other").schedule(job(1)));
        ask("reason", () -> jobs.getPendingJobReason(1));
        ask("reasons", () -> Arrays.toString(jobs.getPendingJobReasons(1)));
        ask("reasons of no job", () -> Arrays.toString(jobs.getPendingJobReasons(3)));
        ask("jobs by namespace", () -> {
            Map<String, Integer> counts = new TreeMap<>();
            for (Map.Entry<String, List<JobInfo>> e
                    : jobs.getPendingJobsInAllNamespaces().entrySet()) {
                counts.put(String.valueOf(e.getKey()), e.getValue().size());
            }
            return counts;
        });
        jobs.cancelAll();
    }

    void network() {
        ConnectivityManager network = getSystemService(ConnectivityManager.class);
        ask("network active", network::isDefaultNetworkActive);
        ask("network activity listener", () -> {
            ConnectivityManager.OnNetworkActiveListener l = () -> { };
            network.addDefaultNetworkActiveListener(l);
            network.removeDefaultNetworkActiveListener(l);
            return "ok";
        });
        ask("connection owner", () -> network.getConnectionOwnerUid(OsConstants.IPPROTO_TCP,
                new InetSocketAddress("127.0.0.1", 40000),
                new InetSocketAddress("127.0.0.1", 40001)) == Process.INVALID_UID);
        ask("multipath", () -> network.getMultipathPreference(network.getActiveNetwork())
                == (network.isActiveNetworkMetered() ? 0
                : ConnectivityManager.MULTIPATH_PREFERENCE_HANDOVER
                | ConnectivityManager.MULTIPATH_PREFERENCE_RELIABILITY
                | ConnectivityManager.MULTIPATH_PREFERENCE_PERFORMANCE));
        WifiManager wifi = getSystemService(WifiManager.class);
        ask("signal levels", () -> {
            StringBuilder b = new StringBuilder();
            for (int rssi : new int[] {-127, -89, -88, -77, -66, -55, 0}) {
                b.append(wifi.calculateSignalLevel(rssi)).append(' ');
            }
            return b + "of " + wifi.getMaxSignalLevel();
        });
        ask("2.4 GHz", () -> wifi.is24GHzBandSupported()
                == getPackageManager().hasSystemFeature(PackageManager.FEATURE_WIFI));
    }

    private Intent service(String name) {
        return new Intent().setClassName(this, getPackageName() + "." + name);
    }

    private boolean binds(String name) {
        ServiceConnection c = new ServiceConnection() {
            @Override
            public void onServiceConnected(ComponentName service, IBinder binder) {
            }

            @Override
            public void onServiceDisconnected(ComponentName service) {
            }
        };
        boolean bound = bindService(service(name), c, BIND_AUTO_CREATE);
        unbindService(c);
        return bound;
    }

    void display() {
        Display display = getWindowManager().getDefaultDisplay();
        ask("suggested frame rates", () -> {
            float normal = display.getSuggestedFrameRate(Display.FRAME_RATE_CATEGORY_NORMAL);
            float high = display.getSuggestedFrameRate(Display.FRAME_RATE_CATEGORY_HIGH);
            return normal + " " + high;
        });
        // What a view's scrolling asks (ViewRootImpl, RecyclerView).
        ask("frame rates of velocities", () -> ((List<?>) Display.class
                .getMethod("getFrameRateVelocityMapping").invoke(display)).size());
    }

    void input() {
        ask("input transfer token", () -> {
            Binder token = new Binder();
            Parcel p = Parcel.obtain();
            p.writeStrongBinder(token);
            p.setDataPosition(0);
            InputTransferToken t = InputTransferToken.CREATOR.createFromParcel(p);
            p.setDataPosition(0);
            t.writeToParcel(p, 0);
            p.setDataPosition(0);
            boolean same = p.readStrongBinder() == token;
            p.setDataPosition(0);
            same &= t.equals(InputTransferToken.CREATOR.createFromParcel(p));
            p.recycle();
            return same;
        });
    }

    void user() {
        UserManager user = getSystemService(UserManager.class);
        ask("user in the foreground", user::isUserForeground);
        ask("administrator", user::isAdminUser);
        ask("user running", () -> user.isUserRunningOrStopping(Process.myUserHandle()));
    }
}
