package org.andruna.server;

import org.andruna.server.SignInForm.Field;

import java.util.Arrays;
import java.util.List;
import java.util.Objects;

/**
 * Host test of {@link SignInForm}: which fields are filled and saved, and
 * which never are. Run by {@code python java/services/build.py --test};
 * exits 1 on a failure.
 */
public final class SignInFormTest {
    private static final int TEXT = 0x01;
    private static final int EMAIL = 0x21;
    private static final int PASSWORD = 0x81;
    private static final int VISIBLE = 0x91;
    private static final int PIN = 0x12;
    private static final int NUMBER = 0x02;

    private static int sFailures;

    private static void check(boolean ok, String what) {
        if (!ok) {
            sFailures++;
            System.out.println("FAIL " + what);
        }
    }

    private static Field<String> f(String key, int type, String... hints) {
        return new Field<>(key, hints, type, key, null);
    }

    @SafeVarargs
    private static SignInForm<String> find(Field<String>... fields) {
        return SignInForm.find(List.of(fields));
    }

    private static void fills(SignInForm<String> s, String user, String password, String what) {
        check(s != null && Objects.equals(s.user, user) && Objects.equals(s.password, password)
                && Objects.equals(s.saveUser, user) && Objects.equals(s.savePassword, password),
                what);
    }

    private static void saves(SignInForm<String> s, String user, String password, String confirm,
            String what) {
        check(s != null && Objects.equals(s.saveUser, user)
                && Objects.equals(s.savePassword, password)
                && Objects.equals(s.confirm, confirm), what);
    }

    public static void main(String[] args) {
        check(SignInForm.words("etLogin_passwordNew").equals(
                Arrays.asList("et", "login", "password", "new")), "words");

        // Hints.
        fills(find(f("a", TEXT, "username"), f("b", PASSWORD, "password")), "a", "b", "hints");
        fills(find(f("a", EMAIL, "emailAddress"), f("b", TEXT, "password")), "a", "b",
                "a hint is enough without the input type");
        fills(find(f("b", PASSWORD, "password"), f("a", TEXT, "username")), "a", "b",
                "a hinted user name after the password");
        fills(find(f("q", TEXT), f("a", TEXT, "username"), f("x", TEXT), f("b", PASSWORD)),
                "a", "b", "the hinted name, not the nearest text");
        fills(find(f("a", TEXT, "username")), "a", null, "the first of two steps");
        check(find(f("mail", EMAIL, "emailAddress")) == null, "an address alone is no sign-in");

        // Input types.
        fills(find(f("search", TEXT), f("a", TEXT), f("b", PASSWORD)), "a", "b",
                "the text before the password");
        fills(find(f("id", NUMBER), f("b", PIN)), "id", "b", "a numeric password");
        fills(find(f("b", PASSWORD), f("later", TEXT)), null, "b", "no text before it");
        fills(find(f("notes", TEXT | 0x20000), f("b", PASSWORD)), null, "b",
                "a text of many lines is no name");
        fills(find(f("a", TEXT), f("userPassword", VISIBLE)), "a", "userPassword",
                "a password shown");
        check(find(f("a", TEXT), f("plate", VISIBLE)) == null, "suggestions turned off");
        check(find(f("a", TEXT), f("c", EMAIL)) == null, "no password, no sign-in");
        check(find() == null, "no fields");

        // Never filled.
        check(find(f("a", TEXT, "smsOTPCode")) == null, "a one-time code");
        check(find(f("a", PIN, "smsOTPCode1")) == null, "a digit of a one-time code");
        check(find(f("phone", NUMBER), f("otpView", PIN)) == null, "a code by its name");
        check(find(f("a", TEXT), new Field<>("x", null, PIN, null,
                "קוד חד פעמי")) == null,
                "a code by its label");
        check(find(f("a", NUMBER, "creditCardNumber"),
                f("b", PIN, "creditCardSecurityCode")) == null, "a card");
        check(find(f("number", NUMBER), f("cvv", PIN)) == null, "a card without hints");
        fills(find(f("a", TEXT, "personName"), f("b", PASSWORD, "password")), null, "b",
                "a person's name is not the user name");

        // New passwords are saved, not filled.
        SignInForm<String> s = find(f("a", TEXT, "newUsername"), f("b", PASSWORD, "newPassword"),
                f("c", PASSWORD, "newPassword"));
        saves(s, "a", "b", "c", "a registration with hints");
        check(s.user == null && s.password == null, "a registration is not filled");
        s = find(f("a", EMAIL), f("b", PASSWORD), f("c", PASSWORD));
        saves(s, "a", "b", "c", "a registration without hints");
        check(s.password == null, "two passwords are not filled");
        s = find(f("old", PASSWORD), f("b", PASSWORD), f("c", PASSWORD));
        saves(s, null, "b", "c", "a change of password");
        check("old".equals(s.password), "the old password is filled");
        s = find(f("a", TEXT), f("passwordNew", PASSWORD));
        check(s.password == null && "passwordNew".equals(s.savePassword), "new by its name");

        if (sFailures > 0) {
            System.exit(1);
        }
        System.out.println("SignInFormTest: ok");
    }
}
