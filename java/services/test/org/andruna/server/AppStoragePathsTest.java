package org.andruna.server;

/**
 * Host test of {@link AppStoragePaths}: which directories
 * {@code StorageManager.mkdirs} makes, and where in the app's own shared
 * storage. Run by {@code python java/services/build.py --test}; exits 1 on
 * a failure.
 */
public final class AppStoragePathsTest {
    private static final String PKG = "org.example.app";
    private static int sFailures;

    private static String relative(String path) {
        try {
            return AppStoragePaths.relative(path, "/sdcard", PKG, 0);
        } catch (SecurityException e) {
            return "refused";
        } catch (IllegalStateException e) {
            return "failed";
        }
    }

    private static void same(String path, String want) {
        String got = relative(path);
        if (!want.equals(got)) {
            sFailures++;
            System.out.println("FAIL " + path + ": " + got + " (want " + want + ")");
        }
    }

    public static void main(String[] args) {
        // What ContextImpl asks for.
        same("/sdcard/Android/data/" + PKG + "/cache", "Android/data/" + PKG + "/cache");
        same("/sdcard/Android/data/" + PKG + "/files/Music",
                "Android/data/" + PKG + "/files/Music");
        same("/sdcard/Android/media/" + PKG + "/", "Android/media/" + PKG);
        same("/sdcard/Android/obb/" + PKG, "Android/obb/" + PKG);
        // Another app's, and what is no app's.
        same("/sdcard/Android/data/org.example.other/cache", "refused");
        same("/sdcard/Android/data", "refused");
        same("/sdcard/Download/" + PKG, "refused");
        same("/data/user/0/" + PKG, "refused");
        same("/storage/emulated/10/Android/data/" + PKG, "refused");
        // Android's own path of the volume: Andruna's is /sdcard only.
        same("/storage/emulated/0/Android/data/" + PKG, "failed");
        if (sFailures > 0) {
            System.exit(1);
        }
        System.out.println("AppStoragePathsTest ok");
    }
}
