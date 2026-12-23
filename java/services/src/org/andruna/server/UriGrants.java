package org.andruna.server;

import android.Manifest;
import android.content.ClipData;
import android.content.ContentProvider;
import android.content.ContentResolver;
import android.content.Intent;
import android.content.UriPermission;
import android.content.pm.PackageManager;
import android.content.pm.PathPermission;
import android.content.pm.ProviderInfo;
import android.net.Uri;
import android.os.ParcelFileDescriptor;
import android.os.PatternMatcher;
import android.os.Process;
import android.util.Slog;

import java.io.File;
import java.util.ArrayList;
import java.util.Collections;
import java.util.List;
import java.util.Map;
import java.util.Set;
import java.util.WeakHashMap;
import java.util.concurrent.ConcurrentHashMap;

/**
 * Who may reach which content address (ADR 0196): the rules of Android's
 * UriGrantsManagerService over {@link UriGrantTable}. An intent's
 * {@code FLAG_GRANT_*} give its data and clip addresses to the activity or
 * service that receives it, Context.grantUriPermission to a package. The
 * one that grants must have the access itself and the provider must allow
 * grants; otherwise Android's SecurityException.
 *
 * <p>The system server's own providers (documents, media, downloads,
 * clipboard) decide per address who has access, as Android's providers with
 * {@code forceUriPermissions}; they are asked ({@link SystemProvider#holds}).
 */
public final class UriGrants {
    private static final String TAG = "AndrunaUriGrants";
    private static final int ACCESS = Intent.FLAG_GRANT_READ_URI_PERMISSION
            | Intent.FLAG_GRANT_WRITE_URI_PERMISSION;
    private static final int ADVANCED = Intent.FLAG_GRANT_PERSISTABLE_URI_PERMISSION
            | Intent.FLAG_GRANT_PREFIX_URI_PERMISSION;

    /** One address to grant, the package of its provider, and whose access it goes through. */
    private static final class Item {
        final String sourcePkg;
        final Uri uri;
        final int granterUid;
        final String granterPkg;
        /** Less when its owner revokes it before it is given. */
        int flags;

        Item(String sourcePkg, Uri uri, int granterUid, String granterPkg, int flags) {
            this.sourcePkg = sourcePkg;
            this.uri = uri;
            this.granterUid = granterUid;
            this.granterPkg = granterPkg;
            this.flags = flags;
        }
    }

    /** The checked grants of an intent, not given yet (NeededUriGrants). */
    static final class Needed {
        private final int mGranterUid;
        private final String mGranterPkg;
        private final String mTargetPkg;
        private final int mTargetUid;
        private final int mFlags;
        private final List<Item> mItems = new ArrayList<>();

        private Needed(int granterUid, String granterPkg, String targetPkg, int targetUid,
                int flags) {
            mGranterUid = granterUid;
            mGranterPkg = granterPkg;
            mTargetPkg = targetPkg;
            mTargetUid = targetUid;
            mFlags = flags;
        }
    }

    private final Control mControl;
    private final Packages mPackages;
    private final UriGrantTable mTable;
    private final Map<String, SystemProvider> mSystem = new ConcurrentHashMap<>();
    /** An app uid no package has: what anybody may reach. */
    private static final int ANYBODY = Process.LAST_APPLICATION_UID;
    /** The addresses on the clipboard and the app that put them there; its grants' owner. */
    private Needed mClip;
    /**
     * What {@link #needed} found and may still be given. On Android it is
     * given at once; here it comes with the launch or the result, and again
     * with a start that is delivered again, and what is revoked until then
     * must not be given. An entry goes with its holder. Also the lock of
     * both.
     */
    private final Set<Needed> mWaiting = Collections.newSetFromMap(new WeakHashMap<>());

    public UriGrants(Control control, Packages packages, File file) {
        mControl = control;
        mPackages = packages;
        mTable = new UriGrantTable(file);
    }

    /** {@code p} answers for its authorities' addresses. */
    void addSystemProvider(SystemProvider p) {
        for (String a : p.authorities()) {
            mSystem.put(a, p);
        }
    }

    /** The system's provider of {@code authority}, or null. */
    SystemProvider systemProvider(String authority) {
        return authority != null ? mSystem.get(authority) : null;
    }

    static UriGrantTable.Address address(Uri uri) {
        return new UriGrantTable.Address(uri.toString(), uri.getAuthority(),
                uri.getPathSegments());
    }

