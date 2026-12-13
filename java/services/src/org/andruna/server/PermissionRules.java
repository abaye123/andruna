package org.andruna.server;

import java.util.ArrayList;
import java.util.Collection;
import java.util.LinkedHashMap;
import java.util.List;
import java.util.Map;
import java.util.Objects;

/**
 * What the permission manager answers about declared permissions and
 * permission groups ({@link PermissionManagerService}), as Android's
 * PermissionManagerServiceImpl and its registry decide it. Plain Java, so
 * the host tests run it.
 */
final class PermissionRules {
    private PermissionRules() {}

    /** {@code PermissionInfo.PROTECTION_MASK_BASE}. */
    static final int PROTECTION_MASK_BASE = 0xf;
    /** {@code PermissionInfo.PROTECTION_SIGNATURE}. */
    static final int PROTECTION_SIGNATURE = 2;
    /** {@code Build.VERSION_CODES.O}. */
    static final int O = 26;

    /** One declaration of a permission or a group. */
    static final class Declared<T> {
        final String name;
        /** The group of a permission ({@code android:permissionGroup}), or null. */
        final String group;
        final T info;

        Declared(String name, String group, T info) {
            this.name = name;
            this.group = group;
            this.info = info;
        }
    }

    /**
     * The owner's declaration of each name: the first among
     * {@code byOwner}, which lists the platform's first, then the
     * packages' (Android's registry keeps the first declaration; a later
     * package that declares the name again does not own it).
     */
    static <T> Map<String, Declared<T>> owners(List<List<Declared<T>>> byOwner) {
        Map<String, Declared<T>> out = new LinkedHashMap<>();
        for (List<Declared<T>> one : byOwner) {
            for (Declared<T> d : one) {
                if (d.name != null) {
                    out.putIfAbsent(d.name, d);
                }
            }
        }
        return out;
    }

    /**
     * {@code queryPermissionsByGroup}: the permissions of {@code group},
     * or of none for null; null when there is no such group.
     */
    static <T> List<T> inGroup(Collection<Declared<T>> permissions,
            Map<String, ?> groups, String group) {
        if (group != null && !groups.containsKey(group)) {
            return null;
        }
        List<T> out = new ArrayList<>();
        for (Declared<T> d : permissions) {
            if (Objects.equals(d.group, group)) {
                out.add(d.info);
            }
        }
        return out;
    }

    /**
     * The protection level an app of {@code targetSdk} is told
     * ({@code Permission.generatePermissionInfo}): an app that targets an
     * API level below 26 gets the base level only, except for a signature
     * permission, which keeps its flags.
     */
    static int levelFor(int protectionLevel, int targetSdk) {
        if (targetSdk >= O) {
            return protectionLevel;
        }
        int base = protectionLevel & PROTECTION_MASK_BASE;
        return base == PROTECTION_SIGNATURE ? protectionLevel : base;
    }
}
