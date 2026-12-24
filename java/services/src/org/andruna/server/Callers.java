package org.andruna.server;

import android.os.Process;

import java.util.List;

/** Checks of the package a Binder caller names. */
final class Callers {
    private Callers() {}

    /** Throws, as Android, when an isolated service's process calls {@code method}. */
    static void enforceNotIsolated(String method) {
        if (android.os.Process.isIsolatedUid(android.os.Binder.getCallingUid())) {
            throw new SecurityException("Isolated process not allowed to call " + method);
        }
    }

    /**
     * Throws, as Android's services do, when {@code uid} is an app that does
     * not run as {@code pkg}. System uids may name any package.
     */
    static void checkPackage(Control control, int uid, String pkg) {
        if (uid < Process.FIRST_APPLICATION_UID) {
            return;
        }
        if (pkg != null) {
            List<Control.Pkg> pkgs = control.packagesForUid(uid);
            for (Control.Pkg p : pkgs) {
                if (p.name.equals(pkg)) {
                    return;
                }
            }
        }
        throw new SecurityException("uid " + uid + " is not " + pkg);
    }
}
