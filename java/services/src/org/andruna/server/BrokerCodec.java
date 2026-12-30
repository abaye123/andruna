package org.andruna.server;

import java.io.ByteArrayOutputStream;
import java.nio.charset.CharacterCodingException;
import java.nio.charset.CodingErrorAction;
import java.nio.charset.StandardCharsets;
import java.util.ArrayList;
import java.util.Arrays;
import java.util.List;
import java.util.Objects;

/**
 * The broker channel's messages (crates/andruna-ipc/src/broker.rs, ADR
 * 0073, ADR 0074), written and read as sysd does. Plain Java with no
 * framework types, so the host tests check it against the Rust golden file
 * (crates/andruna-ipc/tests/golden/v1-broker.txt).
 *
 * <p>A part (one pipe message): {@code u16 version, u16 kind, u32 seq,
 * u8 more, body}. Integers are little-endian; strings are a {@code u32}
 * byte length and UTF-8; lists a {@code u32} count and the items; options
 * a {@code u8} flag and the value.
 */
public final class BrokerCodec {
    public static final int VERSION = 3;
    public static final int PART_HEADER = 9;
    public static final int PART_BODY = 60 * 1024;
    public static final int MAX_MESSAGE = 64 * 1024 * 1024;

    public static final String DOCUMENTS_AUTHORITY = "org.andruna.documents";
    public static final String CLIPBOARD_AUTHORITY = "org.andruna.clipboard";
    public static final String MIME_DIR = "vnd.android.document/directory";

