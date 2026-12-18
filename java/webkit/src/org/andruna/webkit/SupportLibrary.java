/*
 * The WebView side of androidx.webkit (ADR 0116).
 */
package org.andruna.webkit;

import android.webkit.WebSettings;

import java.lang.reflect.InvocationHandler;
import java.lang.reflect.Method;
import java.util.Arrays;
import java.util.Collections;
import java.util.List;

/**
 * androidx.webkit, which apps bundle, talks to the WebView provider
 * through "boundary interfaces": it asks the provider's class loader for
 * a factory ({@code createWebViewProviderFactory}, see
 * {@code org.chromium.support_lib_glue.SupportLibReflectionUtil}), wraps
 * the {@link InvocationHandler}s it gets in proxies of its own interfaces
 * and calls them by method name. Without the factory androidx treats every
 * feature that needs the provider as missing; with it, a feature counts as
 * supported only when {@link #FEATURES} names it.
 *
 * <p>{@link #FEATURES} lists only what this provider implements. A method
 * of a feature not in the list is never called by androidx; a call this
 * side does not know fails with {@link UnsupportedOperationException},
 * which is what androidx throws for an unsupported feature.
 */
public final class SupportLibrary {
    private SupportLibrary() {}

    /**
     * The features androidx may use (androidx's feature names, the
     * provider's side of {@code WebViewFeature.isFeatureSupported}).
     * {@code ALGORITHMIC_DARKENING}: WebSettingsCompat's
     * set/isAlgorithmicDarkeningAllowed; {@code FORCE_DARK} and
     * {@code FORCE_DARK_BEHAVIOR}: set/getForceDark and
     * set/getForceDarkStrategy, for apps below target 33 (ADR 0227). All
     * per WebView, by {@link Settings}.
     */
    static final List<String> FEATURES = Collections.unmodifiableList(
            Arrays.asList("ALGORITHMIC_DARKENING", "FORCE_DARK", "FORCE_DARK_BEHAVIOR"));

    /** The factory androidx asks for (WebViewProviderFactoryBoundaryInterface). */
    public static InvocationHandler factory() {
        return new Handler("factory") {
            @Override
            Object call(String name, Object[] args) {
                switch (name) {
                    case "getSupportedFeatures":
                        return FEATURES.toArray(new String[0]);
                    case "getWebkitToCompatConverter":
                        return CONVERTER;
                    default:
                        return unsupported(name);
                }
            }
        };
    }

    /** WebkitToCompatConverterBoundaryInterface: framework objects to handlers. */
    private static final InvocationHandler CONVERTER = new Handler("converter") {
        @Override
        Object call(String name, Object[] args) {
            if ("convertSettings".equals(name) && args != null && args.length == 1
                    && args[0] instanceof WebSettings) {
                return settings((WebSettings) args[0]);
            }
            return unsupported(name);
        }
    };

    /** WebSettingsBoundaryInterface of one WebView's settings. */
    static InvocationHandler settings(WebSettings s) {
        return new Handler("settings") {
            @Override
            Object call(String name, Object[] args) {
                switch (name) {
                    case "setAlgorithmicDarkeningAllowed":
                        s.setAlgorithmicDarkeningAllowed((Boolean) args[0]);
                        return null;
                    case "isAlgorithmicDarkeningAllowed":
                        return s.isAlgorithmicDarkeningAllowed();
                    case "setForceDark":
                        s.setForceDark((Integer) args[0]);
                        return null;
                    case "getForceDark":
                        return s.getForceDark();
                    case "setForceDarkBehavior":
                        if (s instanceof Settings) {
                            ((Settings) s).setForceDarkBehavior((Integer) args[0]);
                        }
                        return null;
                    case "getForceDarkBehavior":
                        return s instanceof Settings ? ((Settings) s).getForceDarkBehavior()
                                : Settings.DARK_STRATEGY_PREFER_WEB_THEME;
                    default:
                        return unsupported(name);
                }
            }
        };
    }

    /** A boundary object: its methods by name, Object's own methods as an object's. */
    abstract static class Handler implements InvocationHandler {
        private final String mWhat;

        Handler(String what) {
            mWhat = what;
        }

        abstract Object call(String name, Object[] args);

        Object unsupported(String name) {
            throw new UnsupportedOperationException("androidx.webkit " + mWhat + "." + name
                    + " is not supported by Andruna's WebView");
        }

        @Override
        public final Object invoke(Object proxy, Method method, Object[] args) {
            String name = method.getName();
            if (method.getDeclaringClass() == Object.class) {
                switch (name) {
                    case "hashCode":
                        return System.identityHashCode(proxy);
                    case "equals":
                        return args != null && args.length == 1 && proxy == args[0];
                    default:
                        return "andruna-webkit " + mWhat;
                }
            }
            return call(name, args);
        }
    }
}