    /** The provider of {@code authority} as the system knows it, or null. */
    ProviderInfo provider(String authority) {
        SystemProvider s = authority != null ? mSystem.get(authority) : null;
        return s != null ? s.holder().info
                : mPackages.resolveProvider(authority, PackageManager.GET_URI_PERMISSION_PATTERNS);
    }

    private static boolean granted(String permission, int uid) {
        return Permissions.check(permission, uid) == PackageManager.PERMISSION_GRANTED;
    }

    /**
     * Whether {@code uid} has the access {@code flags} to {@code uri}
     * without a grant (checkHoldingPermissionsInternal).
     */
    private boolean holds(ProviderInfo pi, Uri uri, int uid, int flags) {
        if (uid < Process.FIRST_APPLICATION_UID) {
            return true;
        }
        SystemProvider s = mSystem.get(uri.getAuthority());
        if (s != null) {
            return s.holds(uri, uid, flags & ACCESS);
        }
        if (pi.applicationInfo.uid == uid) {
            return true;
        }
        if (!pi.exported) {
            return false;
        }
        return met(pi, uri, uid, false, (flags & Intent.FLAG_GRANT_READ_URI_PERMISSION) != 0)
                && met(pi, uri, uid, true, (flags & Intent.FLAG_GRANT_WRITE_URI_PERMISSION) != 0);
    }

    /** One of the two modes of an exported provider; true when it is not {@code asked}. */
    private static boolean met(ProviderInfo pi, Uri uri, int uid, boolean write,
            boolean asked) {
        if (!asked) {
            return true;
        }
        String whole = write ? pi.writePermission : pi.readPermission;
        if (whole != null && granted(whole, uid)) {
            return true;
        }
        // Without a permission of its own the provider is open, except
        // below a path that has one.
        boolean open = whole == null;
        if (pi.pathPermissions != null) {
            for (PathPermission p : pi.pathPermissions) {
                String perm = write ? p.getWritePermission() : p.getReadPermission();
                if (perm == null || !p.match(uri.getPath())) {
                    continue;
                }
                if (granted(perm, uid)) {
                    return true;
                }
                open = false;
            }
        }
        return open;
    }

    private static boolean allowsGrants(ProviderInfo pi, Uri uri) {
        if (pi.uriPermissionPatterns == null || pi.uriPermissionPatterns.length == 0) {
            return pi.grantUriPermissions;
        }
        for (PatternMatcher p : pi.uriPermissionPatterns) {
            if (p != null && p.match(uri.getPath())) {
                return true;
            }
        }
        return false;
    }

    private String packageOf(int uid) {
        List<Control.Pkg> l = mControl.packagesForUid(uid);
        return l.isEmpty() ? null : l.get(0).name;
    }

    /**
     * The grants {@code intent} of {@code callerUid} needs for
     * {@code targetPkg}; null when none. A SecurityException when the
     * caller may not give one of them (checkGrantUriPermissionFromIntent).
     */
    Needed needed(int callerUid, String targetPkg, Intent intent) {
        if (intent == null) {
            return null;
        }
        int flags = intent.getFlags() & (ACCESS | ADVANCED);
        if ((flags & ACCESS) == 0 || callerUid < Process.FIRST_APPLICATION_UID) {
            // The system does not give away its own access, as on Android.
            return null;
        }
        int targetUid = mPackages.uid(targetPkg);
        if (targetUid < 0) {
            return null;
        }
        Needed n = new Needed(callerUid, packageOf(callerUid), targetPkg, targetUid, flags);
        collect(n, intent);
        if (n.mItems.isEmpty()) {
            return null;
        }
        synchronized (mWaiting) {
            mWaiting.add(n);
        }
        return n;
    }

    private void collect(Needed n, Intent intent) {
        add(n, intent.getData());
        collect(n, intent.getClipData());
    }

    private void collect(Needed n, ClipData clip) {
        for (int i = 0; clip != null && i < clip.getItemCount(); i++) {
            ClipData.Item item = clip.getItemAt(i);
            if (item.getUri() != null) {
                add(n, item.getUri());
            } else if (item.getIntent() != null) {
                collect(n, item.getIntent());
            }
        }
    }

