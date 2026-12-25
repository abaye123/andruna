package org.andruna.speechclient;

import android.content.ComponentName;

import java.util.ArrayList;
import java.util.List;

/** Everything a recogniser is asked. */
public final class MainActivity extends Steps {
    private static final String SERVICE = "org.andruna.recognizer.FixedService";

    @Override
    void run() throws Exception {
        look();
        speak("org.andruna.recognizer");
        Ear e = new Ear().create(null, true).start("ok");
        say("default: " + e.next(60) + " " + e.next(10));
        e.start("ok");
        say("again: " + e.next(10) + " " + e.next(10));

        e.start("wait");
        say("stopped: " + e.next(10) + " " + main(() -> {
            e.recognizer.stopListening();
            return e;
        }).next(10));

        e.start("wait");
        String first = e.next(10);
        e.start("ok");
        say("twice: " + first + " " + e.next(10));
        main(() -> {
            e.recognizer.cancel();
            return null;
        });
        say("canceled: " + e.next(3));

        e.start("die");
        say("its process ends: " + e.next(10) + " " + e.next(10));
        String after = "";
        for (int i = 0; i < 30 && !after.startsWith("listens"); i++) {
            Thread.sleep(1_000);
            after = e.start("ok").next(10);
        }
        say("after that: " + after + " " + e.next(10));

        Ear named = new Ear().create(
                new ComponentName("org.andruna.recognizer.second", SERVICE), true).start("ok");
        String n = named.next(60);
        say("the second: " + (n.startsWith("error") ? n : n + " " + named.next(10)));
        say("a hidden one: " + new Ear().create(new ComponentName("org.andruna.recognizer",
                "org.andruna.recognizer.HiddenService"), true).start("ok").next(30));
        named.destroy();

        // One is open; no app gets more than ten.
        List<Ear> many = new ArrayList<>();
        for (int i = 0; i < 9; i++) {
            Ear m = new Ear().create(null, true).start("ok");
            String s = m.next(30) + " " + m.next(10);
            if (!s.startsWith("listens [")) {
                say("failed: session " + i + " " + s);
            }
            many.add(m);
        }
        say("an eleventh: " + new Ear().create(null, true).start("ok").next(30));
        for (Ear m : many) {
            m.destroy();
        }
        Thread.sleep(500);
        Ear f = new Ear().create(null, true).start("ok");
        say("after they closed: " + f.next(30) + " " + f.next(10));
        f.destroy();
        e.start("wait");
        say("open: " + e.next(10));
        e.destroy();
    }
}
