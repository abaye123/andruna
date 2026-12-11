package org.andruna.server;

import java.util.ArrayList;
import java.util.List;
import java.util.Locale;
import java.util.Set;

/**
 * Finds the sign-in fields among an activity's fields (ADR 0208): by the
 * app's autofill hints, else password input types with the text field before
 * them. One-time codes, payment cards and new passwords are told apart, so
 * that they are never filled. Plain Java with no framework types, for the
 * host tests; nothing here sees what the fields contain.
 *
 * @param <K> what names a field
 */
public final class SignInForm<K> {
    /** The user name to fill, or null. */
    public K user;
    /** The password to fill, or null. */
    public K password;
    /** The user name to save the password with, or null. */
    public K saveUser;
    /** The password to save: {@link #password}, or the new one of a form that sets it. */
    public K savePassword;
    /** A second field that repeats {@link #savePassword}, or null. */
    public K confirm;

    /** One field, in the order of the screen. */
    public static final class Field<K> {
        final K key;
        final List<String> hints = new ArrayList<>();
        final int inputType;
        final List<String> words;
        final String label;

        /**
         * @param hints the app's autofill hints, or an HTML field's
         *     {@code autocomplete} words; may be null
         * @param inputType the view's input type
         * @param name the view's resource name, or null
         * @param label the hint text shown in the empty field, or null
         */
        public Field(K key, String[] hints, int inputType, String name, String label) {
            this.key = key;
            if (hints != null) {
                for (String h : hints) {
                    if (h != null && !h.isBlank()) {
                        this.hints.add(h.trim().toLowerCase(Locale.ROOT).replace("_", "")
                                .replace("-", ""));
                    }
                }
            }
            this.inputType = inputType;
            this.label = label == null ? "" : label.toLowerCase(Locale.ROOT);
            this.words = new ArrayList<>(words(name));
            this.words.addAll(words(label));
        }

        boolean says(Set<String> any) {
            for (String w : words) {
                if (any.contains(w)) {
                    return true;
                }
            }
            return false;
        }
    }

    private enum Role { USER, PASSWORD, NEW_PASSWORD, NEW_USER, TEXT, OTHER }

    // android.text.InputType.
    private static final int CLASS_MASK = 0x0f;
    private static final int CLASS_TEXT = 0x01;
    private static final int CLASS_NUMBER = 0x02;
    private static final int CLASS_PHONE = 0x03;
    private static final int VARIATION_MASK = 0x0ff0;
    private static final int FLAG_MULTI_LINE = 0x20000;
    private static final int TEXT_PASSWORD = 0x80;
    private static final int TEXT_VISIBLE_PASSWORD = 0x90;
    private static final int TEXT_WEB_PASSWORD = 0xe0;
    private static final int NUMBER_PASSWORD = 0x10;

    private static final Set<String> USER_HINTS = Set.of("username", "emailaddress", "email",
            "phone", "phonenumber", "phonenational", "tel");
    private static final Set<String> PASSWORD_HINTS =
            Set.of("password", "passwordauto", "currentpassword");
    /** Words in a field's name or label. */
    private static final Set<String> PASSWORD_WORDS = Set.of("password", "passwd", "pwd", "pass",
            "passcode", "סיסמה", "סיסמת");
    private static final Set<String> CODE_WORDS = Set.of("otp", "code", "cvv", "cvc", "csc", "cvn",
            "token", "verification", "captcha", "sms", "totp", "2fa", "mfa", "card",
            "קוד", "הקוד", "כרטיס");
    private static final Set<String> NEW_WORDS = Set.of("new", "confirm", "confirmation", "repeat",
            "retype", "reenter", "again", "חדשה", "אימות",
            "שוב");

    private SignInForm() {}

    /** "etLogin_passwordNew" is et, login, password, new. */
    static List<String> words(String s) {
        List<String> out = new ArrayList<>();
        if (s == null) {
            return out;
        }
        StringBuilder w = new StringBuilder();
        boolean lower = false;
        for (int i = 0; i < s.length(); i++) {
            char c = s.charAt(i);
            boolean part = Character.isLetterOrDigit(c);
            if ((!part || (Character.isUpperCase(c) && lower)) && w.length() > 0) {
                out.add(w.toString().toLowerCase(Locale.ROOT));
                w.setLength(0);
            }
            if (part) {
                w.append(c);
            }
            lower = Character.isLowerCase(c) || Character.isDigit(c);
        }
        if (w.length() > 0) {
            out.add(w.toString().toLowerCase(Locale.ROOT));
        }
        return out;
    }

