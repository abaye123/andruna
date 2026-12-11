package org.andruna.server;

import java.util.regex.Matcher;
import java.util.regex.Pattern;

/**
 * The directories an app has of its own on shared storage
 * ({@code Android/data/<package>} and the like), as StorageManagerService
 * checks them before it makes one. Plain Java, so the host test runs it
 * without the framework.
 */
final class AppStoragePaths {
    private AppStoragePaths() {}

    /**
     * StorageManagerService.KNOWN_APP_DIR_PATHS, also under the primary
     * volume's own path: group 1 the user id (or none), group 2 the package.
     */
    static Pattern pattern(String volumeRoot) {
        return Pattern.compile("(?i)^(?:/storage/[^/]+/(?:([0-9]+)/)?|"
                + Pattern.quote(volumeRoot) + "/)Android/(?:data|media|obb|sandbox)/([^/]+)(/.*)?");
    }

    /**
     * The path of {@code path} (absolute and canonical) relative to shared
     * storage, when it is an app directory of {@code packageName} and user
     * {@code userId}: {@code Android/data/<package>/cache}.
     *
     * @throws SecurityException for any other path, with Android's messages
     * @throws IllegalStateException for a volume other than the primary one:
     *         Andruna has no other
     */
    static String relative(String path, String volumeRoot, String packageName, int userId) {
        String dir = path.endsWith("/") ? path : path + "/";
        Matcher m = pattern(volumeRoot).matcher(dir);
        if (!m.matches()) {
            throw new SecurityException("Invalid mkdirs path: " + path
                    + " is not a known app path.");
        }
        if (!m.group(2).equals(packageName)) {
            throw new SecurityException("Invalid mkdirs path: " + path
                    + " does not contain calling package " + packageName);
        }
        if (m.group(1) != null && !m.group(1).equals(Integer.toString(userId))) {
            throw new SecurityException("Invalid mkdirs path: " + path
                    + " does not match calling user id " + userId);
        }
        String root = volumeRoot + "/";
        if (!dir.regionMatches(true, 0, root, 0, root.length())) {
            throw new IllegalStateException("Failed to prepare " + dir + ": no such volume");
        }
        return dir.substring(root.length(), dir.length() - 1);
    }
}
