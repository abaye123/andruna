package org.andruna.server;

import java.util.List;
import java.util.function.ToIntFunction;

/**
 * The order in which a process installs its content providers, as
 * Android's package manager returns them (queryContentProviders, sorted by
 * {@code sProviderInitOrderSorter}): the highest {@code android:initOrder}
 * first, providers of equal order in the order they were given (the
 * manifest's). ActivityThread installs them in that order before
 * Application.onCreate, so a library's provider that declares an order
 * (FirebaseInitProvider: 100) runs before the app's own providers, which
 * may use what it set up. Framework-free so the host tests can run it.
 */
final class ProviderOrder {
    private ProviderOrder() {}

    /** Sorts {@code providers} in place, highest {@code initOrder} first, stable. */
    static <T> void sort(List<T> providers, ToIntFunction<T> initOrder) {
        // List.sort is a stable merge sort: equal orders keep their places.
        providers.sort((a, b) -> Integer.compare(initOrder.applyAsInt(b),
                initOrder.applyAsInt(a)));
    }
}
