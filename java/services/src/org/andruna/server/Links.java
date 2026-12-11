package org.andruna.server;

import android.content.ComponentName;
import android.content.Intent;
import android.content.pm.ActivityInfo;
import android.net.Uri;
import android.util.Slog;

import java.util.ArrayList;
import java.util.List;

/**
 * Links from Windows to apps (ADR 0199): sysd's {@code open-link} line
 * names the packages whose user agreed and a URI it checked. The intent is
 * built here from the URI alone, as a browser's: {@code ACTION_VIEW} and
 * {@code CATEGORY_BROWSABLE}, without extras, component or flags from
 * outside. It starts only activities {@link Packages#linkActivity} names.
 *
 * <p>A URI may carry a sign-in code: it is never logged.
 */
final class Links {
    private static final String TAG = "AndrunaLinks";

    /** Gives an intent to an activity ({@link ActivityTaskManagerService#startByUser}). */
    interface Delivery {
        /**
         * True when the package's running process took it; false when it is
         * kept for the process that has to start.
         */
        boolean deliver(ActivityInfo target, Intent intent);
    }

    private final Packages mPackages;
    private final Delivery mDelivery;

    Links(Packages packages, Delivery delivery) {
        mPackages = packages;
        mDelivery = delivery;
    }

    /** Opens {@code uri} in one of {@code packages}; the rest of sysd's {@code link} reply. */
    String open(List<String> packages, String uri) {
        Uri data = Uri.parse(uri);
        List<ActivityInfo> targets = new ArrayList<>();
        for (String p : packages) {
            ActivityInfo a = mPackages.linkActivity(p, data);
            if (a != null) {
                targets.add(a);
            }
        }
        if (targets.isEmpty()) {
            return "none";
        }
        if (targets.size() > 1) {
            StringBuilder b = new StringBuilder("choose ");
            for (int i = 0; i < targets.size(); i++) {
                b.append(i > 0 ? "," : "").append(targets.get(i).packageName);
            }
            return b.toString();
        }
        ActivityInfo a = targets.get(0);
        Intent intent = new Intent(Intent.ACTION_VIEW, data)
                .addCategory(Intent.CATEGORY_BROWSABLE)
                .setComponent(new ComponentName(a.packageName, a.name))
                .addFlags(Intent.FLAG_ACTIVITY_NEW_TASK);
        boolean running = mDelivery.deliver(a, intent);
        Slog.i(TAG, "a " + data.getScheme() + " link for " + a.packageName + "/" + a.name
                + (running ? "" : ", which starts"));
        return running ? "delivered " + a.packageName
                : "start " + a.packageName + " " + a.name;
    }

    /**
     * {@code intent} for the log: its action, component or package, and of
     * its data only the scheme ({@code Intent.toString} has custom URIs in
     * full).
     */
    static String describe(Intent intent) {
        if (intent == null) {
            return "no intent";
        }
        StringBuilder b = new StringBuilder("{").append(intent.getAction());
        if (intent.getScheme() != null) {
            b.append(' ').append(intent.getScheme()).append(":...");
        }
        if (intent.getType() != null) {
            b.append(" type ").append(intent.getType());
        }
        if (intent.getComponent() != null) {
            b.append(' ').append(intent.getComponent().flattenToShortString());
        } else if (intent.getPackage() != null) {
            b.append(" in ").append(intent.getPackage());
        }
        return b.append('}').toString();
    }
}
