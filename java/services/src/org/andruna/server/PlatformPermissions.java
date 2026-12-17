package org.andruna.server;

import android.content.pm.PermissionGroupInfo;
import android.content.pm.PermissionInfo;
import android.content.res.ApkAssets;
import android.content.res.Resources;
import android.content.res.XmlResourceParser;
import android.util.Slog;

import com.android.internal.pm.pkg.component.AconfigFlags;

import org.xmlpull.v1.XmlPullParser;

import java.util.ArrayList;
import java.util.Collections;
import java.util.HashSet;
import java.util.List;
import java.util.Set;

/**
 * The permissions and permission groups of the platform package
 * {@code android}, read from framework-res's own manifest as Android's
 * package parser reads them (the legacy PackageParser the system server
 * uses refuses that manifest, {@link PlatformPackage}): name, label,
 * description, icon, group, protection level and flags, the background
 * permission and the request texts. Also the platform's protected
 * broadcasts ({@code <protected-broadcast>}), the actions only the system
 * may send. An element behind a feature flag that is off is left out, as
 * {@code AconfigFlags.skipCurrentElement} decides.
 */
final class PlatformPermissions {
    private static final String TAG = "AndrunaPermissions";
    private static final String ANDROID = "http://schemas.android.com/apk/res/android";
    private static PlatformPermissions sRead;

    final List<PermissionRules.Declared<PermissionInfo>> permissions = new ArrayList<>();
    final List<PermissionRules.Declared<PermissionGroupInfo>> groups = new ArrayList<>();
    /** The actions of framework-res's {@code <protected-broadcast>} elements. */
    private final Set<String> mProtectedBroadcasts = new HashSet<>();
    final Set<String> protectedBroadcasts = Collections.unmodifiableSet(mProtectedBroadcasts);

    private PlatformPermissions() {}

    /** Read once; empty when framework-res cannot be read. */
    static synchronized PlatformPermissions get() {
        if (sRead == null) {
            sRead = new PlatformPermissions();
            try (XmlResourceParser p = manifest()) {
                sRead.read(p);
            } catch (Exception e) {
                Slog.w(TAG, "cannot read the platform's permissions", e);
            }
            Slog.i(TAG, "platform: " + sRead.permissions.size() + " permissions, "
                    + sRead.groups.size() + " groups, " + sRead.protectedBroadcasts.size()
                    + " protected broadcasts");
        }
        return sRead;
    }

    /** framework-res's manifest, from the system's resources when they have it. */
    private static XmlResourceParser manifest() throws java.io.IOException {
        for (ApkAssets a : Resources.getSystem().getAssets().getApkAssets()) {
            if (Packages.FRAMEWORK_RES.equals(a.getAssetPath())) {
                return a.openXml("AndroidManifest.xml");
            }
        }
        return ApkAssets.loadFromPath(Packages.FRAMEWORK_RES).openXml("AndroidManifest.xml");
    }

    /** What an element says: its {@code android:} attributes by name. */
    private static final class Attrs {
        String name;
        String label;
        int labelRes;
        int descriptionRes;
        int icon;
        String group;
        int protectionLevel;
        int flags;
        String backgroundPermission;
        int request;
        int priority;
        int requestDetail;
        int backgroundRequest;
        int backgroundRequestDetail;
    }

    private static Attrs attrs(XmlResourceParser p) {
        Attrs a = new Attrs();
        for (int i = 0; i < p.getAttributeCount(); i++) {
            String ns = p.getAttributeNamespace(i);
            if (ns != null && !ns.isEmpty() && !ANDROID.equals(ns)) {
                continue;
            }
            int ref = p.getAttributeResourceValue(i, 0);
            switch (p.getAttributeName(i)) {
                case "name":
                    a.name = p.getAttributeValue(i);
                    break;
                case "label":
                    if (ref != 0) {
                        a.labelRes = ref;
                    } else {
                        a.label = p.getAttributeValue(i);
                    }
                    break;
                case "description":
                    a.descriptionRes = ref;
                    break;
                case "icon":
                    a.icon = ref;
                    break;
                case "permissionGroup":
                    a.group = p.getAttributeValue(i);
                    break;
                case "protectionLevel":
                    a.protectionLevel = p.getAttributeIntValue(i, 0);
                    break;
                case "permissionFlags":
                case "permissionGroupFlags":
                    a.flags = p.getAttributeIntValue(i, 0);
                    break;
                case "backgroundPermission":
                    a.backgroundPermission = p.getAttributeValue(i);
                    break;
                case "request":
                    a.request = ref;
                    break;
                case "priority":
                    a.priority = p.getAttributeIntValue(i, 0);
                    break;
                case "requestDetail":
                    a.requestDetail = ref;
                    break;
                case "backgroundRequest":
                    a.backgroundRequest = ref;
                    break;
                case "backgroundRequestDetail":
                    a.backgroundRequestDetail = ref;
                    break;
                default:
                    break;
            }
        }
        return a;
    }

    /** Whether the element is behind a feature flag that leaves it out. */
    private static boolean skipped(XmlResourceParser p) {
        if (p.getAttributeValue(ANDROID, "featureFlag") == null) {
            return false;
        }
        try {
            return AconfigFlags.getInstance().skipCurrentElement(null, p);
        } catch (RuntimeException | LinkageError e) {
            // Without the flags, as Android without manifest flagging.
            return false;
        }
    }

    private void read(XmlResourceParser p) throws Exception {
        int type;
        while ((type = p.next()) != XmlPullParser.END_DOCUMENT) {
            if (type != XmlPullParser.START_TAG || p.getDepth() != 2) {
                continue;
            }
            if ("protected-broadcast".equals(p.getName())) {
                // As Android's parser: the name only, also behind a flag.
                String action = skipped(p) ? null : p.getAttributeValue(ANDROID, "name");
                if (action != null) {
                    mProtectedBroadcasts.add(action.intern());
                }
                continue;
            }
            boolean permission = "permission".equals(p.getName());
            if ((!permission && !"permission-group".equals(p.getName())) || skipped(p)) {
                continue;
            }
            Attrs a = attrs(p);
            if (a.name == null) {
                continue;
            }
            if (permission) {
                PermissionInfo pi = new PermissionInfo(a.backgroundPermission);
                pi.name = a.name;
                pi.packageName = Packages.FRAMEWORK;
                pi.labelRes = a.labelRes;
                pi.nonLocalizedLabel = a.label;
                pi.descriptionRes = a.descriptionRes;
                pi.icon = a.icon;
                pi.group = a.group;
                pi.protectionLevel = PermissionInfo.fixProtectionLevel(a.protectionLevel);
                pi.flags = a.flags;
                pi.requestRes = a.request;
                permissions.add(new PermissionRules.Declared<>(pi.name, pi.group, pi));
            } else {
                PermissionGroupInfo gi = new PermissionGroupInfo(a.requestDetail,
                        a.backgroundRequest, a.backgroundRequestDetail);
                gi.name = a.name;
                gi.packageName = Packages.FRAMEWORK;
                gi.labelRes = a.labelRes;
                gi.nonLocalizedLabel = a.label;
                gi.descriptionRes = a.descriptionRes;
                gi.icon = a.icon;
                gi.priority = a.priority;
                gi.flags = a.flags;
                gi.requestRes = a.request;
                groups.add(new PermissionRules.Declared<>(gi.name, null, gi));
            }
        }
    }
}
