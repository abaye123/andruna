package org.andruna.server;

import android.app.IUriGrantsManager;
import android.content.Intent;
import android.content.UriPermission;
import android.content.pm.ParceledListSlice;
import android.net.Uri;
import android.os.Parcel;
import android.os.RemoteException;
import android.util.Slog;

import org.andruna.server.gen.UnsupportedIUriGrantsManager;

import java.io.IOException;
import java.util.ArrayList;
import java.util.List;

/**
 * {@code uri_grants}: the persisted grants. Those of documents an app
 * picked (ADR 0074) are sysd's ({@code DocPersist}, {@code DocPersisted});
 * those of apps' own providers are {@link UriGrants}' (ADR 0196).
 *
 * <p>Implemented: takePersistableUriPermission,
 * releasePersistableUriPermission, getUriPermissions (the caller's own:
 * ContentResolver.getPersistedUriPermissions and
 * getOutgoingPersistedUriPermissions). Other
 * methods: Android's unsupported path.
 */
public final class UriGrantsManagerService extends UnsupportedIUriGrantsManager {
    public static final String NAME = "uri_grants";
    private static final String TAG = "AndrunaUriGrants";

    private final Control mControl;
    private final UriGrants mUriGrants;
    private final Coverage mCoverage;

    public UriGrantsManagerService(Control control, UriGrants uriGrants) {
        mControl = control;
        mUriGrants = uriGrants;
        mCoverage = new Coverage(NAME, getClass(), IUriGrantsManager.Stub.class);
    }

    @Override
    public boolean onTransact(int code, Parcel data, Parcel reply, int flags)
            throws RemoteException {
        if (mCoverage.unsupported(code)) {
            return false;
        }
        return super.onTransact(code, data, reply, flags);
    }

    private static BrokerCodec.Message ask(BrokerCodec.Message call) {
        Broker b = Broker.get(Broker.CALL_TIMEOUT_MS);
        if (b == null) {
            throw new SecurityException("no grant: sysd's broker channel is not connected");
        }
        try {
            return b.call(call, Broker.CALL_TIMEOUT_MS);
        } catch (IOException e) {
            throw new IllegalStateException(e.getMessage(), e);
        }
    }

    private void persist(Uri uri, int modeFlags, String toPackage, boolean take) {
        if (uri == null || !BrokerCodec.DOCUMENTS_AUTHORITY.equals(uri.getAuthority())) {
            if (toPackage != null) {
                // Android: only for holders of FORCE_PERSISTABLE_URI_PERMISSIONS.
                throw new SecurityException("uid " + android.os.Binder.getCallingUid()
                        + " may not persist grants of " + toPackage);
            }
            mUriGrants.persist(android.os.Binder.getCallingUid(), uri, modeFlags, take);
            return;
        }
        BrokerCodec.Message c = BrokerCodec.call(BrokerCodec.DOC_PERSIST,
                Broker.caller(mControl, toPackage));
        c.uri = uri.toString();
        c.flag = take;
        ask(c);
    }

    @Override
    public void takePersistableUriPermission(Uri uri, int modeFlags, String toPackage,
            int userId) {
        persist(uri, modeFlags, toPackage, true);
    }

    @Override
    public void releasePersistableUriPermission(Uri uri, int modeFlags, String toPackage,
            int userId) {
        persist(uri, modeFlags, toPackage, false);
    }

    @Override
    public ParceledListSlice getUriPermissions(String packageName, boolean incoming,
            boolean persistedOnly) {
        BrokerCodec.Caller caller = Broker.caller(mControl, packageName);
        List<UriPermission> out = new ArrayList<>(
                mUriGrants.persisted(caller.packageName, incoming));
        if (!incoming) {
            return new ParceledListSlice<>(out);
        }
        BrokerCodec.Message r = ask(BrokerCodec.call(BrokerCodec.DOC_PERSISTED, caller));
        if (r.grants != null) {
            for (BrokerCodec.Grant g : r.grants) {
                int mode = (g.read ? Intent.FLAG_GRANT_READ_URI_PERMISSION : 0)
                        | (g.write ? Intent.FLAG_GRANT_WRITE_URI_PERMISSION : 0);
                out.add(new UriPermission(Uri.parse(g.uri), mode, g.persistedMs));
            }
        }
        Slog.i(TAG, packageName + ": " + out.size() + " persisted grants");
        return new ParceledListSlice<>(out);
    }
}