    // Kinds.
    public static final int CLIP_SET = 0x0301;
    public static final int CLIP_GET = 0x0302;
    public static final int CLIP_DESCRIPTION = 0x0303;
    public static final int CLIP_HAS = 0x0304;
    public static final int CLIP_CLEAR = 0x0305;
    public static final int CLIP_WATCH = 0x0306;
    public static final int CLIP_OPEN = 0x0307;
    public static final int DOC_PICK = 0x0310;
    public static final int DOC_OPEN = 0x0311;
    public static final int DOC_QUERY = 0x0312;
    public static final int DOC_CHILDREN = 0x0313;
    public static final int DOC_CREATE = 0x0314;
    public static final int DOC_DELETE = 0x0315;
    public static final int DOC_PERSIST = 0x0316;
    public static final int DOC_PERSISTED = 0x0317;
    /**
     * A media store item's file in the caller's shared storage (ADR 0128):
     * {@code uri} carries the path relative to it, {@code mode} the mode.
     */
    public static final int MEDIA_OPEN = 0x0318;
    /** Deletes a media store item's file ({@code uri}: the relative path). */
    public static final int MEDIA_DELETE = 0x0319;
    /**
     * {@code StorageManager.mkdirs}: an app directory in the caller's shared
     * storage ({@code uri}: the relative path).
     */
    public static final int STORAGE_MKDIRS = 0x031A;
    /** A keystore request (andruna-keystore's wire format) for the caller (ADR 0091). */
    public static final int KEYSTORE = 0x0320;
    /** {@code requestPermissions}: the permissions to ask the user for (ADR 0134). */
    public static final int PERM_REQUEST = 0x0330;
    /**
     * Which of {@link Message#targets} takes an intent (ADR 0187): the title
     * in {@link Message#name}, what "Always" is about in {@link Message#mode}
     * (empty: not offered); CHOSEN.
     */
    public static final int CHOOSE = 0x0331;
    /** The {@code location} service (ADR 0136). */
    public static final int LOCATION = 0x0350;
    /** Drags from Windows (ADR 0241): sysd's notice, and what a view under one takes. */
    public static final int DRAG = 0x0351;
    public static final int DRAG_ACCEPT = 0x0352;
    /**
     * The caller drags something of its own (ADR 0274): {@link Message#drag} its number,
     * at least {@link #OWN_DRAG}, {@link Message#device} and {@link Message#pointer} the
     * pointer that drags, {@link Message#shadow} the surface shown at it (0: none) with
     * its pixel {@link Message#x}, {@link Message#y} there, {@link Message#perMille} its
     * opacity. DRAG_STARTED.
     */
    public static final int DRAG_START = 0x0355;
    /** That drag is over. DONE. */
    public static final int DRAG_FINISH = 0x0356;
    /** {@link Message#flag}: it started, at {@link Message#x}, {@link Message#y}. */
    public static final int DRAG_STARTED = 0x03A5;
    public static final long OWN_DRAG = 1L << 62;
    /** The steps of {@link #DRAG}, in {@code action}. */
    public static final int DRAG_ENTER = 0;
    public static final int DRAG_MOVE = 1;
    public static final int DRAG_LEAVE = 2;
    public static final int DRAG_DROP = 3;
    public static final int DRAG_END = 4;
    /** A Bluetooth request (andruna-bluetooth's wire format) for the caller (ADR 0135). */
    public static final int BLUETOOTH = 0x0340;
    /** A sensor request (andruna-sensors' wire format) for the caller (ADR 0167). */
    public static final int SENSOR = 0x0378;
    /** A request of the NSD service (ADR 0212): caller, NsdWire bytes. */
    public static final int NSD = 0x037E;
    /** A request of the NFC service (ADR 0230): caller, NfcWire bytes. */
    public static final int NFC = 0x0341;
    /** A request of the Wi-Fi services (ADR 0267): caller, WifiWire bytes. */
    public static final int WIFI = 0x0342;
    /** A request of the text to speech service (ADR 0239): caller, SpeechWire bytes. */
    public static final int SPEECH = 0x0343;
    /** AccessibilityWire update bytes for an app's windows; it has no reply (ADR 0269). */
    public static final int ACCESSIBILITY_UPDATE = 0x0344;
    /**
     * An intent's URI for Windows' handler of its scheme (ADR 0160):
     * {@code uri}, and {@code flag} to open it (else only asked whether
     * Windows has a handler).
     */
    public static final int URI_HANDOFF = 0x0360;
    public static final int DONE = 0x0381;
    public static final int CLIP = 0x0382;
    public static final int HAS = 0x0384;
    public static final int HANDLE = 0x0385;
    public static final int DOCS = 0x0386;
    public static final int GRANTS = 0x0387;
    /** The keystore's response bytes. */
    public static final int KEYSTORE_REPLY = 0x0388;
    /** Whether each requested permission is granted. */
    public static final int PERM_RESULTS = 0x0389;
    /** The chosen target in {@link Message#index}, -1 when the dialog was closed. */
    public static final int CHOSEN = 0x0395;
    public static final int LOCATION_REPLY = 0x038B;
    /** The Bluetooth response bytes. */
    public static final int BLUETOOTH_REPLY = 0x038A;
    /** Windows' handler of a URI_HANDOFF's scheme: its name in {@link Message#name}. */
    public static final int URI_HANDLER = 0x038C;
    /** The sensor response bytes. */
    public static final int SENSOR_REPLY = 0x038F;
    /** The answer to {@link #NSD}: NsdWire response bytes. */
    public static final int NSD_REPLY = 0x039E;
    /** The answer to {@link #WIFI}: WifiWire response bytes. */
    public static final int WIFI_REPLY = 0x03A6;
    /** The answer to {@link #NFC}: NfcWire response bytes. */
    public static final int NFC_REPLY = 0x0399;
    /** The answer to {@link #SPEECH}: SpeechWire response bytes. */
    public static final int SPEECH_REPLY = 0x03A0;
    /** Whether Windows Hello can verify the user (ADR 0169): HELLO_STATE. */
    public static final int HELLO_STATUS = 0x0370;
    /**
     * Windows Hello's dialog over the caller's task window: {@link Message#request},
     * {@link Message#name} (the message shown), {@link Message#challenge}; HELLO_RESULT.
     */
    public static final int HELLO_VERIFY = 0x0371;
    /** Cancels the caller's verification {@link Message#request}: DONE. */
    public static final int HELLO_CANCEL = 0x0372;
    /** {@link Message#availability}, sensors, enrolled, secureUserId. */
    public static final int HELLO_STATE = 0x038D;
    /** How a verification ended: {@link Message#outcome}. */
    public static final int HELLO_RESULT = 0x038E;
    /**
     * A passkey request of the credential service (ADR 0177): {@link Message#request},
     * {@link Message#flag} (create), {@link Message#name} (the WebAuthn request JSON);
     * PASSKEY_REPLY.
     */
    public static final int PASSKEY = 0x0373;
    /** Cancels the caller's passkey {@link Message#request}: DONE. */
    public static final int PASSKEY_CANCEL = 0x0374;
    /**
     * How a passkey request ended: {@link Message#errorMessage} (empty on success, else the
     * error's name), {@link Message#name} (the WebAuthn response JSON).
     */
    public static final int PASSKEY_REPLY = 0x0393;
    /**
     * An account manager request for the caller (ADR 0181): {@link Message#data}
     * is an andruna_ipc::account request; ACCOUNT_REPLY.
     */
    public static final int ACCOUNT = 0x037A;
    /** An andruna_ipc::account response in {@link Message#data}. */
    public static final int ACCOUNT_REPLY = 0x0394;
    /** The accounts sysd keeps changed without a call (the user signed out). */
    public static final int ACCOUNTS_CHANGED = 0x03C4;
    /**
     * A saved password request for the caller (ADR 0208): {@link Message#data}
     * is an andruna_ipc::passwords request; PASSWORDS_REPLY.
     */
    public static final int PASSWORDS = 0x037B;
    /** An andruna_ipc::passwords response in {@link Message#data}. */
    public static final int PASSWORDS_REPLY = 0x0396;
    /** The user switched saved passwords on or off. */
    public static final int PASSWORDS_CHANGED = 0x03C5;
    /**
     * A read of Windows' contacts for the caller (ADR 0231): {@link Message#data}
     * is an andruna_ipc::contacts request; CONTACTS_REPLY.
     */
    public static final int CONTACTS = 0x037F;
    /** An andruna_ipc::contacts response in {@link Message#data}. */
    public static final int CONTACTS_REPLY = 0x039F;
    /**
     * A request about the shared storage of all apps (ADR 0255, ADR 0256):
     * {@link Message#data} is an andruna_ipc::media request; MEDIA_REPLY.
     */
    public static final int MEDIA = 0x031B;
    /** An andruna_ipc::media response in {@link Message#data}. */
    public static final int MEDIA_REPLY = 0x03A3;
    /** Files in the apps' folders came, went or changed. */
    public static final int MEDIA_CHANGED = 0x03C7;
    /** AccessibilityWire request bytes of the process {@code name} {@code request} (ADR 0269). */
    public static final int ACCESSIBILITY = 0x03C8;
    /** {@code flag}: a screen reader runs in Windows. */
    public static final int SCREEN_READER = 0x03C9;
    /** Windows' contacts changed, or were turned on or off there. */
    public static final int CONTACTS_CHANGED = 0x03C6;
    /**
     * A file of the caller's install session (ADR 0211): {@link Message#request} the
     * session, {@link Message#name} the file's name; HANDLE, open for writing from
     * {@link Message#offset} (past 0 it only appends there), {@link Message#length}
     * bytes (0: not known).
     */
    public static final int INSTALL_WRITE = 0x0332;
    /**
     * Copies the APK at the guest path {@link Message#path}, a file of the caller's
     * own, into its session {@link Message#request} (an app below API 24): DONE.
     */
    public static final int INSTALL_COPY = 0x0353;
    /**
     * The system server started with the sessions {@link Message#kept}: sysd deletes
     * the files of all others. INSTALL_SESSIONS.
     */
    public static final int INSTALL_SYNC = 0x0354;
    /** The sessions of an INSTALL_SYNC that can go on: {@link Message#sessions}. */
    public static final int INSTALL_SESSIONS = 0x03A4;
    /**
     * Installs what the caller staged in the sessions of {@link Message#parts}, all
     * or nothing, after the user's "Install"; {@link Message#request}: the session
     * committed, {@link Message#flag}: from an install intent. INSTALL_RESULT.
     */
    public static final int INSTALL_COMMIT = 0x0333;
    /** Deletes what the caller staged in session {@link Message#request}: DONE. */
    public static final int INSTALL_ABANDON = 0x0334;
    /** Uninstalls package {@link Message#name} after the user's "Uninstall": INSTALL_RESULT. */
    public static final int UNINSTALL = 0x0335;
    /**
     * Tells the user that an install by intent failed ("App not installed"):
     * {@link Message#status} PackageInstaller's public STATUS_FAILURE_* code,
     * {@link Message#name} the package or "". DONE once the user closed it.
     */
    public static final int INSTALL_FAILED = 0x0336;
    /**
     * Starts the caller's download (ADR 0220): {@link Message#downloadId},
     * {@link Message#uri} the URL, {@link Message#headers}, {@link Message#area},
     * {@link Message#path} (relative to the area; empty for the cache, which
     * sysd names), {@link Message#title}, {@link Message#visibility},
     * {@link Message#mimeType} (the app's, or ""). DONE once queued.
     */
    public static final int DOWNLOAD_START = 0x0337;
    /** Stops the caller's download {@link Message#downloadId}: DONE. */
    public static final int DOWNLOAD_CANCEL = 0x0338;
    /** Opens a downloaded file ({@link Message#area}, {@link Message#path}, {@link Message#mode}): HANDLE. */
    public static final int DOWNLOAD_OPEN = 0x0339;
    /** Deletes a downloaded file ({@link Message#area}, {@link Message#path}): DONE. */
    public static final int DOWNLOAD_DELETE = 0x033A;
    /**
     * The next file of the caller's share {@link Message#request} (ADR 0229):
     * {@link Message#name} its display name, {@link Message#mimeType}; HANDLE, open
     * for writing.
     */
    public static final int SHARE_WRITE = 0x033B;
    /**
     * Opens Windows' share sheet over the caller's window with the files of share
     * {@link Message#request}, {@link Message#title} (the subject or "") and
     * {@link Message#message} (the text or ""); SHARE_RESULT after the user's choice.
     */
    public static final int SHARE = 0x033C;
    /** Deletes the files of share {@link Message#request}: DONE. */
    public static final int SHARE_ABANDON = 0x033D;
    /**
     * Has the user take a picture for the caller (ADR 0240): HANDLE of a
     * JPEG, open for reading, or DONE when none was taken.
     */
    public static final int TAKE_PICTURE = 0x033E;
    /**
     * Windows' print dialog over the caller's window (ADR 0242): {@link Message#request}
     * the job, {@link Message#title}, {@link Message#width} and {@link Message#height} the
     * paper asked for in mils (0: none), {@link Message#flag} no color. PRINT_SETUP, or
     * DONE when the user closed it.
     */
    public static final int PRINT_OPEN = 0x0361;
    /** The next page of job {@link Message#request}: HANDLE to write its pixels to. */
    public static final int PRINT_PAGE = 0x0362;
    /** Prints the page written last: PRINT_DRAWN. */
    public static final int PRINT_DRAW = 0x0363;
    /** Ends the job: {@link Message#outcome} one of {@code PRINT_*} below. DONE. */
    public static final int PRINT_END = 0x0364;
    /** {@link Message#print}: what the user chose. */
    public static final int PRINT_SETUP = 0x03A1;
    /** {@link Message#flag}: drawn; false when the user gave up a question of the printer's. */
    public static final int PRINT_DRAWN = 0x03A2;
    public static final int PRINT_FINISHED = 0;
    public static final int PRINT_CANCELED = 1;
    public static final int PRINT_FAILED = 2;
    /**
     * How a share ended: {@link Message#flag} shared (false: closed),
     * {@link Message#name} the target's name or "".
     */
    public static final int SHARE_RESULT = 0x0398;
    /**
     * A download changed (ADR 0220): {@link Message#downloadId}, {@link Message#name}
     * the app, {@link Message#status} (Downloads.Impl's), {@link Message#bytes},
     * {@link Message#total} (-1 unknown), {@link Message#path}, {@link Message#mimeType}.
     */
    public static final int DOWNLOAD_EVENT = 0x03CF;
    /** {@link Message#area}: the caller's shared storage. */
    public static final int AREA_SHARED = 0;
    /** {@link Message#area}: the download provider's own cache. */
    public static final int AREA_CACHE = 1;
    /**
     * How an install or uninstall ended: {@link Message#status} (Android's legacy
     * INSTALL_ or DELETE_ code), {@link Message#name} the package,
     * {@link Message#message}, {@link Message#installed} the packages installed.
     */
    public static final int INSTALL_RESULT = 0x0397;

