package org.andruna.server;

import java.util.HashMap;
import java.util.List;
import java.util.Map;
import java.util.Set;

/** Host tests of {@link FormSessions}. */
public final class FormSessionsTest {
    private static int sFailures;

    private static final class Form implements FormSessions.Form<String> {
        final int id;
        String activity;
        final Map<String, String> values = new HashMap<>(Map.of("password", "secret"));

        Form(int id, String activity) {
            this.id = id;
            this.activity = activity;
        }

        @Override
        public int id() {
            return id;
        }

        @Override
        public String activity() {
            return activity;
        }

        @Override
        public void clear() {
            values.clear();
        }
    }

    private static void check(Object got, Object want, String what) {
        if (!want.equals(got)) {
            sFailures++;
            System.out.println("FAIL " + what + ": " + got + ", want " + want);
        }
    }

    public static void main(String[] args) {
        FormSessions<String, Form> forms = new FormSessions<>();
        check(forms.abandoned(a -> false), List.of(), "no form");
        Form gone = new Form(1, "gone");
        Form also = new Form(2, "gone");
        Form open = new Form(3, "open");
        List.of(gone, also, open).forEach(forms::put);
        check(forms.abandoned(a -> true), List.of(), "every activity is there");

        for (Form f : forms.abandoned(Set.of("open")::contains)) {
            forms.end(f);
        }
        check(gone.values.isEmpty() && also.values.isEmpty(), true, "nothing typed is kept");
        check(open.values, Map.of("password", "secret"), "another activity's form goes on");
        check(forms.all(), List.of(open), "the open forms");
        check(forms.get(1) == null && forms.get(3) == open, true, "by number");

        // Restored by the activity made anew: it is that one's.
        open.activity = "anew";
        check(forms.abandoned(Set.of("anew")::contains), List.of(), "a restored form");
        check(forms.abandoned(Set.of("open")::contains), List.of(open), "its old activity");
        if (sFailures > 0) {
            System.exit(1);
        }
        System.out.println("FormSessionsTest: ok");
    }
}
