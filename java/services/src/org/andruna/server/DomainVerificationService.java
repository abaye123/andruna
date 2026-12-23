package org.andruna.server;

import android.Manifest;
import android.content.Context;
import android.content.Intent;
import android.content.IntentFilter;
import android.content.pm.PackageManager;
import android.content.pm.PackageParser;
import android.content.pm.verify.domain.DomainOwner;
import android.content.pm.verify.domain.DomainSet;
import android.content.pm.verify.domain.DomainVerificationInfo;
import android.content.pm.verify.domain.DomainVerificationManager;
import android.content.pm.verify.domain.DomainVerificationState;
import android.content.pm.verify.domain.DomainVerificationUserState;
import android.os.Binder;
import android.os.Bundle;
import android.os.ServiceSpecificException;
import android.os.UserHandle;
import android.util.ArrayMap;
import android.util.Patterns;

import org.andruna.server.gen.UnsupportedIDomainVerificationManager;

import java.nio.charset.StandardCharsets;
import java.util.ArrayList;
import java.util.List;
import java.util.Locale;
import java.util.Map;
import java.util.UUID;

/**
 * {@code domain_verification} (ADR 0249): which hosts of an app's web
 * filters the sites confirmed. sysd reads the sites' files when an app is
 * installed or updated and tells the result ({@code package-links},
 * {@link Control#links}); a host it said nothing about is not verified.
 *
 * <p>An app asks about its own state, or about an app it sees, as on
 * Android. Everything that changes a state or lists owners needs a
 * permission only the system holds: the user decides on the app's page.
 */
final class DomainVerificationService extends UnsupportedIDomainVerificationManager {
    static final String NAME = Context.DOMAIN_VERIFICATION_SERVICE;

    private final Control mControl;
    private final Packages mPackages;

    DomainVerificationService(Control control, Packages packages) {
        mControl = control;
        mPackages = packages;
    }

    @Override
    public DomainVerificationUserState getDomainVerificationUserState(String packageName,
            int userId) {
        PackageParser.Package p = packageName != null ? mPackages.get(packageName) : null;
        if (p == null) {
            throw unavailable(packageName);
        }
        DomainRules.Links links = mControl.links(packageName);
        Map<String, Integer> hosts = new ArrayMap<>();
        for (String host : webHosts(p)) {
            // The declared host itself, as Android: a wildcard is not one of
            // the hosts below it.
            boolean verified = links != null
                    && links.verified.contains(host.toLowerCase(Locale.ROOT));
            hosts.put(host, verified ? DomainVerificationUserState.DOMAIN_STATE_VERIFIED
                    : DomainVerificationUserState.DOMAIN_STATE_NONE);
        }
        return new DomainVerificationUserState(id(packageName), packageName,
                UserHandle.of(userId), links == null || links.allowed, hosts);
    }

    @Override
    public DomainVerificationInfo getDomainVerificationInfo(String packageName) {
        enforce(Manifest.permission.DUMP, "query domain verification state");
        PackageParser.Package p = packageName != null ? mPackages.get(packageName) : null;
        if (p == null) {
            throw unavailable(packageName);
        }
        DomainRules.Links links = mControl.links(packageName);
        Map<String, Integer> hosts = new ArrayMap<>();
        if (links != null) {
            for (String host : links.verified) {
                hosts.put(host, DomainVerificationState.STATE_SUCCESS);
            }
        }
        return hosts.isEmpty() ? null
                : new DomainVerificationInfo(id(packageName), packageName, hosts);
    }

    @Override
    public List<String> queryValidVerificationPackageNames() {
        enforce(Manifest.permission.DOMAIN_VERIFICATION_AGENT, "verify domains");
        return new ArrayList<>();
    }

    @Override
    public List<DomainOwner> getOwnersForDomain(String domain, int userId,
            boolean includeUnverifiedOwners) {
        enforce(Manifest.permission.UPDATE_DOMAIN_VERIFICATION_USER_SELECTION,
                "query the owners of a domain");
        List<DomainOwner> owners = new ArrayList<>();
        for (String pkg : mControl.packageNames()) {
            if (DomainRules.approved(mControl.links(pkg), domain)) {
                owners.add(new DomainOwner(pkg, false));
            }
        }
        return owners;
    }

    @Override
    public int setDomainVerificationStatus(String domainSetId, DomainSet domains, int state) {
        // sysd is the one verifier; no app is.
        throw new SecurityException("Caller " + Binder.getCallingUid()
                + " is not the approved domain verification agent");
    }

    @Override
    public void setDomainVerificationLinkHandlingAllowed(String packageName, boolean allowed,
            int userId) {
        throw notAllowed();
    }

    @Override
    public int setDomainVerificationUserSelection(String domainSetId, DomainSet domains,
            boolean enabled, int userId) {
        throw notAllowed();
    }

    @Override
    public void setUriRelativeFilterGroups(String packageName, Bundle domainToGroupsBundle) {
        throw notAllowed();
    }

    @Override
    public Bundle getUriRelativeFilterGroups(String packageName, List<String> domains) {
        enforce(Manifest.permission.DOMAIN_VERIFICATION_AGENT, "query filter groups");
        return new Bundle();
    }

    private static SecurityException notAllowed() {
        return new SecurityException("Caller is not allowed to edit user selections");
    }

    private static void enforce(String permission, String what) {
        int uid = Binder.getCallingUid();
        if (Permissions.check(permission, uid) != PackageManager.PERMISSION_GRANTED) {
            throw new SecurityException("Caller " + uid + " is not allowed to " + what);
        }
    }

    /** What the manager turns into a NameNotFoundException. */
    private static ServiceSpecificException unavailable(String packageName) {
        return new ServiceSpecificException(
                DomainVerificationManager.INTERNAL_ERROR_NAME_NOT_FOUND,
                "Package " + packageName + " unavailable");
    }

    private static UUID id(String packageName) {
        return UUID.nameUUIDFromBytes(("andruna-links:" + packageName)
                .getBytes(StandardCharsets.UTF_8));
    }

    /** The hosts of a package's web filters (DomainVerificationCollector.collectAllWebDomains). */
    private static List<String> webHosts(PackageParser.Package p) {
        List<String> hosts = new ArrayList<>();
        for (PackageParser.Activity a : p.activities) {
            for (IntentFilter f : a.intents) {
                if (!f.hasCategory(Intent.CATEGORY_DEFAULT) || !f.handlesWebUris(false)) {
                    continue;
                }
                for (int i = 0; i < f.countDataAuthorities(); i++) {
                    String host = f.getDataAuthority(i).getHost();
                    if (host != null && !hosts.contains(host) && Patterns.DOMAIN_NAME
                            .matcher(host.startsWith("*.") ? host.substring(2) : host)
                            .matches()) {
                        hosts.add(host);
                    }
                }
            }
        }
        return hosts;
    }
}