    /** Windows Hello availability and outcome codes (andruna_ipc::broker::hello). */
    public static final int HELLO_AVAILABLE = 0;
    public static final int HELLO_DEVICE_NOT_PRESENT = 1;
    public static final int HELLO_NOT_CONFIGURED = 2;
    public static final int HELLO_DISABLED_BY_POLICY = 3;
    public static final int HELLO_DEVICE_BUSY = 4;
    public static final int HELLO_UNKNOWN = 5;
    public static final int HELLO_VERIFIED = 0;
    public static final int HELLO_RETRIES_EXHAUSTED = 5;
    public static final int HELLO_CANCELED = 6;
    public static final int HELLO_NO_WINDOW = 7;
    public static final int HELLO_BUSY = 8;
    public static final int HELLO_FAILED = 9;
    /** Biometric factor bits of HELLO_STATE's sensors and enrolled. */
    public static final int HELLO_FINGERPRINT = 1;
    public static final int HELLO_FACE = 2;
    public static final int HELLO_IRIS = 4;
    public static final int ERROR = 0x03FF;
    public static final int CLIP_CHANGED = 0x03C0;
    /** A Bluetooth event (advertisement, connection, value, adapter state). */
    public static final int BLUETOOTH_EVENT = 0x03C1;
    /** A browse's finding (ADR 0212): NsdWire event bytes. */
    public static final int NSD_EVENT = 0x03CE;
    /** What became of a join, a scan or the adapter (ADR 0267): WifiWire event bytes. */
    public static final int WIFI_EVENT = 0x03D1;
    /** A card or a reader came or went (ADR 0230): NfcWire event bytes. */
    public static final int NFC_EVENT = 0x03D0;
    /**
     * The location sysd serves a package changed without a new position:
     * the user chose or cleared one by hand ({@link Message#name}, empty for
     * every app; ADR 0153).
     */
    public static final int LOCATION_CHANGED = 0x03C2;

    // Picker actions.
    /** {@code LOCATION} modes: the state only, the last position, a current
     * one; the app gets the location through another app (its indicator). */
    public static final int LOC_STATUS = 0;
    public static final int LOC_LAST = 1;
    public static final int LOC_CURRENT = 2;
    public static final int LOC_SERVED = 3;

    /** Where a position came from ({@link Fix#source}). */
    public static final int SRC_UNKNOWN = 0;
    public static final int SRC_SATELLITE = 1;
    public static final int SRC_WIFI = 2;
    public static final int SRC_CELLULAR = 3;
    public static final int SRC_IP_ADDRESS = 4;
    public static final int SRC_MANUAL = 5;
    public static final int SRC_DEFAULT = 6;

    public static final int PICK_OPEN = 1;
    public static final int PICK_CREATE = 2;
    public static final int PICK_OPEN_TREE = 3;
    /** Pictures and videos, to read only. */
    public static final int PICK_MEDIA = 4;

    // Error codes and the exception the services throw for each.
    public static final int E_DENIED = 1;
    public static final int E_NOT_FOUND = 2;
    public static final int E_INVALID = 3;
    public static final int E_NO_DIALOG_HOST = 4;
    public static final int E_IO = 5;
    public static final int E_UNSUPPORTED = 6;
    /** The file is being made ready: ask again ({@link WhenReady}). */
    public static final int E_AGAIN = 7;

    private BrokerCodec() {}

    /** A message that cannot be read. */
    public static final class DecodeException extends Exception {
        public DecodeException(String m) {
            super(m);
        }
    }

    /**
     * The app a call is made for. Two are equal when they are the same app,
     * whatever process of it calls: an app may stop in one process what it
     * began in another.
     */
    public static final class Caller {
        public final int uid;
        public final String packageName;
        /**
         * The process that asks, or 0 when it is not known; sysd ends the
         * question it asks the user with it (ADR 0262).
         */
        public final int pid;

        /** An app whose process is not known, or does not ask the user anything. */
        public Caller(int uid, String packageName) {
            this(uid, packageName, 0);
        }

        public Caller(int uid, String packageName, int pid) {
            this.uid = uid;
            this.packageName = packageName;
            this.pid = pid;
        }

        @Override
        public boolean equals(Object o) {
            return o instanceof Caller c && c.uid == uid && c.packageName.equals(packageName);
        }

        @Override
        public int hashCode() {
            return Objects.hash(uid, packageName);
        }
    }

    /** An image in a clip the app sets. */
    public static final class ClipImage {
        public final String mimeType;
        public final byte[] bytes;

        public ClipImage(String mimeType, byte[] bytes) {
            this.mimeType = mimeType;
            this.bytes = bytes;
        }
    }

    /** One {@code ClipData.Item}. */
    public static final class ClipItem {
        public String text;
        public String html;
        public String uri;
        public ClipImage image;
    }

    /** A {@code ClipData} with its description. */
    public static final class Clip {
        public String label = "";
        public List<String> mimeTypes = new ArrayList<>();
        public boolean sensitive;
        public long timestampMs;
        public String source = "";
        public List<ClipItem> items = new ArrayList<>();
    }

    /** One package of an INSTALL_COMMIT: what one session holds. */
    public static final class InstallPart {
        public final int session;
        /** The package the session names, or "". */
        public final String packageName;
        /** MODE_INHERIT_EXISTING. */
        public final boolean inherit;
        /** Installed splits to leave out. */
        public final List<String> remove;

