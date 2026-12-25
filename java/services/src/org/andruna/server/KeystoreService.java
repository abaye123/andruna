package org.andruna.server;

import android.hardware.security.keymint.KeyParameter;
import android.hardware.security.keymint.KeyParameterValue;
import android.hardware.security.keymint.SecurityLevel;
import android.os.Binder;
import android.os.Parcel;
import android.os.RemoteException;
import android.os.ServiceSpecificException;
import android.system.keystore2.Authorization;
import android.system.keystore2.CreateOperationResponse;
import android.system.keystore2.Domain;
import android.system.keystore2.IKeystoreOperation;
import android.system.keystore2.IKeystoreSecurityLevel;
import android.system.keystore2.IKeystoreService;
import android.system.keystore2.KeyDescriptor;
import android.system.keystore2.KeyEntryResponse;
import android.system.keystore2.KeyMetadata;
import android.system.keystore2.KeyParameters;
import android.system.keystore2.OperationChallenge;
import android.system.keystore2.ResponseCode;
import android.util.Slog;

import org.andruna.server.gen.UnsupportedIKeystoreOperation;
import org.andruna.server.gen.UnsupportedIKeystoreSecurityLevel;
import org.andruna.server.gen.UnsupportedIKeystoreService;

import java.io.IOException;
import java.util.ArrayList;
import java.util.List;
import java.util.Map;

/**
 * {@code android.system.keystore2.IKeystoreService/default}: the Android
 * Keystore for apps (ADR 0091). Every call is forwarded on the broker
 * channel as a keystore call ({@link KeystoreWire}) naming the calling
 * app (its uid and package); sysd's andruna-keystore holds the keys (the
 * TPM, or the software provider) in that app's namespace, so one app never
 * sees another's keys. The framework's {@code KeyStore2} and the
 * AndroidKeyStore provider use it unchanged. docs/plan/phase4/keystore.md
 * maps each AIDL call to its request.
 *
 * <p>One security level object answers TRUSTED_ENVIRONMENT and SOFTWARE
 * (where a key lives is its metadata's level); STRONGBOX is unavailable.
 * Grants between apps, wrapped-key import and ephemeral storage keys answer
 * as unsupported.
 */
public final class KeystoreService extends UnsupportedIKeystoreService {
    public static final String NAME = "android.system.keystore2.IKeystoreService/default";
    private static final String TAG = "AndrunaKeystore";
    /** How long a keystore call may wait for sysd (the TPM can be slow). */
    private static final long CALL_TIMEOUT_MS = 30_000;
    /** KeyMint's UNIMPLEMENTED and HARDWARE_TYPE_UNAVAILABLE. */
    private static final int UNIMPLEMENTED = -100;
    private static final int HARDWARE_TYPE_UNAVAILABLE = -68;

    private final Control mControl;
    private final OpenOperations<BrokerCodec.Caller> mOpen = new OpenOperations<>();
    private final Coverage mCoverage;
    private final Level mLevel = new Level();

    public KeystoreService(Control control) {
        mControl = control;
        mCoverage = new Coverage("keystore2", getClass(), IKeystoreService.Stub.class);
    }

