package org.andruna.server;

/**
 * Host test of {@link InstallRules}. Run by {@code python
 * java/services/build.py --test}; exits 1 on a failure.
 */
public final class InstallRulesTest {
    private static int sFailures;

    private static void check(Object got, Object want, String what) {
        if (!want.equals(got)) {
            sFailures++;
            System.out.println("FAIL " + what + ": " + got + ", want " + want);
        }
    }

    public static void main(String[] args) {
        String apk = InstallRules.APK_TYPE;
        check(InstallRules.kind(InstallRules.ACTION_INSTALL_PACKAGE, null, "content", null, null),
                InstallRules.INSTALL, "INSTALL_PACKAGE of a content address");
        check(InstallRules.kind(InstallRules.ACTION_INSTALL_PACKAGE, null, null, null, null),
                InstallRules.NONE, "INSTALL_PACKAGE without data");
        check(InstallRules.kind(InstallRules.ACTION_VIEW, apk, "content", null, null),
                InstallRules.INSTALL, "VIEW of an APK");
        check(InstallRules.kind(InstallRules.ACTION_VIEW, "Application/Vnd.Android.Package-Archive",
                "CONTENT", null, null), InstallRules.INSTALL, "type and scheme in any case");
        check(InstallRules.kind(InstallRules.ACTION_VIEW, "image/png", "content", null, null),
                InstallRules.NONE, "VIEW of an image");
        check(InstallRules.kind(InstallRules.ACTION_VIEW, null, "https", null, null),
                InstallRules.NONE, "VIEW of a link");
        check(InstallRules.kind(InstallRules.ACTION_VIEW, apk, "content", "com.example.files",
                null), InstallRules.NONE, "an APK for another app's activity");
        check(InstallRules.kind(InstallRules.ACTION_VIEW, apk, "content", null,
                "com.example.files"), InstallRules.NONE, "an APK limited to another app");
        check(InstallRules.kind(InstallRules.ACTION_VIEW, apk, "content", InstallRules.PACKAGE,
                InstallRules.PACKAGE), InstallRules.INSTALL, "an APK for the installer itself");
        check(InstallRules.kind(InstallRules.ACTION_CONFIRM_INSTALL, null, null, null,
                InstallRules.PACKAGE), InstallRules.CONFIRM, "a session to confirm");
        check(InstallRules.kind(InstallRules.ACTION_DELETE, null, "package", null, null),
                InstallRules.UNINSTALL, "DELETE of a package");
        check(InstallRules.kind(InstallRules.ACTION_UNINSTALL_PACKAGE, null, "package", null,
                null), InstallRules.UNINSTALL, "UNINSTALL_PACKAGE");
        check(InstallRules.kind(InstallRules.ACTION_DELETE, null, "content", null, null),
                InstallRules.NONE, "DELETE of a document");
        check(InstallRules.kind(null, apk, "content", null, null), InstallRules.NONE,
                "no action");

        check(InstallRules.readable("content"), true, "content is read");
        check(InstallRules.readable("file"), false, "a file is not");
        check(InstallRules.readable(null), false, "nothing is not");

        check(InstallRules.resultCode(true, false, 1), InstallRules.RESULT_OK, "installed");
        check(InstallRules.resultCode(true, false, -115), InstallRules.RESULT_CANCELED,
                "install cancelled");
        check(InstallRules.resultCode(true, false, -25), InstallRules.RESULT_FIRST_USER,
                "downgrade refused");
        check(InstallRules.resultCode(false, false, 1), InstallRules.RESULT_CANCELED,
                "no result asked");
        check(InstallRules.resultCode(true, true, 1), InstallRules.RESULT_OK, "uninstalled");
        check(InstallRules.resultCode(true, true, -5), InstallRules.RESULT_CANCELED,
                "uninstall cancelled");
        check(InstallRules.resultCode(true, true, -1), InstallRules.RESULT_FIRST_USER,
                "uninstall failed");
        check(InstallRules.toldToUser(false, -25), true, "a failure is told");
        check(InstallRules.toldToUser(false, -3), true, "an unreadable APK is told");
        check(InstallRules.toldToUser(true, -25), false, "the app takes the result");
        check(InstallRules.toldToUser(false, 1), false, "an install is not");
        check(InstallRules.toldToUser(false, -115), false, "a cancel is not");

        System.out.println(sFailures == 0 ? "install rules: all passed"
                : "install rules: " + sFailures + " failures");
        System.exit(sFailures == 0 ? 0 : 1);
    }
}