        public InstallPart(int session, String packageName, boolean inherit,
                List<String> remove) {
            this.session = session;
            this.packageName = packageName;
            this.inherit = inherit;
            this.remove = remove;
        }
    }

    /** A session of {@code owner} the system server kept; {@code files}: some were written. */
    public static final class KeptInstall {
        public final Caller owner;
        public final int session;
        public final boolean files;

        public KeptInstall(Caller owner, int session, boolean files) {
            this.owner = owner;
            this.session = session;
            this.files = files;
        }
    }

    /** An activity CHOOSE offers; Windows' handler has no package, but a label. */
    public static final class ChooseTarget {
        public final String packageName;
        public final String activity;
        public final String label;

        public ChooseTarget(String packageName, String activity, String label) {
            this.packageName = packageName;
            this.activity = activity;
            this.label = label;
        }
    }

    /** A document as {@code DocumentsContract.Document} describes it. */
    public static final class Doc {
        public String uri;
        public String documentId;
        public String displayName;
        public String mimeType;
        public long size;
        public long lastModifiedMs;
        public int flags;
    }

    /** A persisted grant. */
    public static final class Grant {
        public String uri;
        public boolean read;
        public boolean write;
        public long persistedMs;
    }

    /** A position from sysd, in the integer units of the wire. */
    public static final class Fix {
        public long latitudeE9;
        public long longitudeE9;
        public long accuracyMm;
        /** Null when absent. */
        public Long altitudeMm;
        public Long verticalAccuracyMm;
        public Long speedMmS;
        public Long bearingMdeg;
        public long timeMs;
        public int source;
        public boolean coarse;
    }

    /**
     * A decoded message: {@link #kind} says which fields are set. Replies
     * and notices are what the system server reads; calls are decoded too
     * so the codec round-trips the golden file.
     */
    /** The printer and paper of a print job; lengths in mils, as the paper lies. */
    public static final class PrintSetup {
        public String printer;
        public int width;
        public int height;
        public int left;
        public int top;
        public int right;
        public int bottom;
        public int dpi;
        public int pixelWidth;
        public int pixelHeight;
        public boolean color;
        /** First and last page of each range chosen, from 0; empty: all. */
        public int[] ranges;
    }

    public static final class Message {
        public int kind;
        public long seq;
        // Calls.
        public Caller caller;
        public Clip clip;
        public boolean flag;
        public String uri;
        public int action;
        public List<String> mimeTypes;
        public String name;
        public String mode;
        public String mimeType;
        // Replies.
        public boolean hasClip;
        public boolean hasText;
        public long handle;
        public long size;
        public List<Doc> docs;
        public List<Grant> grants;
        public int errorCode;
        public String errorMessage;
        // A keystore request or response (KEYSTORE, KEYSTORE_REPLY).
        public byte[] data;
        // PERM_REQUEST and PERM_RESULTS.
        public List<String> permissions;
        public boolean[] results;
        // CHOOSE and CHOSEN.
        public List<ChooseTarget> targets;
        public int index = -1;
        // LOCATION and LOCATION_REPLY.
        public int locationMode;
        public boolean satellite;
        public long maxAgeMs;
        public long timeoutMs;
        public boolean enabled;
        public boolean gnss;
        public boolean manual;
        public Fix fix;
        // HELLO_VERIFY, HELLO_CANCEL, HELLO_STATE, HELLO_RESULT.
        public long request;
        public long challenge;
        public int availability;
        public int sensors;
        public int enrolled;
        public long secureUserId;
        public int outcome;
        // PRINT_OPEN and PRINT_SETUP.
        public int width;
        public int height;
        public PrintSetup print;
        // INSTALL_RESULT.
        public int status;
        public String message;
        public List<String> installed;
        // INSTALL_WRITE, INSTALL_COMMIT, INSTALL_SYNC and INSTALL_SESSIONS.
        public long offset;
        public long length;
        public List<InstallPart> parts;
        public List<KeptInstall> kept;
        public List<Integer> sessions;
        // DOWNLOAD_START, DOWNLOAD_CANCEL, DOWNLOAD_OPEN, DOWNLOAD_DELETE, DOWNLOAD_EVENT.
        public long downloadId;
        public List<String> headers;
        public int area;
        public String path;
        public String title;
        public int visibility;
        public long bytes;
        public long total;
        /** DOWNLOAD_START: the partial file of earlier attempts, empty for none. */
        public String part;
        public String etag;
        /** Attempts that failed since the last one that got data. */
        public int failed;
        /** Seconds a 503 asked to wait, 0 without one. */
        public int retryAfter;
        // DRAG and DRAG_ACCEPT (with name, action and clip), DRAG_START.
        public long drag;
        /** DRAG: the process whose window it is over. */
        public String process;
        /** The number of that process's window (ADR 0270). */
        public int window = 1;
        public int x;
        public int y;
        public int device;
        public int pointer;
        public long shadow;
        public int perMille;
        // Notices.
        public List<Caller> callers;
    }

    // --- writing -------------------------------------------------------------

    /** A body being written. */
    public static final class Writer {
        private final ByteArrayOutputStream mOut = new ByteArrayOutputStream();

        public Writer u8(int v) {
            mOut.write(v & 0xFF);
            return this;
        }

        public Writer u16(int v) {
            return u8(v).u8(v >> 8);
        }

        public Writer u32(long v) {
            return u16((int) (v & 0xFFFF)).u16((int) ((v >> 16) & 0xFFFF));
        }

        public Writer u64(long v) {
            return u32(v & 0xFFFFFFFFL).u32(v >>> 32);
        }

        public Writer bool(boolean v) {
            return u8(v ? 1 : 0);
        }

        public Writer bytes(byte[] b) {
            u32(b.length);
            mOut.write(b, 0, b.length);
            return this;
        }

        public Writer str(String s) {
            return bytes(s.getBytes(StandardCharsets.UTF_8));
        }

        public Writer strs(List<String> v) {
            u32(v.size());
            for (String s : v) {
                str(s);
            }
            return this;
        }

        public Writer optStr(String s) {
            if (s == null) {
                return u8(0);
            }
            return u8(1).str(s);
        }

        public Writer optU32(Long v) {
            return v == null ? u8(0) : u8(1).u32(v);
        }

        public Writer optU64(Long v) {
            return v == null ? u8(0) : u8(1).u64(v);
        }

        public Writer fix(Fix f) {
            u64(f.latitudeE9).u64(f.longitudeE9).u32(f.accuracyMm);
            optU64(f.altitudeMm).optU32(f.verticalAccuracyMm).optU32(f.speedMmS)
                    .optU32(f.bearingMdeg);
            return u64(f.timeMs).u8(f.source).bool(f.coarse);
        }

        public Writer caller(Caller c) {
            return u32(c.uid & 0xFFFFFFFFL).str(c.packageName).u32(c.pid & 0xFFFFFFFFL);
        }

        public Writer clip(Clip c) {
            str(c.label).strs(c.mimeTypes).bool(c.sensitive).u64(c.timestampMs).str(c.source);
            u32(c.items.size());
            for (ClipItem i : c.items) {
                optStr(i.text).optStr(i.html).optStr(i.uri);
                if (i.image == null) {
                    u8(0);
                } else {
                    u8(1).str(i.image.mimeType).bytes(i.image.bytes);
                }
            }
            return this;
        }

        public byte[] toByteArray() {
            return mOut.toByteArray();
        }
    }

