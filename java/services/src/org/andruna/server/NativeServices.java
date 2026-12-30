package org.andruna.server;

import android.content.pm.PackageParser;
import android.content.pm.ServiceInfo;
import android.content.res.ApkAssets;
import android.content.res.AssetManager;
import android.content.res.XmlResourceParser;
import android.util.Slog;

import org.xmlpull.v1.XmlPullParser;
import org.xmlpull.v1.XmlPullParserException;

import java.io.IOException;
import java.util.HashSet;
import java.util.Set;

/**
 * Services that run without the Android Runtime ({@code
 * android:nativeService}, API 37): the manifest names no class for them but a
 * library. The parser {@link Packages} uses does not know the attribute, so
 * it is read here, into the flag Android's own parser sets. Andruna has no
 * process without the runtime yet (docs/plan/quality-debt.md): what binds or
 * starts such a service is told that there is none ({@link #is}).
 */
final class NativeServices {
    private static final String TAG = "AndrunaPackages";

    private NativeServices() {
    }

    /** Sets FLAG_NATIVE_SERVICE of {@code p}'s services. */
    static void mark(PackageParser.Package p) {
        // Android ignores the attribute of a service that is not isolated;
        // few packages have one that is, so few manifests are read again.
        if (p.services.stream().noneMatch(s -> Packages.isolated(s.info))) {
            return;
        }
        Set<String> names;
        try (AssetManager assets = new AssetManager.Builder()
                .addApkAssets(ApkAssets.loadFromPath(p.baseCodePath)).build();
                XmlResourceParser manifest =
                        assets.openXmlResourceParser("AndroidManifest.xml")) {
            names = names(manifest, p.packageName);
        } catch (IOException | XmlPullParserException e) {
            Slog.w(TAG, "cannot read the native services of " + p.packageName, e);
            return;
        }
        for (PackageParser.Service s : p.services) {
            if (Packages.isolated(s.info) && names.contains(s.info.name)) {
                s.info.flags |= ServiceInfo.FLAG_NATIVE_SERVICE;
            }
        }
    }

    private static Set<String> names(XmlResourceParser manifest, String packageName)
            throws IOException, XmlPullParserException {
        Set<String> names = new HashSet<>();
        int type;
        while ((type = manifest.next()) != XmlPullParser.END_DOCUMENT) {
            if (type != XmlPullParser.START_TAG || !"service".equals(manifest.getName())) {
                continue;
            }
            String name = null;
            boolean isNative = false;
            for (int i = 0; i < manifest.getAttributeCount(); i++) {
                int attribute = manifest.getAttributeNameResource(i);
                if (attribute == android.R.attr.name) {
                    name = manifest.getAttributeValue(i);
                } else if (attribute == android.R.attr.nativeService) {
                    isNative = manifest.getAttributeBooleanValue(i, false);
                }
            }
            if (isNative && name != null) {
                names.add(name.startsWith(".") ? packageName + name
                        : name.indexOf('.') < 0 ? packageName + "." + name : name);
            }
        }
        return names;
    }

    static boolean is(ServiceInfo info) {
        return info != null && (info.flags & ServiceInfo.FLAG_NATIVE_SERVICE) != 0;
    }
}
