package org.andruna.credentials.client;

import android.os.Process;

/** Its process ends while the provider's screen is open. */
public final class GoneActivity extends Steps {
    @Override
    void run() throws Exception {
        new Ask(this).token("g", 1, "wait").send();
        waitUntil(false);
        say("goes");
        Thread.sleep(2_000);
        Process.killProcess(Process.myPid());
    }
}