    /** The parts of a message of {@code kind} with {@code body}. */
    public static List<byte[]> parts(int kind, long seq, byte[] body) {
        List<byte[]> out = new ArrayList<>();
        int off = 0;
        do {
            int n = Math.min(PART_BODY, body.length - off);
            boolean more = off + n < body.length;
            byte[] p = new byte[PART_HEADER + n];
            p[0] = (byte) VERSION;
            p[1] = 0;
            p[2] = (byte) kind;
            p[3] = (byte) (kind >> 8);
            for (int i = 0; i < 4; i++) {
                p[4 + i] = (byte) (seq >> (8 * i));
            }
            p[8] = (byte) (more ? 1 : 0);
            System.arraycopy(body, off, p, PART_HEADER, n);
            out.add(p);
            off += n;
        } while (off < body.length);
        return out;
    }

    /** The body of a message (the inverse of {@link Assembler}). */
    public static byte[] body(Message m) {
        Writer w = new Writer();
        switch (m.kind) {
            case CLIP_SET -> w.caller(m.caller).clip(m.clip);
            case CLIP_GET, CLIP_DESCRIPTION, CLIP_HAS, CLIP_CLEAR, DOC_PERSISTED ->
                    w.caller(m.caller);
            case CLIP_WATCH -> w.caller(m.caller).bool(m.flag);
            case CLIP_OPEN, DOC_QUERY, DOC_CHILDREN, DOC_DELETE, MEDIA_DELETE, STORAGE_MKDIRS ->
                    w.caller(m.caller).str(m.uri);
            case DOC_PICK -> w.caller(m.caller).u8(m.action).strs(m.mimeTypes).bool(m.flag)
                    .str(m.name).str(m.uri);
            case DOC_OPEN -> w.caller(m.caller).str(m.uri).str(m.mode);
            // The package it is for in `name`.
            case MEDIA_OPEN -> w.caller(m.caller).str(m.uri).str(m.mode).str(m.name);
            case DOC_CREATE -> w.caller(m.caller).str(m.uri).str(m.mimeType).str(m.name);
            case DOC_PERSIST, URI_HANDOFF -> w.caller(m.caller).str(m.uri).bool(m.flag);
            case URI_HANDLER -> w.str(m.name);
            case HELLO_STATUS -> w.caller(m.caller);
            case HELLO_VERIFY -> w.caller(m.caller).u32(m.request).str(m.name).u64(m.challenge);
            case HELLO_CANCEL -> w.caller(m.caller).u32(m.request);
            case HELLO_STATE -> w.u8(m.availability).u8(m.sensors).u8(m.enrolled)
                    .u64(m.secureUserId);
            case HELLO_RESULT -> w.u8(m.outcome);
            case PASSKEY -> w.caller(m.caller).u32(m.request).bool(m.flag).str(m.name);
            case PASSKEY_CANCEL -> w.caller(m.caller).u32(m.request);
            case PASSKEY_REPLY -> w.str(m.errorMessage).str(m.name);
            case KEYSTORE -> w.caller(m.caller).bytes(m.data);
            case KEYSTORE_REPLY, BLUETOOTH_REPLY, BLUETOOTH_EVENT, SENSOR_REPLY, ACCOUNT_REPLY,
                    PASSWORDS_REPLY, CONTACTS_REPLY, MEDIA_REPLY, NSD_REPLY, NSD_EVENT, NFC_REPLY,
                    NFC_EVENT, SPEECH_REPLY, WIFI_REPLY, WIFI_EVENT ->
                    w.bytes(m.data);
            case ACCESSIBILITY -> w.str(m.name).u32(m.request).u32(m.window).bytes(m.data);
            case ACCESSIBILITY_UPDATE -> w.caller(m.caller).u32(m.window).bytes(m.data);
            case SCREEN_READER -> w.bool(m.flag);
            case BLUETOOTH, SENSOR, ACCOUNT, PASSWORDS, CONTACTS, MEDIA, NSD, NFC, SPEECH, WIFI ->
                    w.caller(m.caller).bytes(m.data);
            case ACCOUNTS_CHANGED, PASSWORDS_CHANGED, CONTACTS_CHANGED, MEDIA_CHANGED -> { }
            case PERM_REQUEST -> w.caller(m.caller).strs(m.permissions);
            case INSTALL_WRITE -> w.caller(m.caller).u32(m.request).str(m.name).u64(m.offset)
                    .u64(m.length);
            case INSTALL_COPY -> w.caller(m.caller).u32(m.request).str(m.path);
            case INSTALL_SYNC -> {
                w.caller(m.caller).u32(m.kept.size());
                for (KeptInstall k : m.kept) {
                    w.caller(k.owner).u32(k.session & 0xFFFFFFFFL).bool(k.files);
                }
            }
            case INSTALL_SESSIONS -> {
                w.u32(m.sessions.size());
                for (int id : m.sessions) {
                    w.u32(id & 0xFFFFFFFFL);
                }
            }
            case INSTALL_COMMIT -> {
                w.caller(m.caller).u32(m.request).bool(m.flag).u32(m.parts.size());
                for (InstallPart p : m.parts) {
                    w.u32(p.session & 0xFFFFFFFFL).str(p.packageName).bool(p.inherit)
                            .strs(p.remove);
                }
            }
            case INSTALL_ABANDON, SHARE_ABANDON -> w.caller(m.caller).u32(m.request);
            case TAKE_PICTURE -> w.caller(m.caller);
            case DRAG_ACCEPT -> w.caller(m.caller).u64(m.drag).bool(m.flag);
            case DRAG_START -> w.caller(m.caller).str(m.process).u32(m.window).u64(m.drag).u64(m.device).u64(m.pointer)
                    .u64(m.shadow).u64(m.x).u64(m.y).u32(m.perMille);
            case DRAG_FINISH -> w.caller(m.caller).u64(m.drag);
            case DRAG_STARTED -> {
                w.bool(m.flag);
                if (m.flag) {
                    w.u64(m.x).u64(m.y);
                }
            }
            case DRAG -> {
                w.u64(m.drag).str(m.name).str(m.process).u32(m.window).u8(m.action);
                if (m.action == DRAG_ENTER || m.action == DRAG_MOVE || m.action == DRAG_DROP) {
                    w.u64(m.x).u64(m.y);
                }
                if (m.action == DRAG_ENTER || m.action == DRAG_DROP) {
                    w.clip(m.clip);
                }
            }
            case PRINT_OPEN -> w.caller(m.caller).u32(m.request).str(m.title).u32(m.width)
                    .u32(m.height).bool(m.flag);
            case PRINT_PAGE, PRINT_DRAW -> w.caller(m.caller).u32(m.request);
            case PRINT_END -> w.caller(m.caller).u32(m.request).u8(m.outcome);
            case PRINT_SETUP -> {
                PrintSetup p = m.print;
                w.str(p.printer).u32(p.width).u32(p.height).u32(p.left).u32(p.top).u32(p.right)
                        .u32(p.bottom).u32(p.dpi).u32(p.pixelWidth).u32(p.pixelHeight)
                        .bool(p.color).u32(p.ranges.length / 2);
                for (int page : p.ranges) {
                    w.u32(page);
                }
            }
            case PRINT_DRAWN -> w.bool(m.flag);
            case SHARE_WRITE -> w.caller(m.caller).u32(m.request).str(m.name).str(m.mimeType);
            case SHARE -> w.caller(m.caller).u32(m.request).str(m.title).str(m.message);
            case SHARE_RESULT -> w.bool(m.flag).str(m.name);
            case UNINSTALL -> w.caller(m.caller).str(m.name);
            case INSTALL_FAILED -> w.caller(m.caller).u32(m.status & 0xFFFFFFFFL).str(m.name);
            case INSTALL_RESULT -> w.u32(m.status & 0xFFFFFFFFL).str(m.name).str(m.message)
                    .strs(m.installed);
            case DOWNLOAD_START -> w.caller(m.caller).u64(m.downloadId).str(m.uri)
                    .strs(m.headers).u8(m.area).str(m.path).str(m.title).u8(m.visibility)
                    .str(m.mimeType).str(m.part).u64(m.bytes).u64(m.total).str(m.etag)
                    .u32(m.failed);
            case DOWNLOAD_CANCEL -> w.caller(m.caller).u64(m.downloadId).u16(m.status);
            case DOWNLOAD_OPEN -> w.caller(m.caller).u8(m.area).str(m.path).str(m.mode);
            case DOWNLOAD_DELETE -> w.caller(m.caller).u8(m.area).str(m.path);
            case DOWNLOAD_EVENT -> w.u64(m.downloadId).str(m.name).u16(m.status).u64(m.bytes)
                    .u64(m.total).str(m.path).str(m.mimeType).str(m.uri).str(m.etag)
                    .u32(m.failed).u32(m.retryAfter);
            case CHOOSE -> {
                w.caller(m.caller).str(m.name).str(m.mode).u32(m.targets.size());
                for (ChooseTarget t : m.targets) {
                    w.str(t.packageName).str(t.activity).str(t.label);
                }
            }
            case CHOSEN -> w.u32(m.index + 1);
            case LOCATION -> w.caller(m.caller).u8(m.locationMode).bool(m.satellite)
                    .u32(m.maxAgeMs).u32(m.timeoutMs);
            case LOCATION_REPLY -> {
                w.bool(m.enabled).bool(m.gnss).bool(m.manual);
                if (m.fix == null) {
                    w.u8(0);
                } else {
                    w.u8(1).fix(m.fix);
                }
            }
            case PERM_RESULTS -> {
                w.u32(m.results.length);
                for (boolean b : m.results) {
                    w.bool(b);
                }
            }
            case DONE -> { }
            case CLIP -> {
                if (m.clip == null) {
                    w.u8(0);
                } else {
                    w.u8(1).clip(m.clip);
                }
            }
            case HAS -> w.bool(m.hasClip).bool(m.hasText);
            case HANDLE -> w.u64(m.handle).u64(m.size);
            case DOCS -> {
                w.u32(m.docs.size());
                for (Doc d : m.docs) {
                    w.str(d.uri).str(d.documentId).str(d.displayName).str(d.mimeType)
                            .u64(d.size).u64(d.lastModifiedMs).u32(d.flags & 0xFFFFFFFFL);
                }
            }
            case GRANTS -> {
                w.u32(m.grants.size());
                for (Grant g : m.grants) {
                    w.str(g.uri).bool(g.read).bool(g.write).u64(g.persistedMs);
                }
            }
            case ERROR -> w.u16(m.errorCode).str(m.errorMessage);
            case LOCATION_CHANGED -> w.str(m.name);
            case CLIP_CHANGED -> {
                w.u32(m.callers.size());
                for (Caller c : m.callers) {
                    w.caller(c);
                }
            }
            default -> throw new IllegalArgumentException("unknown kind " + m.kind);
        }
        return w.toByteArray();
    }