    private void add(Needed n, Uri asked) {
        if (asked == null || !ContentResolver.SCHEME_CONTENT.equals(asked.getScheme())) {
            return;
        }
        Uri uri = ContentProvider.getUriWithoutUserId(asked);
        ProviderInfo pi = provider(uri.getAuthority());
        if (pi == null) {
            Slog.w(TAG, "no provider for " + uri.toSafeString() + ": not granted");
            return;
        }
        int flags = n.mFlags;
        if ((flags & ADVANCED) == 0 && holds(pi, uri, n.mTargetUid, flags)) {
            return;
        }
        if (!allowsGrants(pi, uri)) {
            throw new SecurityException("Provider " + pi.packageName + "/" + pi.name
                    + " does not allow granting of Uri permissions (uri " + uri + ")");
        }
        UriGrantTable.Grant from = grantOf(uri, n.mGranterUid, flags);
        if (from == null && !holds(pi, uri, n.mGranterUid, flags)) {
            throw new SecurityException("UID " + n.mGranterUid + " does not have permission to "
                    + uri + (Manifest.permission.MANAGE_DOCUMENTS.equals(pi.readPermission)
                            ? "; you could obtain access using ACTION_OPEN_DOCUMENT or related APIs"
                            : ""));
        }
        // An address passed on is still reached through the access of the
        // app it came from, also when the one that passes it on ends now.
        boolean passedOn = from != null && from.granterPkg != null;
        n.mItems.add(new Item(pi.packageName, uri, passedOn ? from.granterUid : n.mGranterUid,
                passedOn ? from.granterPkg : n.mGranterPkg, flags));
    }

    /**
     * Gives what {@link #needed} found to {@code owner}, an activity or
     * service start in the process {@code pid}; without an owner until it
     * is revoked.
     */
    void give(Needed n, Object owner, int pid) {
        if (n == null) {
            return;
        }
        synchronized (mWaiting) {
            for (Item i : n.mItems) {
                if ((i.flags & ACCESS) == 0) {
                    continue;
                }
                mTable.grant(i.sourcePkg, i.granterUid, i.granterPkg, n.mTargetPkg,
                        n.mTargetUid, address(i.uri), i.flags, owner, pid);
                Slog.i(TAG, n.mTargetPkg + " is granted 0x" + Integer.toHexString(i.flags)
                        + " of " + i.uri.toSafeString()
                        + (owner == null ? "" : " with its component"));
            }
        }
    }

    /**
     * The app {@code uid} puts {@code clip} on the clipboard (null: it is
     * cleared). Who reads it gets its addresses until the next clip; a
     * SecurityException when the app may not give one of them
     * (ClipboardService.checkDataOwner).
     */
    void clipSet(int uid, ClipData clip) {
        Needed n = null;
        if (clip != null && uid >= Process.FIRST_APPLICATION_UID) {
            n = new Needed(uid, packageOf(uid), null, ANYBODY,
                    Intent.FLAG_GRANT_READ_URI_PERMISSION);
            collect(n, clip);
        }
        Needed old;
        synchronized (this) {
            old = mClip;
            mClip = n;
        }
        if (old != null) {
            end(old);
        }
    }

    /** {@code pkg} read {@code clip}: it gets the addresses its source put there. */
    void clipRead(int uid, String pkg, ClipData clip) {
        Needed n;
        synchronized (this) {
            n = mClip;
        }
        if (n == null || clip == null || uid == n.mGranterUid) {
            return;
        }
        List<String> seen = new ArrayList<>();
        for (int i = 0; i < clip.getItemCount(); i++) {
            seen.add(String.valueOf(clip.getItemAt(i).getUri()));
        }
        Needed given = new Needed(n.mGranterUid, n.mGranterPkg, pkg, uid, n.mFlags);
        for (Item i : n.mItems) {
            if (seen.contains(i.uri.toString()) && grantOf(i.uri, uid, n.mFlags) == null) {
                given.mItems.add(i);
            }
        }
        give(given, n, 0);
    }

    /** Who holds the documents of a drop in sysd (crates/andruna-sysd drag). */
    private static final String DROP_HOLDER = "android";

    /**
     * The app {@code pkg} takes the access to documents dropped on it (ADR
     * 0241), for reading, until {@code owner} in the process {@code pid}
     * ends or lets go of them ({@link #endDropped}).
     */
    void giveDropped(String pkg, int uid, List<Uri> uris, Object owner, int pid) {
        for (Uri uri : uris) {
            ProviderInfo pi = provider(uri.getAuthority());
            if (pi == null) {
                continue;
            }
            mTable.grant(pi.packageName, Process.SYSTEM_UID, DROP_HOLDER, pkg, uid,
                    address(uri), Intent.FLAG_GRANT_READ_URI_PERMISSION, owner, pid);
        }
    }

    void endDropped(List<Uri> uris, Object owner) {
        for (Uri uri : uris) {
            mTable.end(owner, address(uri));
        }
    }