    private static <K> boolean passwordType(Field<K> f) {
        int variation = f.inputType & VARIATION_MASK;
        return switch (f.inputType & CLASS_MASK) {
            case CLASS_TEXT -> variation == TEXT_PASSWORD || variation == TEXT_WEB_PASSWORD
                    // Also how apps turn off suggestions in other fields.
                    || (variation == TEXT_VISIBLE_PASSWORD && f.says(PASSWORD_WORDS));
            case CLASS_NUMBER -> variation == NUMBER_PASSWORD;
            default -> false;
        };
    }

    private static <K> Role role(Field<K> f) {
        // The app's word first.
        for (String h : f.hints) {
            if (USER_HINTS.contains(h)) {
                return Role.USER;
            }
            if (PASSWORD_HINTS.contains(h)) {
                return Role.PASSWORD;
            }
            if (h.equals("newpassword")) {
                return Role.NEW_PASSWORD;
            }
            if (h.equals("newusername")) {
                return Role.NEW_USER;
            }
        }
        if (!f.hints.isEmpty() && !f.hints.contains("on") && !f.hints.contains("off")) {
            // A one-time code, a card, an address, a name.
            return Role.OTHER;
        }
        if (passwordType(f)) {
            if (f.says(CODE_WORDS) && !f.says(PASSWORD_WORDS)) {
                return Role.OTHER;
            }
            return f.says(NEW_WORDS) ? Role.NEW_PASSWORD : Role.PASSWORD;
        }
        boolean text = switch (f.inputType & CLASS_MASK) {
            case CLASS_TEXT -> (f.inputType & FLAG_MULTI_LINE) == 0;
            case CLASS_NUMBER, CLASS_PHONE -> true;
            default -> false;
        };
        return text && !f.says(CODE_WORDS) ? Role.TEXT : Role.OTHER;
    }

    /** The form {@code fields} make, or null when they are not for signing in. */
    public static <K> SignInForm<K> find(List<Field<K>> fields) {
        List<Role> roles = new ArrayList<>();
        List<Integer> current = new ArrayList<>();
        List<Integer> fresh = new ArrayList<>();
        for (int i = 0; i < fields.size(); i++) {
            Role r = role(fields.get(i));
            roles.add(r);
            if (r == Role.PASSWORD) {
                current.add(i);
            } else if (r == Role.NEW_PASSWORD) {
                fresh.add(i);
            }
        }
        // Two passwords the app says nothing about are a new one and its
        // repetition; three, the old one before them.
        if (fresh.isEmpty() && current.size() > 1 && !hinted(fields, current)) {
            int keep = current.size() > 2 ? 1 : 0;
            fresh.addAll(current.subList(keep, current.size()));
            current = new ArrayList<>(current.subList(0, keep));
        }
        SignInForm<K> form = new SignInForm<>();
        if (!current.isEmpty()) {
            int p = current.get(0);
            form.password = fields.get(p).key;
            form.savePassword = form.password;
            form.user = userOf(fields, roles, p, Role.USER);
            form.saveUser = form.user;
        }
        if (!fresh.isEmpty()) {
            int p = fresh.get(0);
            form.savePassword = fields.get(p).key;
            form.confirm = fresh.size() > 1 ? fields.get(fresh.get(1)).key : null;
            K named = userOf(fields, roles, p, Role.NEW_USER);
            form.saveUser = named != null ? named : userOf(fields, roles, p, Role.USER);
        }
        if (form.savePassword == null) {
            // The first of two steps: only when the app names the field.
            for (Field<K> f : fields) {
                if (f.hints.contains("username")) {
                    form.user = f.key;
                    form.saveUser = f.key;
                    return form;
                }
            }
            return null;
        }
        return form;
    }

    private static <K> boolean hinted(List<Field<K>> fields, List<Integer> which) {
        for (int i : which) {
            if (!fields.get(i).hints.isEmpty()) {
                return true;
            }
        }
        return false;
    }

    /** The user name of the password at {@code p}: a hinted one, else the text before it. */
    private static <K> K userOf(List<Field<K>> fields, List<Role> roles, int p, Role hinted) {
        for (int i = p - 1; i >= 0; i--) {
            if (roles.get(i) == hinted) {
                return fields.get(i).key;
            }
        }
        for (int i = p + 1; i < fields.size(); i++) {
            if (roles.get(i) == hinted) {
                return fields.get(i).key;
            }
        }
        if (hinted == Role.NEW_USER) {
            return null;
        }
        for (int i = p - 1; i >= 0; i--) {
            if (roles.get(i) == Role.TEXT) {
                return fields.get(i).key;
            }
        }
        return null;
    }
}