    /** A call message for {@code caller}. */
    public static Message call(int kind, Caller caller) {
        Message m = new Message();
        m.kind = kind;
        m.caller = caller;
        return m;
    }

    // --- reading -------------------------------------------------------------

    private static final class Reader {
        private final byte[] mB;
        private int mPos;

        Reader(byte[] b) {
            mB = b;
        }

        private void need(long n) throws DecodeException {
            if (n < 0 || mB.length - mPos < n) {
                throw new DecodeException("truncated");
            }
        }

        int u8() throws DecodeException {
            need(1);
            return mB[mPos++] & 0xFF;
        }

        int u16() throws DecodeException {
            return u8() | (u8() << 8);
        }

        long u32() throws DecodeException {
            return (u16() & 0xFFFFL) | ((u16() & 0xFFFFL) << 16);
        }

        /** A u32 that is not above {@link Integer#MAX_VALUE}. */
        int size() throws DecodeException {
            long v = u32();
            if (v > Integer.MAX_VALUE) {
                throw new DecodeException("too large");
            }
            return (int) v;
        }

        long u64() throws DecodeException {
            return u32() | (u32() << 32);
        }

        boolean bool() throws DecodeException {
            return u8() != 0;
        }

        byte[] bytes() throws DecodeException {
            long n = u32();
            need(n);
            byte[] out = Arrays.copyOfRange(mB, mPos, mPos + (int) n);
            mPos += (int) n;
            return out;
        }

        String str() throws DecodeException {
            try {
                return StandardCharsets.UTF_8.newDecoder()
                        .onMalformedInput(CodingErrorAction.REPORT)
                        .onUnmappableCharacter(CodingErrorAction.REPORT)
                        .decode(java.nio.ByteBuffer.wrap(bytes())).toString();
            } catch (CharacterCodingException e) {
                throw new DecodeException("invalid UTF-8");
            }
        }

        int count(int min) throws DecodeException {
            long n = u32();
            if (n > (mB.length - mPos) / Math.max(min, 1)) {
                throw new DecodeException("truncated");
            }
            return (int) n;
        }

        List<String> strs() throws DecodeException {
            int n = count(4);
            List<String> out = new ArrayList<>(n);
            for (int i = 0; i < n; i++) {
                out.add(str());
            }
            return out;
        }

        String optStr() throws DecodeException {
            return bool() ? str() : null;
        }

        Long optU32() throws DecodeException {
            return bool() ? u32() : null;
        }

        Long optU64() throws DecodeException {
            return bool() ? u64() : null;
        }

        Fix fix() throws DecodeException {
            Fix f = new Fix();
            f.latitudeE9 = u64();
            f.longitudeE9 = u64();
            f.accuracyMm = u32();
            f.altitudeMm = optU64();
            f.verticalAccuracyMm = optU32();
            f.speedMmS = optU32();
            f.bearingMdeg = optU32();
            f.timeMs = u64();
            f.source = u8();
            f.coarse = bool();
            return f;
        }

        Caller caller() throws DecodeException {
            int uid = (int) u32();
            String packageName = str();
            return new Caller(uid, packageName, (int) u32());
        }

        /** A pixel position, an i32 in 8 bytes. */
        int pixel() throws DecodeException {
            long v = u64();
            if (v != (int) v) {
                throw new DecodeException("pixel " + v);
            }
            return (int) v;
        }

        Clip clip() throws DecodeException {
            Clip c = new Clip();
            c.label = str();
            c.mimeTypes = strs();
            c.sensitive = bool();
            c.timestampMs = u64();
            c.source = str();
            int n = count(4);
            for (int i = 0; i < n; i++) {
                ClipItem it = new ClipItem();
                it.text = optStr();
                it.html = optStr();
                it.uri = optStr();
                if (bool()) {
                    String type = str();
                    it.image = new ClipImage(type, bytes());
                }
                c.items.add(it);
            }
            return c;
        }

