package org.andruna.server;

import android.os.Bundle;
import android.os.Parcel;
import android.os.RemoteException;
import android.view.textservice.SpellCheckerInfo;
import android.view.textservice.SpellCheckerSubtype;

import com.android.internal.textservice.ISpellCheckerSessionListener;
import com.android.internal.textservice.ITextServicesManager;
import com.android.internal.textservice.ITextServicesSessionListener;

import org.andruna.server.gen.UnsupportedITextServicesManager;

/**
 * {@code textservices} (ADR 0139): Android's spell checker service on a
 * device without a spell checker. Spell checking is off, there is no
 * current and no enabled spell checker, so
 * {@code TextServicesManager.newSpellCheckerSession} answers null, which
 * Android documents for this case, and text fields check nothing.
 */
public final class TextServicesService extends UnsupportedITextServicesManager {
    public static final String NAME = "textservices";

    private final Coverage mCoverage;

    public TextServicesService() {
        mCoverage = new Coverage(NAME, getClass(), ITextServicesManager.Stub.class);
    }

    @Override
    public boolean onTransact(int code, Parcel data, Parcel reply, int flags)
            throws RemoteException {
        if (mCoverage.unsupported(code)) {
            return false;
        }
        return super.onTransact(code, data, reply, flags);
    }

    @Override
    public boolean isSpellCheckerEnabled(int userId) {
        return false;
    }

    @Override
    public SpellCheckerInfo getCurrentSpellChecker(int userId, String locale) {
        return null;
    }

    @Override
    public SpellCheckerSubtype getCurrentSpellCheckerSubtype(int userId,
            boolean allowImplicitlySelectedSubtype) {
        return null;
    }

    /** Null without one, as Android answers. */
    @Override
    public SpellCheckerInfo[] getEnabledSpellCheckers(int userId) {
        return null;
    }

    /** Android ignores an id it does not know; every id is one. */
    @Override
    public void getSpellCheckerService(int userId, String sciId, String locale,
            ITextServicesSessionListener tsListener, ISpellCheckerSessionListener scListener,
            Bundle bundle, int supportedAttributes) {
    }

    @Override
    public void finishSpellCheckerService(int userId, ISpellCheckerSessionListener listener) {
    }
}
