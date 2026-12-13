/*
 * Parts of the WebView API that WebView2 does not back yet (ADR 0116):
 * honest empty answers, never pretended success.
 */
package org.andruna.webkit;

import android.webkit.TracingConfig;
import android.webkit.TracingController;

import java.io.OutputStream;
import java.util.concurrent.Executor;

final class Unsupported {
    private Unsupported() {}

    /** No tracing: start is ignored and stop reports that none ran. */
    static final TracingController TRACING = new TracingController() {
        @Override
        public void start(TracingConfig tracingConfig) {}

        @Override
        public boolean stop(OutputStream outputStream, Executor executor) {
            return false;
        }

        @Override
        public boolean isTracing() {
            return false;
        }
    };
}