        void end() throws DecodeException {
            if (mPos != mB.length) {
                throw new DecodeException("trailing bytes");
            }
        }
    }

    /** Decodes the body of a message of {@code kind}. */
    public static Message decode(int kind, long seq, byte[] body) throws DecodeException {
        Reader r = new Reader(body);
        Message m = new Message();
        m.kind = kind;
        m.seq = seq;
        switch (kind) {
            case CLIP_SET -> {
                m.caller = r.caller();
                m.clip = r.clip();
            }
            case CLIP_GET, CLIP_DESCRIPTION, CLIP_HAS, CLIP_CLEAR, DOC_PERSISTED ->
                    m.caller = r.caller();
            case CLIP_WATCH -> {
                m.caller = r.caller();
                m.flag = r.bool();
            }
            case CLIP_OPEN, DOC_QUERY, DOC_CHILDREN, DOC_DELETE, MEDIA_DELETE,
                    STORAGE_MKDIRS -> {
                m.caller = r.caller();
                m.uri = r.str();
            }
            case DOC_PICK -> {
                m.caller = r.caller();
                m.action = r.u8();
                if (m.action < PICK_OPEN || m.action > PICK_MEDIA) {
                    throw new DecodeException("unknown picker action " + m.action);
                }
                m.mimeTypes = r.strs();
                m.flag = r.bool();
                m.name = r.str();
                m.uri = r.str();
            }
            case DOC_OPEN -> {
                m.caller = r.caller();
                m.uri = r.str();
                m.mode = r.str();
            }
            case MEDIA_OPEN -> {
                m.caller = r.caller();
                m.uri = r.str();
                m.mode = r.str();
                m.name = r.str();
            }
            case DOC_CREATE -> {
                m.caller = r.caller();
                m.uri = r.str();
                m.mimeType = r.str();
                m.name = r.str();
            }
            case DOC_PERSIST, URI_HANDOFF -> {
                m.caller = r.caller();
                m.uri = r.str();
                m.flag = r.bool();
            }
            case URI_HANDLER -> m.name = r.str();
            case HELLO_STATUS -> m.caller = r.caller();
            case HELLO_VERIFY -> {
                m.caller = r.caller();
                m.request = r.u32();
                m.name = r.str();
                m.challenge = r.u64();
            }
            case HELLO_CANCEL -> {
                m.caller = r.caller();
                m.request = r.u32();
            }
            case HELLO_STATE -> {
                m.availability = r.u8();
                m.sensors = r.u8();
                m.enrolled = r.u8();
                m.secureUserId = r.u64();
            }
            case HELLO_RESULT -> m.outcome = r.u8();
            case PASSKEY -> {
                m.caller = r.caller();
                m.request = r.u32();
                m.flag = r.bool();
                m.name = r.str();
            }
            case PASSKEY_CANCEL -> {
                m.caller = r.caller();
                m.request = r.u32();
            }
            case PASSKEY_REPLY -> {
                m.errorMessage = r.str();
                m.name = r.str();
            }
            case KEYSTORE -> {
                m.caller = r.caller();
                m.data = r.bytes();
            }
            case KEYSTORE_REPLY, BLUETOOTH_REPLY, BLUETOOTH_EVENT, SENSOR_REPLY, ACCOUNT_REPLY,
                    PASSWORDS_REPLY, CONTACTS_REPLY, MEDIA_REPLY, NSD_REPLY, NSD_EVENT, NFC_REPLY,
                    NFC_EVENT, SPEECH_REPLY, WIFI_REPLY, WIFI_EVENT ->
                    m.data = r.bytes();
            case ACCESSIBILITY -> {
                m.name = r.str();
                m.request = r.u32();
                m.window = (int) r.u32();
                m.data = r.bytes();
            }
            case ACCESSIBILITY_UPDATE -> {
                m.caller = r.caller();
                m.window = (int) r.u32();
                m.data = r.bytes();
            }
            case SCREEN_READER -> m.flag = r.bool();
            case BLUETOOTH, SENSOR, ACCOUNT, PASSWORDS, CONTACTS, MEDIA, NSD, NFC, SPEECH, WIFI -> {
                m.caller = r.caller();
                m.data = r.bytes();
            }
            case ACCOUNTS_CHANGED, PASSWORDS_CHANGED, CONTACTS_CHANGED, MEDIA_CHANGED -> { }
            case PERM_REQUEST -> {
                m.caller = r.caller();
                m.permissions = r.strs();
            }
            case INSTALL_WRITE -> {
                m.caller = r.caller();
                m.request = r.u32();
                m.name = r.str();
                m.offset = r.u64();
                m.length = r.u64();
            }
            case INSTALL_COPY -> {
                m.caller = r.caller();
                m.request = r.u32();
                m.path = r.str();
            }
            case INSTALL_SYNC -> {
                m.caller = r.caller();
                int n = r.count(13);
                m.kept = new ArrayList<>(n);
                for (int i = 0; i < n; i++) {
                    m.kept.add(new KeptInstall(r.caller(), (int) r.u32(), r.bool()));
                }
            }
            case INSTALL_SESSIONS -> {
                int n = r.count(4);
                m.sessions = new ArrayList<>(n);
                for (int i = 0; i < n; i++) {
                    m.sessions.add((int) r.u32());
                }
            }
            case INSTALL_COMMIT -> {
                m.caller = r.caller();
                m.request = r.u32();
                m.flag = r.bool();
                int n = r.count(13);
                m.parts = new ArrayList<>(n);
                for (int i = 0; i < n; i++) {
                    m.parts.add(new InstallPart((int) r.u32(), r.str(), r.bool(), r.strs()));
                }
            }
            case SHARE_WRITE -> {
                m.caller = r.caller();
                m.request = r.u32();
                m.name = r.str();
                m.mimeType = r.str();
            }
            case SHARE -> {
                m.caller = r.caller();
                m.request = r.u32();
                m.title = r.str();
                m.message = r.str();
            }
            case SHARE_RESULT -> {
                m.flag = r.bool();
                m.name = r.str();
            }
            case INSTALL_ABANDON, SHARE_ABANDON -> {
                m.caller = r.caller();
                m.request = r.u32();
            }
            case TAKE_PICTURE -> m.caller = r.caller();
            case DRAG_ACCEPT -> {
                m.caller = r.caller();
                m.drag = r.u64();
                m.flag = r.bool();
            }
            case DRAG_START -> {
                m.caller = r.caller();
                m.process = r.str();
                m.window = r.size();
                m.drag = r.u64();
                m.device = r.pixel();
                m.pointer = r.pixel();
                m.shadow = r.u64();
                m.x = r.pixel();
                m.y = r.pixel();
                m.perMille = r.size();
            }
            case DRAG_FINISH -> {
                m.caller = r.caller();
                m.drag = r.u64();
            }
            case DRAG_STARTED -> {
                m.flag = r.bool();
                if (m.flag) {
                    m.x = r.pixel();
                    m.y = r.pixel();
                }
            }
            case DRAG -> {
                m.drag = r.u64();
                m.name = r.str();
                m.process = r.str();
                m.window = r.size();
                m.action = r.u8();
                if (m.action < DRAG_ENTER || m.action > DRAG_END) {
                    throw new DecodeException("drag step " + m.action);
                }
                if (m.action == DRAG_ENTER || m.action == DRAG_MOVE || m.action == DRAG_DROP) {
                    m.x = r.pixel();
                    m.y = r.pixel();
                }
                if (m.action == DRAG_ENTER || m.action == DRAG_DROP) {
                    m.clip = r.clip();
                }
            }
            case PRINT_OPEN -> {
                m.caller = r.caller();
                m.request = r.u32();
                m.title = r.str();
                m.width = r.size();
                m.height = r.size();
                m.flag = r.bool();
            }
            case PRINT_PAGE, PRINT_DRAW -> {
                m.caller = r.caller();
                m.request = r.u32();
            }
            case PRINT_END -> {
                m.caller = r.caller();
                m.request = r.u32();
                m.outcome = r.u8();
            }
            case PRINT_SETUP -> {
                PrintSetup p = new PrintSetup();
                p.printer = r.str();
                p.width = r.size();
                p.height = r.size();
                p.left = r.size();
                p.top = r.size();
                p.right = r.size();
                p.bottom = r.size();
                p.dpi = r.size();
                p.pixelWidth = r.size();
                p.pixelHeight = r.size();
                p.color = r.bool();
                int n = r.size();
                r.need(n * 8L);
                p.ranges = new int[n * 2];
                for (int i = 0; i < p.ranges.length; i++) {
                    p.ranges[i] = r.size();
                }
                m.print = p;
            }
            case PRINT_DRAWN -> m.flag = r.bool();
            case UNINSTALL -> {
                m.caller = r.caller();
                m.name = r.str();
            }
            case INSTALL_FAILED -> {
                m.caller = r.caller();
                m.status = (int) r.u32();
                m.name = r.str();
            }
            case INSTALL_RESULT -> {
                m.status = (int) r.u32();
                m.name = r.str();
                m.message = r.str();
                m.installed = r.strs();
            }
            case DOWNLOAD_START -> {
                m.caller = r.caller();
                m.downloadId = r.u64();
                m.uri = r.str();
                m.headers = r.strs();
                m.area = r.u8();
                m.path = r.str();
                m.title = r.str();
                m.visibility = r.u8();
                m.mimeType = r.str();
                m.part = r.str();
                m.bytes = r.u64();
                m.total = r.u64();
                m.etag = r.str();
                m.failed = (int) r.u32();
            }
            case DOWNLOAD_CANCEL -> {
                m.caller = r.caller();
                m.downloadId = r.u64();
                m.status = r.u16();
            }
            case DOWNLOAD_OPEN -> {
                m.caller = r.caller();
                m.area = r.u8();
                m.path = r.str();
                m.mode = r.str();
            }
            case DOWNLOAD_DELETE -> {
                m.caller = r.caller();
                m.area = r.u8();
                m.path = r.str();
            }
            case DOWNLOAD_EVENT -> {
                m.downloadId = r.u64();
                m.name = r.str();
                m.status = r.u16();
                m.bytes = r.u64();
                m.total = r.u64();
                m.path = r.str();
                m.mimeType = r.str();
                m.uri = r.str();
                m.etag = r.str();
                m.failed = (int) r.u32();
                m.retryAfter = (int) r.u32();
            }
            case CHOOSE -> {
                m.caller = r.caller();
                m.name = r.str();
                m.mode = r.str();
                int n = r.count(12);
                m.targets = new ArrayList<>(n);
                for (int i = 0; i < n; i++) {
                    m.targets.add(new ChooseTarget(r.str(), r.str(), r.str()));
                }
            }
            case CHOSEN -> m.index = (int) r.u32() - 1;
            case LOCATION -> {
                m.caller = r.caller();
                m.locationMode = r.u8();
                if (m.locationMode > LOC_SERVED) {
                    throw new DecodeException("unknown location mode " + m.locationMode);
                }
                m.satellite = r.bool();
                m.maxAgeMs = r.u32();
                m.timeoutMs = r.u32();
            }
            case LOCATION_REPLY -> {
                m.enabled = r.bool();
                m.gnss = r.bool();
                m.manual = r.bool();
                m.fix = r.bool() ? r.fix() : null;
            }
            case PERM_RESULTS -> {
                int n = r.count(1);
                m.results = new boolean[n];
                for (int i = 0; i < n; i++) {
                    m.results[i] = r.bool();
                }
            }
            case DONE -> { }
            case CLIP -> m.clip = r.bool() ? r.clip() : null;
            case HAS -> {
                m.hasClip = r.bool();
                m.hasText = r.bool();
            }
            case HANDLE -> {
                m.handle = r.u64();
                m.size = r.u64();
            }
            case DOCS -> {
                int n = r.count(4 * 4 + 20);
                m.docs = new ArrayList<>(n);
                for (int i = 0; i < n; i++) {
                    Doc d = new Doc();
                    d.uri = r.str();
                    d.documentId = r.str();
                    d.displayName = r.str();
                    d.mimeType = r.str();
                    d.size = r.u64();
                    d.lastModifiedMs = r.u64();
                    d.flags = (int) r.u32();
                    m.docs.add(d);
                }
            }
            case GRANTS -> {
                int n = r.count(4 + 2 + 8);
                m.grants = new ArrayList<>(n);
                for (int i = 0; i < n; i++) {
                    Grant g = new Grant();
                    g.uri = r.str();
                    g.read = r.bool();
                    g.write = r.bool();
                    g.persistedMs = r.u64();
                    m.grants.add(g);
                }
            }
            case ERROR -> {
                m.errorCode = r.u16();
                m.errorMessage = r.str();
            }
            case LOCATION_CHANGED -> m.name = r.str();
            case CLIP_CHANGED -> {
                int n = r.count(8);
                m.callers = new ArrayList<>(n);
                for (int i = 0; i < n; i++) {
                    m.callers.add(r.caller());
                }
            }
            default -> throw new DecodeException("unknown kind 0x" + Integer.toHexString(kind));
        }
        r.end();
        return m;
    }

