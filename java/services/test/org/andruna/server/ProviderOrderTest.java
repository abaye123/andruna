package org.andruna.server;

import java.util.ArrayList;
import java.util.Arrays;
import java.util.List;

/**
 * Host test of {@link ProviderOrder}: the order in which a process installs
 * its content providers (Packages.processProviders). Run by
 * {@code python java/services/build.py --test}; exits 1 on a failure.
 */
public final class ProviderOrderTest {
    private static int sFailures;

    /** A provider: its class name and android:initOrder. */
    private record P(String name, int initOrder) {}

    private static List<String> sorted(P... providers) {
        List<P> list = new ArrayList<>(Arrays.asList(providers));
        ProviderOrder.sort(list, P::initOrder);
        List<String> names = new ArrayList<>();
        for (P p : list) {
            names.add(p.name());
        }
        return names;
    }

    private static void same(List<String> got, List<String> want, String what) {
        if (!want.equals(got)) {
            sFailures++;
            System.out.println("FAIL " + what + ": " + got);
        }
    }

    public static void main(String[] args) {
        // The merged manifest puts the app's providers before the
        // libraries'; Firebase's (initOrder 100) still comes first, so an
        // app provider or androidx.startup initializer that uses Firebase
        // finds it initialized (issues 129, 139).
        same(sorted(new P("app.FlavorInitProvider", 0),
                        new P("androidx.startup.InitializationProvider", 0),
                        new P("com.google.firebase.provider.FirebaseInitProvider", 100)),
                List.of("com.google.firebase.provider.FirebaseInitProvider",
                        "app.FlavorInitProvider", "androidx.startup.InitializationProvider"),
                "highest initOrder first, others in manifest order");
        // Negative orders go last; equal orders keep the manifest's order.
        same(sorted(new P("a", -5), new P("b", 3), new P("c", 0), new P("d", 3), new P("e", 0)),
                List.of("b", "d", "c", "e", "a"), "stable, descending");
        same(sorted(), List.of(), "no providers");
        if (sFailures > 0) {
            System.exit(1);
        }
        System.out.println("ProviderOrderTest: ok");
    }
}