    public Coverage coverage() {
        return mCoverage;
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
    public int getInterfaceVersion() {
        return IKeystoreService.VERSION;
    }

    @Override
    public String getInterfaceHash() {
        return IKeystoreService.HASH;
    }

    // --- the call to sysd -----------------------------------------------------

    /** The calling app: its uid and the package the package manager has for it. */
    private BrokerCodec.Caller caller() {
        try {
            return Broker.caller(mControl, null);
        } catch (SecurityException e) {
            throw new ServiceSpecificException(ResponseCode.PERMISSION_DENIED, e.getMessage());
        }
    }

    /** Ends the operations that an app's process left unfinished. */
    void processDied(int pid) {
        Map<Long, BrokerCodec.Caller> ops = mOpen.died(pid);
        if (ops.isEmpty()) {
            return;
        }
        // Not on the thread that ends the process: sysd is asked.
        Thread t = new Thread(() -> {
            ops.forEach((op, app) -> {
                KeystoreWire.Request r = request(KeystoreWire.ABORT);
                r.op = op;
                try {
                    ask(r, app);
                } catch (RuntimeException e) {
                    // sysd ended it already, for another one or on an error.
                    Slog.w(TAG, "abort of operation " + op + ": " + e.getMessage());
                }
            });
        }, "andruna-keystore-ended");
        t.setDaemon(true);
        t.start();
    }

    /** Sends {@code r} for the calling app; its answer, or the error thrown. */
    private KeystoreWire.Response ask(KeystoreWire.Request r) {
        return ask(r, caller());
    }

    /** Sends {@code r} for {@code caller}. */
    private KeystoreWire.Response ask(KeystoreWire.Request r, BrokerCodec.Caller caller) {
        Broker b = Broker.get(5_000);
        if (b == null) {
            throw new ServiceSpecificException(ResponseCode.SYSTEM_ERROR,
                    "the keystore is not reachable (no broker channel)");
        }
        BrokerCodec.Message m = BrokerCodec.call(BrokerCodec.KEYSTORE, caller);
        m.data = KeystoreWire.encode(r);
        BrokerCodec.Message reply;
        try {
            reply = b.call(m, CALL_TIMEOUT_MS);
        } catch (IOException e) {
            throw new ServiceSpecificException(ResponseCode.SYSTEM_ERROR,
                    "keystore call failed: " + e.getMessage());
        }
        if (reply == null || reply.kind != BrokerCodec.KEYSTORE_REPLY || reply.data == null) {
            throw new ServiceSpecificException(ResponseCode.SYSTEM_ERROR, "no keystore answer");
        }
        KeystoreWire.Response resp;
        try {
            resp = KeystoreWire.decodeResponse(reply.data);
        } catch (KeystoreWire.DecodeException e) {
            throw new ServiceSpecificException(ResponseCode.SYSTEM_ERROR,
                    "unreadable keystore answer: " + e.getMessage());
        }
        if (resp.kind == KeystoreWire.ERROR) {
            throw new ServiceSpecificException(resp.code, resp.message);
        }
        return resp;
    }

    private static KeystoreWire.Response expect(KeystoreWire.Response r, int kind) {
        if (r.kind != kind) {
            throw new ServiceSpecificException(ResponseCode.SYSTEM_ERROR,
                    "unexpected keystore answer " + r.kind);
        }
        return r;
    }

    // --- conversions ------------------------------------------------------------

    /** The key a descriptor names: Domain.APP with an alias, or Domain.KEY_ID. */
    static KeystoreWire.KeyRef keyRef(KeyDescriptor d) {
        if (d == null) {
            throw new ServiceSpecificException(ResponseCode.INVALID_ARGUMENT, "no key descriptor");
        }
        switch (d.domain) {
            case Domain.APP:
                if (d.alias == null) {
                    throw new ServiceSpecificException(ResponseCode.INVALID_ARGUMENT, "no alias");
                }
                return KeystoreWire.KeyRef.alias(d.alias);
            case Domain.KEY_ID:
                return KeystoreWire.KeyRef.id(d.nspace);
            default:
                // SELINUX namespaces, grants and blobs are not an app's.
                throw new ServiceSpecificException(ResponseCode.PERMISSION_DENIED,
                        "domain " + d.domain + " is not available to apps");
        }
    }

    private static String aliasOf(KeyDescriptor d) {
        if (d == null || d.domain != Domain.APP || d.alias == null) {
            throw new ServiceSpecificException(ResponseCode.INVALID_ARGUMENT,
                    "a new key is named by Domain.APP and an alias");
        }
        return d.alias;
    }

    static List<KeystoreWire.Param> params(KeyParameter[] ps) {
        List<KeystoreWire.Param> out = new ArrayList<>();
        if (ps == null) {
            return out;
        }
        for (KeyParameter p : ps) {
            if (p == null || p.value == null) {
                continue;
            }
            KeyParameterValue v = p.value;
            switch (KeystoreWire.form(p.tag)) {
                case 'i' -> out.add(KeystoreWire.Param.ofInt(p.tag, intOf(v)));
                case 'l' -> out.add(KeystoreWire.Param.ofLong(p.tag,
                        v.getTag() == KeyParameterValue.Tag.dateTime ? v.getDateTime()
                                : v.getLongInteger()));
                case 'b' -> {
                    if (v.getTag() != KeyParameterValue.Tag.boolValue || v.getBoolValue()) {
                        out.add(KeystoreWire.Param.ofBool(p.tag));
                    }
                }
                case 'y' -> out.add(KeystoreWire.Param.ofBytes(p.tag, v.getBlob()));
                default -> throw new ServiceSpecificException(ResponseCode.INVALID_ARGUMENT,
                        "tag " + p.tag + " has no type");
            }
        }
        return out;
    }

    private static int intOf(KeyParameterValue v) {
        return switch (v.getTag()) {
            case KeyParameterValue.Tag.algorithm -> v.getAlgorithm();
            case KeyParameterValue.Tag.blockMode -> v.getBlockMode();
            case KeyParameterValue.Tag.paddingMode -> v.getPaddingMode();
            case KeyParameterValue.Tag.digest -> v.getDigest();
            case KeyParameterValue.Tag.ecCurve -> v.getEcCurve();
            case KeyParameterValue.Tag.origin -> v.getOrigin();
            case KeyParameterValue.Tag.keyPurpose -> v.getKeyPurpose();
            case KeyParameterValue.Tag.hardwareAuthenticatorType -> v.getHardwareAuthenticatorType();
            case KeyParameterValue.Tag.securityLevel -> v.getSecurityLevel();
            case KeyParameterValue.Tag.integer -> v.getInteger();
            default -> throw new ServiceSpecificException(ResponseCode.INVALID_ARGUMENT,
                    "parameter value " + v.getTag() + " is not an integer");
        };
    }

    // Tags whose integer value is an enumeration of its own union field.
    private static final int ALGORITHM = KeystoreWire.ENUM | 2;
    private static final int BLOCK_MODE = KeystoreWire.ENUM_REP | 4;
    private static final int DIGEST = KeystoreWire.ENUM_REP | 5;
    private static final int PADDING = KeystoreWire.ENUM_REP | 6;
    private static final int EC_CURVE = KeystoreWire.ENUM | 10;
    private static final int RSA_OAEP_MGF_DIGEST = KeystoreWire.ENUM_REP | 203;
    private static final int HARDWARE_TYPE = KeystoreWire.ENUM | 304;
    private static final int USER_AUTH_TYPE = KeystoreWire.ENUM | 504;
    private static final int ORIGIN = KeystoreWire.ENUM | 702;
    private static final int PURPOSE = KeystoreWire.ENUM_REP | 1;

    static KeyParameter parameter(KeystoreWire.Param p) {
        KeyParameter k = new KeyParameter();
        k.tag = p.tag;
        k.value = switch (KeystoreWire.form(p.tag)) {
            case 'i' -> switch (p.tag) {
                case ALGORITHM -> KeyParameterValue.algorithm(p.intValue);
                case BLOCK_MODE -> KeyParameterValue.blockMode(p.intValue);
                case DIGEST, RSA_OAEP_MGF_DIGEST -> KeyParameterValue.digest(p.intValue);
                case PADDING -> KeyParameterValue.paddingMode(p.intValue);
                case EC_CURVE -> KeyParameterValue.ecCurve(p.intValue);
                case HARDWARE_TYPE -> KeyParameterValue.securityLevel(p.intValue);
                case USER_AUTH_TYPE -> KeyParameterValue.hardwareAuthenticatorType(p.intValue);
                case ORIGIN -> KeyParameterValue.origin(p.intValue);
                case PURPOSE -> KeyParameterValue.keyPurpose(p.intValue);
                default -> KeyParameterValue.integer(p.intValue);
            };
            case 'l' -> (p.tag & KeystoreWire.TYPE_MASK) == KeystoreWire.DATE
                    ? KeyParameterValue.dateTime(p.longValue)
                    : KeyParameterValue.longInteger(p.longValue);
            case 'b' -> KeyParameterValue.boolValue(true);
            default -> KeyParameterValue.blob(p.bytes);
        };
        return k;
    }

    private KeyMetadata metadata(KeystoreWire.Response r) {
        expect(r, KeystoreWire.METADATA);
        KeyMetadata m = new KeyMetadata();
        KeyDescriptor d = new KeyDescriptor();
        d.domain = Domain.KEY_ID;
        d.nspace = r.id;
        d.alias = r.alias;
        m.key = d;
        m.keySecurityLevel = r.level;
        m.authorizations = new Authorization[r.authorizations.size()];
        for (int i = 0; i < m.authorizations.length; i++) {
            KeystoreWire.Auth a = r.authorizations.get(i);
            Authorization auth = new Authorization();
            auth.securityLevel = a.level;
            auth.keyParameter = parameter(a.param);
            m.authorizations[i] = auth;
        }
        m.certificate = r.cert;
        m.certificateChain = r.chain;
        m.modificationTimeMs = r.modifiedMs;
        return m;
    }

    private static KeystoreWire.Request request(int kind) {
        return new KeystoreWire.Request(kind);
    }

    // --- IKeystoreService -------------------------------------------------------

    @Override
    public IKeystoreSecurityLevel getSecurityLevel(int level) {
        if (level == SecurityLevel.STRONGBOX) {
            throw new ServiceSpecificException(HARDWARE_TYPE_UNAVAILABLE, "no StrongBox");
        }
        if (level != SecurityLevel.TRUSTED_ENVIRONMENT && level != SecurityLevel.SOFTWARE) {
            throw new ServiceSpecificException(HARDWARE_TYPE_UNAVAILABLE,
                    "no security level " + level);
        }
        return mLevel;
    }

    @Override
    public KeyEntryResponse getKeyEntry(KeyDescriptor key) {
        KeystoreWire.Request r = request(KeystoreWire.GET_KEY_ENTRY);
        r.key = keyRef(key);
        KeyEntryResponse out = new KeyEntryResponse();
        out.iSecurityLevel = mLevel;
        out.metadata = metadata(ask(r));
        return out;
    }

    @Override
    public void updateSubcomponent(KeyDescriptor key, byte[] publicCert, byte[] certificateChain) {
        KeystoreWire.Request r = request(KeystoreWire.UPDATE_SUBCOMPONENT);
        r.key = keyRef(key);
        r.cert = publicCert;
        r.chain = certificateChain;
        expect(ask(r), KeystoreWire.DONE);
    }

    @Override
    public KeyDescriptor[] listEntries(int domain, long nspace) {
        return listEntriesBatched(domain, nspace, null);
    }

    @Override
    public KeyDescriptor[] listEntriesBatched(int domain, long nspace, String startingPastAlias) {
        int uid = checkOwnNamespace(domain, nspace);
        KeystoreWire.Request r = request(KeystoreWire.LIST);
        r.startPast = startingPastAlias;
        KeystoreWire.Response resp = expect(ask(r), KeystoreWire.ALIASES);
        KeyDescriptor[] out = new KeyDescriptor[resp.aliases.size()];
        for (int i = 0; i < out.length; i++) {
            KeyDescriptor d = new KeyDescriptor();
            d.domain = Domain.APP;
            d.nspace = uid;
            d.alias = resp.aliases.get(i);
            out[i] = d;
        }
        return out;
    }

    @Override
    public int getNumberOfEntries(int domain, long nspace) {
        checkOwnNamespace(domain, nspace);
        return (int) expect(ask(request(KeystoreWire.COUNT)), KeystoreWire.COUNT_REPLY).count;
    }

    /** An app lists its own namespace only (Domain.APP, its uid or -1). */
    private static int checkOwnNamespace(int domain, long nspace) {
        int uid = Binder.getCallingUid();
        if (domain != Domain.APP || (nspace != -1 && nspace != uid)) {
            throw new ServiceSpecificException(ResponseCode.PERMISSION_DENIED,
                    "only the caller's own namespace can be listed");
        }
        return uid;
    }

    @Override
    public void deleteKey(KeyDescriptor key) {
        KeystoreWire.Request r = request(KeystoreWire.DELETE);
        r.key = keyRef(key);
        expect(ask(r), KeystoreWire.DONE);
    }

    @Override
    public KeyDescriptor grant(KeyDescriptor key, int granteeUid, int accessVector) {
        throw new ServiceSpecificException(ResponseCode.PERMISSION_DENIED,
                "grants between apps are not available");
    }

    @Override
    public void ungrant(KeyDescriptor key, int granteeUid) {
        throw new ServiceSpecificException(ResponseCode.PERMISSION_DENIED,
                "grants between apps are not available");
    }

    @Override
    public byte[] getSupplementaryAttestationInfo(int tag) {
        throw new ServiceSpecificException(ResponseCode.INFO_NOT_AVAILABLE,
                "no supplementary attestation information");
    }

    // --- IKeystoreSecurityLevel -------------------------------------------------

    /** The security level object (TRUSTED_ENVIRONMENT and SOFTWARE). */
    final class Level extends UnsupportedIKeystoreSecurityLevel {
        private final Coverage mLevelCoverage =
                new Coverage("keystore2.level", getClass(), IKeystoreSecurityLevel.Stub.class);

        @Override
        public boolean onTransact(int code, Parcel data, Parcel reply, int flags)
                throws RemoteException {
            if (mLevelCoverage.unsupported(code)) {
                return false;
            }
            return super.onTransact(code, data, reply, flags);
        }

        @Override
        public int getInterfaceVersion() {
            return IKeystoreSecurityLevel.VERSION;
        }

        @Override
        public String getInterfaceHash() {
            return IKeystoreSecurityLevel.HASH;
        }

        @Override
        public CreateOperationResponse createOperation(KeyDescriptor key,
                KeyParameter[] operationParameters, boolean forced) {
            KeystoreWire.Request r = request(KeystoreWire.BEGIN);
            r.key = keyRef(key);
            r.params = params(operationParameters);
            KeystoreWire.Response resp = expect(ask(r), KeystoreWire.STARTED);
            CreateOperationResponse out = new CreateOperationResponse();
            out.iOperation = new Operation(resp.op);
            if (resp.challenge != null) {
                // A key that needs the user's authentication for this use:
                // BiometricPrompt verifies the user for this challenge
                // (ADR 0169).
                OperationChallenge c = new OperationChallenge();
                c.challenge = resp.challenge;
                out.operationChallenge = c;
            }
            if (!resp.params.isEmpty()) {
                KeyParameters ps = new KeyParameters();
                ps.keyParameter = new KeyParameter[resp.params.size()];
                for (int i = 0; i < ps.keyParameter.length; i++) {
                    ps.keyParameter[i] = parameter(resp.params.get(i));
                }
                out.parameters = ps;
            }
            return out;
        }

        @Override
        public KeyMetadata generateKey(KeyDescriptor key, KeyDescriptor attestationKey,
                KeyParameter[] params, int flags, byte[] entropy) {
            KeystoreWire.Request r = request(KeystoreWire.GENERATE);
            r.alias = aliasOf(key);
            r.attestationKey = attestationKey != null;
            r.params = params(params);
            return metadata(ask(r));
        }

        @Override
        public KeyMetadata importKey(KeyDescriptor key, KeyDescriptor attestationKey,
                KeyParameter[] params, int flags, byte[] keyData) {
            KeystoreWire.Request r = request(KeystoreWire.IMPORT);
            r.alias = aliasOf(key);
            r.attestationKey = attestationKey != null;
            r.params = params(params);
            r.data = keyData != null ? keyData : new byte[0];
            return metadata(ask(r));
        }

        @Override
        public KeyMetadata importWrappedKey(KeyDescriptor key, KeyDescriptor wrappingKey,
                byte[] maskingKey, KeyParameter[] params,
                android.system.keystore2.AuthenticatorSpec[] authenticators) {
            throw new ServiceSpecificException(UNIMPLEMENTED, "wrapped-key import");
        }

        @Override
        public android.system.keystore2.EphemeralStorageKeyResponse convertStorageKeyToEphemeral(
                KeyDescriptor storageKey) {
            throw new ServiceSpecificException(UNIMPLEMENTED, "ephemeral storage keys");
        }

        @Override
        public void deleteKey(KeyDescriptor key) {
            KeystoreService.this.deleteKey(key);
        }
    }

    // --- IKeystoreOperation -----------------------------------------------------

    /** One open operation of an app. */
    final class Operation extends UnsupportedIKeystoreOperation {
        private final long mOp;
        private final int mUid = Binder.getCallingUid();
        /** The app that started it: its later calls and the abort when dropped are its. */
        private final BrokerCodec.Caller mCaller = caller();
        private boolean mDone;
        private final Coverage mOpCoverage =
                new Coverage("keystore2.operation", getClass(), IKeystoreOperation.Stub.class);

        Operation(long op) {
            mOp = op;
            mOpen.begun(mCaller.pid, op, mCaller);
        }

        private synchronized void done() {
            mDone = true;
            mOpen.ended(mCaller.pid, mOp);
        }

        @Override
        public boolean onTransact(int code, Parcel data, Parcel reply, int flags)
                throws RemoteException {
            if (mOpCoverage.unsupported(code)) {
                return false;
            }
            // Only the app that started it may use it.
            if (Binder.getCallingUid() != mUid) {
                throw new SecurityException("not this app's operation");
            }
            return super.onTransact(code, data, reply, flags);
        }

        @Override
        public int getInterfaceVersion() {
            return IKeystoreOperation.VERSION;
        }

        @Override
        public String getInterfaceHash() {
            return IKeystoreOperation.HASH;
        }

        private KeystoreWire.Request op(int kind) {
            synchronized (this) {
                if (mDone) {
                    throw new ServiceSpecificException(-28 /* INVALID_OPERATION_HANDLE */,
                            "the operation is finished");
                }
            }
            KeystoreWire.Request r = request(kind);
            r.op = mOp;
            return r;
        }

        @Override
        public void updateAad(byte[] aadInput) {
            KeystoreWire.Request r = op(KeystoreWire.UPDATE_AAD);
            r.data = aadInput != null ? aadInput : new byte[0];
            finishOnError(r);
        }

        @Override
        public byte[] update(byte[] input) {
            KeystoreWire.Request r = op(KeystoreWire.UPDATE);
            r.data = input != null ? input : new byte[0];
            return expect(finishOnError(r), KeystoreWire.DATA).data;
        }

        @Override
        public byte[] finish(byte[] input, byte[] signature) {
            KeystoreWire.Request r = op(KeystoreWire.FINISH);
            r.input = input;
            r.signature = signature;
            done();
            return expect(ask(r, mCaller), KeystoreWire.DATA).data;
        }

        @Override
        public void abort() {
            KeystoreWire.Request r = op(KeystoreWire.ABORT);
            done();
            ask(r, mCaller);
        }

        /** An error ends the operation in sysd, as in KeyMint. */
        private KeystoreWire.Response finishOnError(KeystoreWire.Request r) {
            try {
                return ask(r, mCaller);
            } catch (ServiceSpecificException e) {
                done();
                throw e;
            }
        }

        @Override
        @SuppressWarnings("deprecation")
        protected void finalize() throws Throwable {
            try {
                boolean open;
                synchronized (this) {
                    open = !mDone;
                    done();
                }
                if (open) {
                    // The app dropped it without finishing (its proxy was
                    // collected): free its slot in sysd, as keystore2 does.
                    KeystoreWire.Request r = request(KeystoreWire.ABORT);
                    r.op = mOp;
                    try {
                        ask(r, mCaller);
                    } catch (RuntimeException e) {
                        Slog.w(TAG, "abort of dropped operation " + mOp + ": " + e.getMessage());
                    }
                }
            } finally {
                super.finalize();
            }
        }
    }
}
