package org.andruna.server;

import java.io.IOException;
import java.io.InputStream;
import java.io.OutputStream;
import java.util.Locale;

/**
 * The rules of installs and uninstalls that apps ask for (ADR 0211), apart
 * from the framework so the host tests check them: which started intent is
 * such a request, and what the activity that asked gets as its result.
 */
final class InstallRules {
    private InstallRules() {
    }

    /** The system package that stands for the package installer. */
    static final String PACKAGE = "org.andruna.packageinstaller";
    /** Its one activity, which every request resolves to. */
    static final String ACTIVITY = "org.andruna.packageinstaller.InstallActivity";

    static final String ACTION_VIEW = "android.intent.action.VIEW";
    static final String ACTION_INSTALL_PACKAGE = "android.intent.action.INSTALL_PACKAGE";
    static final String ACTION_DELETE = "android.intent.action.DELETE";
    static final String ACTION_UNINSTALL_PACKAGE = "android.intent.action.UNINSTALL_PACKAGE";
    /** PackageInstaller.ACTION_CONFIRM_INSTALL: a committed session waits for the user. */
    static final String ACTION_CONFIRM_INSTALL = "android.content.pm.action.CONFIRM_INSTALL";
    static final String APK_TYPE = "application/vnd.android.package-archive";

    static final int NONE = 0;
    /** An APK to install, given by its address. */
    static final int INSTALL = 1;
    /** A committed session to confirm. */
    static final int CONFIRM = 2;
    /** A package to uninstall. */
    static final int UNINSTALL = 3;

    /**
     * What a started intent asks: {@code action}, its MIME type (of the
     * intent or resolved), the scheme of its data, and the package of its
     * component and the package it is limited to (null when none). An
     * intent for another package's activity is not a request.
     */
    static int kind(String action, String type, String scheme, String componentPackage,
            String targetPackage) {
        if (action == null) {
            return NONE;
        }
        if (componentPackage != null && !componentPackage.equals(PACKAGE)) {
            return NONE;
        }
        if (targetPackage != null && !targetPackage.equals(PACKAGE)) {
            return NONE;
        }
        String s = scheme != null ? scheme.toLowerCase(Locale.ROOT) : null;
        switch (action) {
            case ACTION_INSTALL_PACKAGE:
                return s != null ? INSTALL : NONE;
            case ACTION_VIEW:
                return s != null && type != null
                        && APK_TYPE.equals(type.toLowerCase(Locale.ROOT)) ? INSTALL : NONE;
            case ACTION_CONFIRM_INSTALL:
                return CONFIRM;
            case ACTION_DELETE:
            case ACTION_UNINSTALL_PACKAGE:
                return "package".equals(s) ? UNINSTALL : NONE;
            default:
                return NONE;
        }
    }

    /** Whether {@code scheme} is one an APK is read from a provider by. */
    static boolean isContent(String scheme) {
        return "content".equalsIgnoreCase(scheme);
    }

    /**
     * Whether {@code scheme} names a file, which sysd copies for an app
     * below API 24 from that app's own files.
     */
    static boolean isFile(String scheme) {
        return "file".equalsIgnoreCase(scheme);
    }

    /** Most bytes of one session's files; sysd checks the same. */
    static final long MAX_BYTES = 4L << 30;

    /** Copies {@code in} to its end, or {@code count} bytes of it. */
    static void copy(InputStream in, OutputStream out, long count) throws IOException {
        byte[] b = new byte[65536];
        while (count > 0) {
            int n = in.read(b, 0, (int) Math.min(b.length, count));
            if (n < 0) {
                return;
            }
            out.write(b, 0, n);
            count -= n;
        }
    }

    /** Fails before more than {@code limit} bytes go to {@code out}. */
    static final class LimitedOutput extends OutputStream {
        private final OutputStream mOut;
        private final String mWhy;
        private long mLeft;

        LimitedOutput(OutputStream out, long limit, String why) {
            mOut = out;
            mLeft = limit;
            mWhy = why;
        }

        @Override
        public void write(int b) throws IOException {
            write(new byte[] {(byte) b}, 0, 1);
        }

        @Override
        public void write(byte[] b, int off, int len) throws IOException {
            if (len > mLeft) {
                throw new IOException(mWhy);
            }
            mOut.write(b, off, len);
            mLeft -= len;
        }

        @Override
        public void flush() throws IOException {
            mOut.flush();
        }
    }

    /** Activity.RESULT_OK, RESULT_CANCELED and RESULT_FIRST_USER. */
    static final int RESULT_OK = -1;
    static final int RESULT_CANCELED = 0;
    static final int RESULT_FIRST_USER = 1;

    /** INSTALL_SUCCEEDED and DELETE_SUCCEEDED. */
    static final int SUCCEEDED = 1;
    /** INSTALL_FAILED_ABORTED and DELETE_FAILED_ABORTED. */
    static final int INSTALL_ABORTED = -115;
    static final int DELETE_ABORTED = -5;

    /**
     * The result code of the activity that asked for an install
     * ({@code delete} false) or an uninstall, which ended with Android's
     * legacy code {@code legacy}: with {@code EXTRA_RETURN_RESULT},
     * RESULT_OK on success, RESULT_CANCELED when the user cancelled, else
     * RESULT_FIRST_USER (the code goes in EXTRA_INSTALL_RESULT); without
     * it, as Android's installer when it closes, RESULT_CANCELED.
     */
    static int resultCode(boolean returnResult, boolean delete, int legacy) {
        if (!returnResult) {
            return RESULT_CANCELED;
        }
        if (legacy == SUCCEEDED) {
            return RESULT_OK;
        }
        if (legacy == (delete ? DELETE_ABORTED : INSTALL_ABORTED)) {
            return RESULT_CANCELED;
        }
        return RESULT_FIRST_USER;
    }

    /**
     * Whether the user is told that an install by intent ended with
     * {@code legacy} ("App not installed"), when the app did not ask for
     * the result: as Android's installer, for every failure but the user's
     * own cancel (or refusal of the access to install apps).
     */
    static boolean toldToUser(boolean returnResult, int legacy) {
        return !returnResult && legacy != SUCCEEDED && legacy != INSTALL_ABORTED;
    }
}