    /** The activity or service start {@code owner} ended. */
    void end(Object owner) {
        mTable.end(owner);
    }

    void processDied(int pid) {
        mTable.processDied(pid);
    }

    /** A package listener: {@code pkg} was removed or its data cleared. */
    Map<String, Integer> forgetPackage(String pkg) {
        int n;
        synchronized (mWaiting) {
            for (Needed w : mWaiting) {
                w.mItems.removeIf(i -> pkg.equals(w.mTargetPkg) || pkg.equals(i.sourcePkg));
            }
            n = mTable.forget(pkg);
        }
        return n > 0 ? Map.of("uri-grants", n) : Map.of();
    }

    /** Context.grantUriPermission. */
    void grant(int callerUid, String targetPkg, Uri uri, int flags) {
        if (targetPkg == null) {
            throw new IllegalArgumentException("null target");
        }
        if ((flags & ~(ACCESS | ADVANCED)) != 0) {
            throw new IllegalArgumentException("Requested flags 0x"
                    + Integer.toHexString(flags) + ", but only 0x"
                    + Integer.toHexString(ACCESS | ADVANCED) + " are allowed");
        }
        give(needed(callerUid, targetPkg, new Intent().setData(uri).setFlags(flags)), null, 0);
    }

    /** Context.revokeUriPermission. */
    void revoke(int callerUid, String targetPkg, Uri uri, int flags) {
        if (uri == null || (flags & ACCESS) == 0) {
            return;
        }
        ProviderInfo pi = provider(uri.getAuthority());
        if (pi == null) {
            Slog.w(TAG, "no provider for " + uri.toSafeString() + ": nothing revoked");
            return;
        }
        boolean holds = holds(pi, uri, callerUid, flags);
        UriGrantTable.Address below = address(uri);
        synchronized (mWaiting) {
            if (holds && targetPkg == null) {
                for (Needed w : mWaiting) {
                    for (Item i : w.mItems) {
                        if (address(i.uri).isUnder(below)) {
                            i.flags &= ~(flags & ACCESS);
                        }
                    }
                }
            }
            mTable.revoke(targetPkg, callerUid, below, flags, holds);
        }
    }

    /**
     * Whether {@code uid} was granted {@code flags} of {@code uri}
     * (Context.checkUriPermission; a provider asks it about a caller its
     * permissions do not let in). The providers of the system server have
     * grants of their own, which count.
     */
    boolean check(Uri uri, int uid, int flags) {
        if (uid < Process.FIRST_APPLICATION_UID) {
            return true;
        }
        if (uri == null || uri.getAuthority() == null) {
            return false;
        }
        SystemProvider s = mSystem.get(uri.getAuthority());
        return (s != null && s.holds(uri, uid, flags & ACCESS))
                || grantOf(uri, uid, flags) != null;
    }

    /** The grant that gives {@code uid} {@code flags} of {@code uri}, or null. */
    UriGrantTable.Grant grantOf(Uri uri, int uid, int flags) {
        return mTable.find(uid, address(uri), flags);
    }

    /**
     * Who sysd is asked as about {@code uri} of a system provider: the
     * caller {@code own}, or the app that granted it this access, which
     * then goes through that app's own.
     */
    BrokerCodec.Caller via(BrokerCodec.Caller own, Uri uri, int flags) {
        UriGrantTable.Grant g = grantOf(uri, own.uid, flags);
        return g != null && g.granterPkg != null && g.granterUid != own.uid
                ? new BrokerCodec.Caller(g.granterUid, g.granterPkg) : own;
    }

    /** The access a file mode ("r", "wt", "rw") needs. */
    static int modeFlags(String mode) {
        int m = ParcelFileDescriptor.parseMode(mode);
        boolean write = (m & ParcelFileDescriptor.MODE_WRITE_ONLY) != 0;
        boolean read = (m & ParcelFileDescriptor.MODE_READ_ONLY) != 0;
        return (read ? Intent.FLAG_GRANT_READ_URI_PERMISSION : 0)
                | (write ? Intent.FLAG_GRANT_WRITE_URI_PERMISSION : 0);
    }

    /** {@link #check}, or the provider's permissions (checkContentUriPermissionFull). */
    boolean checkFull(Uri uri, int uid, int flags) {
        if (uri == null || !ContentResolver.SCHEME_CONTENT.equals(uri.getScheme())
                || (flags & ACCESS) == 0) {
            throw new IllegalArgumentException("The URI must be a content URI and the mode flags"
                    + " must be at least read and/or write: " + uri);
        }
        ProviderInfo pi = provider(uri.getAuthority());
        return pi != null && (holds(pi, uri, uid, flags) || check(uri, uid, flags));
    }

