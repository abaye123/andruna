package org.andruna.credentials.client;

/** Several requests, while another app makes its own. */
public final class TogetherActivity extends Steps {
    @Override
    void run() throws Exception {
        for (int i = 0; i < 8; i++) {
            String got = new Ask(this).token("t" + i, 1, "ok").send().get(100);
            if (!got.equals("token t" + i + " 0")) {
                say("FAILED together " + i + ": " + got);
            }
        }
        say("together");
    }
}