    /** Joins parts into messages, for one direction of the channel. */
    public static final class Assembler {
        private int mKind = -1;
        private long mSeq;
        private ByteArrayOutputStream mBuf;

        /** Takes one part; the message once its last part arrived, else null. */
        public Message push(byte[] part, int length) throws DecodeException {
            if (length < PART_HEADER) {
                mBuf = null;
                throw new DecodeException("truncated");
            }
            int version = (part[0] & 0xFF) | ((part[1] & 0xFF) << 8);
            if (version != VERSION) {
                mBuf = null;
                throw new DecodeException("unsupported version " + version);
            }
            int kind = (part[2] & 0xFF) | ((part[3] & 0xFF) << 8);
            long seq = 0;
            for (int i = 0; i < 4; i++) {
                seq |= (part[4 + i] & 0xFFL) << (8 * i);
            }
            boolean more = part[8] != 0;
            if (mBuf != null && (mKind != kind || mSeq != seq)) {
                mBuf = null;
                throw new DecodeException("a part of another message arrived");
            }
            if (mBuf == null) {
                mBuf = new ByteArrayOutputStream();
                mKind = kind;
                mSeq = seq;
            }
            if (mBuf.size() + length - PART_HEADER > MAX_MESSAGE) {
                mBuf = null;
                throw new DecodeException("message too large");
            }
            mBuf.write(part, PART_HEADER, length - PART_HEADER);
            if (more) {
                return null;
            }
            byte[] body = mBuf.toByteArray();
            mBuf = null;
            return decode(kind, seq, body);
        }
    }
}
