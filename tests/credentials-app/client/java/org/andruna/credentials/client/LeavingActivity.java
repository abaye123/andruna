package org.andruna.credentials.client;

/** Finishes, and takes its time for it, while the provider is asked. */
public final class LeavingActivity extends Steps {
    @Override
    void run() throws Exception {
        // The provider's process runs then, and answers soon.
        say("before: " + new Ask(this).token("l1", 1, "ok").send().get(100));
        waitUntil(true);
        Ask ask = new Ask(this).token("l2", 1, "ok").send();
        runOnUiThread(this::finish);
        say("leaving: " + ask.get(60));
    }

    @Override
    protected void onDestroy() {
        // Until then it is there, and finishes.
        try {
            Thread.sleep(3_000);
        } catch (InterruptedException e) {
            say("FAILED " + e);
        }
        super.onDestroy();
    }
}
