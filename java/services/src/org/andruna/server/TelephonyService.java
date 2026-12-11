package org.andruna.server;

import android.os.Parcel;
import android.os.RemoteException;
import android.telephony.CellIdentity;
import android.telephony.CellIdentityGsm;
import android.telephony.TelephonyManager;

import com.android.internal.telephony.ITelephony;

import org.andruna.server.gen.UnsupportedITelephony;

/**
 * {@code phone} (ADR 0139): a device without telephony. TelephonyManager
 * exists on every device; what it reports comes from this service and the
 * declared features: no {@code android.hardware.telephony*} feature is
 * declared (so the phone type is NONE and the device is neither voice,
 * SMS nor data capable), the SIM is absent, the call state idle, there is
 * no network country and mobile data is off.
 *
 * <p>Implemented: getSimStateForSlotIndex, getNetworkCountryIsoForPhone,
 * isDataEnabled, getCallState, getCallStateForSubscription, getCellLocation. Other methods:
 * Android's unsupported path, which answers 0, false or null.
 */
public final class TelephonyService extends UnsupportedITelephony {
    public static final String NAME = "phone";

    private final Coverage mCoverage;

    public TelephonyService() {
        mCoverage = new Coverage(NAME, getClass(), ITelephony.Stub.class);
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
    public int getSimStateForSlotIndex(int slotIndex) {
        return TelephonyManager.SIM_STATE_ABSENT;
    }

    @Override
    public String getNetworkCountryIsoForPhone(int phoneId) {
        return "";
    }

    @Override
    public boolean isDataEnabled(int subId) {
        return false;
    }

    /**
     * An identity without a cell, for which TelephonyManager.getCellLocation
     * answers null, as without a network; it does not look for null itself.
     */
    @Override
    public CellIdentity getCellLocation(String callingPkg, String callingFeatureId) {
        return new CellIdentityGsm();
    }

    @Override
    public int getCallState() {
        return TelephonyManager.CALL_STATE_IDLE;
    }

    @Override
    public int getCallStateForSubscription(int subId, String callingPackage,
            String featureId) {
        return TelephonyManager.CALL_STATE_IDLE;
    }
}