    /**
     * Whether {@code uid} may give {@code uri} for reading to something
     * without any access of its own (Windows' share sheet, ADR 0229), as
     * the start of an app with it would decide: the app can read it, and
     * its provider gives grants or lets everyone read.
     */
    boolean mayShare(Uri uri, int uid) {
        if (!checkFull(uri, uid, Intent.FLAG_GRANT_READ_URI_PERMISSION)) {
            return false;
        }
        ProviderInfo pi = provider(uri.getAuthority());
        if (pi == null) {
            return false;
        }
        if (allowsGrants(pi, uri)) {
            return true;
        }
        if (!pi.exported || pi.readPermission != null) {
            return false;
        }
        for (PathPermission p : pi.pathPermissions != null ? pi.pathPermissions
                : new PathPermission[0]) {
            if (p.getReadPermission() != null && p.match(uri.getPath())) {
                return false;
            }
        }
        return true;
    }

    /**
     * Whether {@code uid} may have something without any access of its own
     * write {@code uri} (the camera window, ADR 0240): {@link #mayShare}
     * for writing.
     */
    boolean mayWrite(Uri uri, int uid) {
        if (!checkFull(uri, uid, Intent.FLAG_GRANT_WRITE_URI_PERMISSION)) {
            return false;
        }
        ProviderInfo pi = provider(uri.getAuthority());
        if (pi == null) {
            return false;
        }
        if (allowsGrants(pi, uri)) {
            return true;
        }
        // Another app's provider may look at who calls: the system server,
        // which it lets in, writes there only by a grant.
        if (pi.applicationInfo.uid != uid || !pi.exported || pi.writePermission != null) {
            return false;
        }
        for (PathPermission p : pi.pathPermissions != null ? pi.pathPermissions
                : new PathPermission[0]) {
            if (p.getWritePermission() != null && p.match(uri.getPath())) {
                return false;
            }
        }
        return true;
    }

    /**
     * Why {@code uid} may not open the provider {@code pi} at all, or null
     * (checkContentProviderPermission): it needs the provider to be
     * exported and one of its permissions, or a grant of any of its
     * addresses. The provider checks each call itself.
     */
    String denial(ProviderInfo pi, int uid, int pid, String appName) {
        if (uid < Process.FIRST_APPLICATION_UID || pi.applicationInfo.uid == uid) {
            return null;
        }
        if (pi.exported) {
            if (pi.readPermission == null || pi.writePermission == null
                    || granted(pi.readPermission, uid) || granted(pi.writePermission, uid)) {
                return null;
            }
            if (pi.pathPermissions != null) {
                for (PathPermission p : pi.pathPermissions) {
                    if ((p.getReadPermission() != null && granted(p.getReadPermission(), uid))
                            || (p.getWritePermission() != null
                                    && granted(p.getWritePermission(), uid))) {
                        return null;
                    }
                }
            }
        }
        if (mTable.holdsAny(uid, List.of(pi.authority.split(";")))) {
            return null;
        }
        return "Permission Denial: opening provider " + pi.name + " from " + appName + " (pid="
                + pid + ", uid=" + uid + ")" + (!pi.exported
                        ? " that is not exported from UID " + pi.applicationInfo.uid
                        : " requires " + pi.readPermission + " or " + pi.writePermission);
    }

    /** Takes or releases a persistable grant of an app's provider. */
    void persist(int uid, Uri uri, int flags, boolean take) {
        if ((flags & ~ACCESS) != 0) {
            throw new IllegalArgumentException("Requested flags 0x"
                    + Integer.toHexString(flags) + ", but only 0x3 are allowed");
        }
        boolean found = uri != null
                && mTable.persist(uid, address(uri), flags, take, System.currentTimeMillis());
        if (!found) {
            throw new SecurityException("No persistable permission grants found for UID " + uid
                    + " and Uri " + (uri != null ? uri.toSafeString() : null));
        }
    }

    /** The persisted grants of apps' providers to ({@code incoming}) or of {@code pkg}. */
    List<UriPermission> persisted(String pkg, boolean incoming) {
        List<UriPermission> out = new ArrayList<>();
        for (UriGrantTable.Grant g : mTable.persisted(pkg, incoming)) {
            out.add(new UriPermission(Uri.parse(g.address.uri), g.persisted(), g.persistedMs()));
        }
        return out;
    }
}
