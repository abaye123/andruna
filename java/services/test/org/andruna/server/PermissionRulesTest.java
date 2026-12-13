package org.andruna.server;

import java.util.List;
import java.util.Map;
import java.util.Objects;

/**
 * Host test of {@link PermissionRules}: owners, groups and the protection
 * level an older app is told. Run by {@code python java/services/build.py
 * --test}; exits 1 on a failure.
 */
public final class PermissionRulesTest {
    private static int sFailures;

    private static void same(Object got, Object want, String what) {
        if (!Objects.equals(got, want)) {
            sFailures++;
            System.out.println("FAIL " + what + ": " + got + ", want " + want);
        }
    }

    private static PermissionRules.Declared<String> d(String name, String group, String info) {
        return new PermissionRules.Declared<>(name, group, info);
    }

    public static void main(String[] args) {
        List<PermissionRules.Declared<String>> platform = List.of(
                d("android.permission.CAMERA", "android.permission-group.UNDEFINED", "camera"),
                d("android.permission.INTERNET", null, "internet"));
        List<PermissionRules.Declared<String>> first = List.of(
                d("com.a.PERM", "com.a.GROUP", "a's"),
                d("android.permission.CAMERA", null, "a's camera"),
                d(null, null, "nameless"));
        List<PermissionRules.Declared<String>> second = List.of(
                d("com.a.PERM", null, "b's"),
                d("com.b.PERM", "com.a.GROUP", "b's own"));
        Map<String, PermissionRules.Declared<String>> owners =
                PermissionRules.owners(List.of(platform, first, second));
        same(owners.get("android.permission.CAMERA").info, "camera", "the platform's first");
        same(owners.get("com.a.PERM").info, "a's", "the first package's declaration");
        same(owners.get("com.b.PERM").info, "b's own", "a name of its own");
        same(owners.size(), 4, "each name once, none without a name");

        Map<String, String> groups = Map.of("com.a.GROUP", "group",
                "android.permission-group.UNDEFINED", "undefined");
        same(PermissionRules.inGroup(owners.values(), groups, "com.a.GROUP"),
                List.of("a's", "b's own"), "the group's permissions, of all owners");
        same(PermissionRules.inGroup(owners.values(), groups, null), List.of("internet"),
                "those without a group");
        same(PermissionRules.inGroup(owners.values(), groups, "com.c.NONE"), null,
                "an unknown group");
        same(PermissionRules.inGroup(owners.values(), Map.of(),
                "android.permission-group.UNDEFINED"), null, "a group nobody declares");

        int dangerousInstant = 0x1 | 0x1000;
        int signaturePrivileged = 0x2 | 0x10;
        same(PermissionRules.levelFor(dangerousInstant, 34), dangerousInstant,
                "API 26+: the whole level");
        same(PermissionRules.levelFor(dangerousInstant, 25), 0x1, "before 26: the base");
        same(PermissionRules.levelFor(signaturePrivileged, 25), signaturePrivileged,
                "a signature permission keeps its flags");
        if (sFailures > 0) {
            System.out.println(sFailures + " failures");
            System.exit(1);
        }
        System.out.println("PermissionRulesTest ok");
    }
}
