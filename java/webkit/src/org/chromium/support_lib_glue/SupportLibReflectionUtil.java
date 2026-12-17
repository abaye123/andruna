/*
 * Where androidx.webkit finds the WebView provider's side (ADR 0116).
 */
package org.chromium.support_lib_glue;

import java.lang.reflect.InvocationHandler;

/**
 * androidx.webkit loads this class by name from the WebView provider's
 * class loader and calls {@link #createWebViewProviderFactory}; the name
 * is androidx's, not Andruna's choice. The factory is
 * {@link org.andruna.webkit.SupportLibrary}'s.
 */
public final class SupportLibReflectionUtil {
    private SupportLibReflectionUtil() {}

    public static InvocationHandler createWebViewProviderFactory() {
        return org.andruna.webkit.SupportLibrary.factory();
    }
}
