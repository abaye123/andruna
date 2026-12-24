/*
 * An app's view of the system input services (andruna_inputd, ADR 0054),
 * through Binder with the parcels the framework's Java proxies write and
 * read:
 *
 *   input:        registerInputDevicesChangedListener (as InputManagerGlobal
 *                 does before its first query), getInputDeviceIds,
 *                 getInputDevice (the Java InputDevice parcel, its
 *                 KeyCharacterMap read with libinput's
 *                 KeyCharacterMap::readFromParcel as the framework's JNI
 *                 does), getKeyCharacterMap, setPointerIcon
 *   input_method: addClient and startInputOrWindowGainedFocus with an
 *                 IInputMethodClient and an editor's IRemoteInputConnection
 *                 (local binders here); the client's setActive and
 *                 onStartInputResult calls; getImeTrackerService (null);
 *                 then the IME text the
 *                 compositor sends arrives on the connection as
 *                 setComposingText / commitText / finishComposingText;
 *                 the getTextBeforeCursor that follows an acknowledged
 *                 commit gets its future completed
 *
 * Output (stdout): IDS ..., DEVICE ..., RANGE ..., KCM ..., POINTER_ICON,
 * CLIENT lines, IME_TRACKER, IME_READY, then one IC line per input connection call.
 * Each time the listener is told about a change: DEVICES_CHANGED and the
 * keyboard's key character map read again (KCM ...). After the expected
 * number of calls (argv[1], default 3): with argv[2] = "layout",
 * LAYOUT_WAIT, then the program waits for a change after which the
 * keyboard types 'a' for A (the US layout); DONE at the end.
 */

#include <stdio.h>
#include <stdlib.h>
#include <unistd.h>

#include <atomic>
#include <string>

#include <binder/Binder.h>
#include <binder/IPCThreadState.h>
#include <binder/IServiceManager.h>
#include <binder/Parcel.h>
#include <binder/ProcessState.h>
#include <input/KeyCharacterMap.h>
#include <utils/String16.h>
#include <utils/String8.h>

#include "IInputManager_codes.h"
#include "IInputDevicesChangedListener_codes.h"
#include "IInputMethodClient_codes.h"
#include "IInputMethodManager_codes.h"
#include "IRemoteInputConnection_codes.h"

using namespace android;

static const char16_t* kInputManager = u"android.hardware.input.IInputManager";
static const char16_t* kImm = u"com.android.internal.view.IInputMethodManager";
static const char16_t* kRic = u"com.android.internal.inputmethod.IRemoteInputConnection";

static std::atomic<int> gCalls{0};
static std::atomic<int> gChanges{0};
static std::atomic<bool> gUsLayout{false};
static sp<IBinder> gInput;
static void printKeyboardKcm(const sp<IBinder>& input, bool fromListener);
static std::atomic<int> gClientCalls{0};

static std::string str8(const char16_t* s, size_t n) {
    return std::string(String8(s, n).c_str());
}

// The editor's input connection, as RemoteInputConnectionImpl's stub reads
// the calls.
class FakeConnection : public BBinder {
protected:
    status_t onTransact(uint32_t code, const Parcel& data, Parcel* reply,
                        uint32_t flags) override {
        if (code < FIRST_CALL_TRANSACTION || code > LAST_CALL_TRANSACTION) {
            return BBinder::onTransact(code, data, reply, flags);
        }
        if (!data.enforceInterface(String16(kRic))) return PERMISSION_DENIED;
        int32_t nonNull = data.readInt32();
        int32_t session = nonNull ? data.readInt32() : -1;
        using namespace remote_input_connection;
        std::string name, text;
        int32_t cursor = 0;
        if (code == TRANSACTION_setComposingText || code == TRANSACTION_commitText) {
            name = code == TRANSACTION_commitText ? "commitText" : "setComposingText";
            if (data.readInt32() != 0) {
                int32_t kind = data.readInt32();
                size_t n = 0;
                const char* s = data.readString8Inplace(&n);
                text = s ? std::string(s, n) : "";
                if (kind != 1) name += "(spanned)";
            }
            cursor = data.readInt32();
        } else if (code == TRANSACTION_finishComposingText) {
            name = "finishComposingText";
        } else if (code == TRANSACTION_getTextBeforeCursor) {
            // andruna_inputd's probe after a commit: (length, flags,
            // AndroidFuture). This thread ran every call before it, so the
            // future completes, as RemoteInputConnectionImpl completes it
            // with the text.
            name = "getTextBeforeCursor";
            data.readInt32();  // length
            data.readInt32();  // flags
            if (data.readInt32() != 0) {
                data.readBool();  // not completed yet
                sp<IBinder> future = data.readStrongBinder();
                if (future != nullptr) {
                    Parcel done, none;
                    future->transact(IBinder::FIRST_CALL_TRANSACTION, done, &none,
                                     IBinder::FLAG_ONEWAY);
                }
            }
        } else {
            name = "code" + std::to_string(code);
        }
        printf("IC %s session=%d flags=%s cursor=%d text=%s\n", name.c_str(), session,
               (flags & FLAG_ONEWAY) ? "oneway" : "sync", cursor, text.c_str());
        fflush(stdout);
        ++gCalls;
        return OK;
    }
};

// InputManagerGlobal's IInputDevicesChangedListener.
class FakeListener : public BBinder {
protected:
    status_t onTransact(uint32_t code, const Parcel& data, Parcel* reply,
                        uint32_t flags) override {
        if (code != input_devices_changed_listener::TRANSACTION_onInputDevicesChanged) {
            return BBinder::onTransact(code, data, reply, flags);
        }
        if (!data.enforceInterface(String16(u"android.hardware.input.IInputDevicesChangedListener"))) {
            return PERMISSION_DENIED;
        }
        std::vector<int32_t> v;
        data.readInt32Vector(&v);
        printf("DEVICES_CHANGED flags=%s", (flags & FLAG_ONEWAY) ? "oneway" : "sync");
        for (int32_t x : v) printf(" %d", x);
        printf("\n");
        fflush(stdout);
        ++gChanges;
        // As InputManagerGlobal does for a device with a new generation.
        printKeyboardKcm(gInput, true);
        return OK;
    }
};

// The last setImeVisibility the client got: 1 show, 0 hide, -1 none.
static std::atomic<int> gKeyboard{-1};
// The startInputSeq of its last onStartInputResult.
static std::atomic<int> gStarted{0};

// InputMethodManager's IInputMethodClient, as its stub reads the calls.
class FakeClient : public BBinder {
protected:
    status_t onTransact(uint32_t code, const Parcel& data, Parcel* reply,
                        uint32_t flags) override {
        if (code < FIRST_CALL_TRANSACTION || code > LAST_CALL_TRANSACTION) {
            return BBinder::onTransact(code, data, reply, flags);
        }
        if (!data.enforceInterface(String16(u"com.android.internal.inputmethod.IInputMethodClient"))) {
            return PERMISSION_DENIED;
        }
        using namespace input_method_client;
        const char* f = (flags & FLAG_ONEWAY) ? "oneway" : "sync";
        if (code == TRANSACTION_setActive) {
            bool active = data.readBool();
            bool full = data.readBool();
            printf("CLIENT setActive flags=%s active=%d fullscreen=%d\n", f, active, full);
        } else if (code == TRANSACTION_onStartInputResult) {
            // InputBindResult(Parcel), then startInputSeq.
            int32_t nonNull = data.readInt32();
            int32_t result = data.readInt32();
            sp<IBinder> method;
            data.readNullableStrongBinder(&method);
            int32_t a11y = data.readInt32();
            int32_t channel = data.readInt32();
            size_t n = 0;
            const char* id = data.readString8Inplace(&n);
            int32_t sequence = data.readInt32();
            bool suppress = data.readBool();
            int32_t seq = data.readInt32();
            printf("CLIENT onStartInputResult flags=%s nonNull=%d result=%d method=%s a11y=%d "
                   "channel=%d id=%s sequence=%d suppress=%d startInputSeq=%d rest=%zu\n",
                   f, nonNull, result, method ? "set" : "null", a11y, channel,
                   id ? id : "null", sequence, suppress, seq, data.dataAvail());
            gStarted = seq;
        } else if (code == TRANSACTION_setImeVisibility) {
            const bool visible = data.readBool();
            const int32_t token = data.readInt32();  // ImeTracker.Token
            printf("CLIENT setImeVisibility flags=%s visible=%d token=%d rest=%zu\n", f, visible,
                   token, data.dataAvail());
            gKeyboard = visible ? 1 : 0;
        } else {
            printf("CLIENT code%u\n", code);
        }
        fflush(stdout);
        ++gClientCalls;
        return OK;
    }
};

static sp<IBinder> service(const char* name) {
    sp<IBinder> b = defaultServiceManager()->waitForService(String16(name));
    if (b == nullptr) {
        fprintf(stderr, "no %s service\n", name);
        exit(1);
    }
    return b;
}

static bool call(const sp<IBinder>& b, uint32_t code, const Parcel& data, Parcel* reply) {
    status_t s = b->transact(code, data, reply);
    if (s != OK) {
        fprintf(stderr, "transact %u: %d\n", code, s);
        return false;
    }
    int32_t ex = reply->readExceptionCode();
    if (ex != 0) {
        fprintf(stderr, "transact %u: exception %d\n", code, ex);
        return false;
    }
    return true;
}

static std::atomic<int> gLastA{0};

// android.view.InputDevice(Parcel), as the framework reads it.
static bool readDevice(Parcel& r) {
    int32_t kcmDevice = r.readInt32();
    std::unique_ptr<KeyCharacterMap> kcm;
    if (r.readBool()) kcm = KeyCharacterMap::readFromParcel(&r);
    int32_t id = r.readInt32();
    int32_t generation = r.readInt32();
    r.readInt32();  // controller
    size_t n = 0;
    const char16_t* name = r.readString16Inplace(&n);
    std::string nm = name ? str8(name, n) : "";
    r.readInt32();
    r.readInt32();
    r.readInt32();
    const char16_t* desc = r.readString16Inplace(&n);
    std::string ds = desc ? str8(desc, n) : "";
    r.readInt32();  // external
    int32_t isVirtual = r.readInt32();
    int32_t sources = r.readInt32();
    int32_t kbType = r.readInt32();
    r.readString8Inplace(&n);  // language tag
    r.readString8Inplace(&n);  // layout type
    for (int i = 0; i < 4; i++) r.readInt32();
    r.readInt32();  // usi major
    r.readInt32();  // usi minor
    int32_t display = r.readInt32();
    int32_t enabled = r.readInt32();
    int32_t ranges = r.readInt32();
    printf("DEVICE id=%d kcmDevice=%d name=%s descriptor=%s virtual=%d sources=%d keyboard=%d "
           "display=%d enabled=%d ranges=%d kcm=%s\n",
           id, kcmDevice, nm.c_str(), ds.c_str(), isVirtual, sources, kbType, display, enabled,
           ranges, kcm ? "yes" : "no");
    for (int i = 0; i < ranges; i++) {
        int32_t axis = r.readInt32();
        int32_t src = r.readInt32();
        float mn = r.readFloat(), mx = r.readFloat();
        r.readFloat();
        r.readFloat();
        r.readFloat();
        printf("RANGE device=%d axis=%d source=%d min=%.2f max=%.2f\n", id, axis, src, mn, mx);
    }
    bool smooth = r.readBool();
    int32_t primaryAxis = r.readInt32();
    if (kcm) {
        gLastA = kcm->getCharacter(AKEYCODE_A, 0);
        printf("KCM device=%d generation=%d A=%d shiftA=%d T=%d type=%d\n", id, generation,
               kcm->getCharacter(AKEYCODE_A, 0),
               kcm->getCharacter(AKEYCODE_A, AMETA_SHIFT_ON | AMETA_SHIFT_LEFT_ON),
               kcm->getCharacter(AKEYCODE_T, 0), static_cast<int>(kcm->getKeyboardType()));
    }
    fflush(stdout);
    (void)smooth;
    (void)primaryAxis;
    return r.dataAvail() == 0;
}

static void printKeyboardKcm(const sp<IBinder>& input, bool fromListener) {
    Parcel d, r;
    d.writeInterfaceToken(String16(kInputManager));
    d.writeInt32(1);
    if (!call(input, input_manager::TRANSACTION_getInputDevice, d, &r) || r.readInt32() != 1) {
        printf("KEYBOARD missing\n");
        return;
    }
    readDevice(r);
    if (fromListener && gLastA.load() == 'a') gUsLayout = true;
}

int main(int argc, char** argv) {
    int expected = argc > 1 ? atoi(argv[1]) : 3;
    bool layout = argc > 2 && std::string(argv[2]) == "layout";
    sp<ProcessState> ps = ProcessState::self();
    ps->startThreadPool();

    sp<IBinder> input = service("input");
    gInput = input;
    {
        Parcel d0, r0;
        d0.writeInterfaceToken(String16(kInputManager));
        d0.writeStrongBinder(sp<FakeListener>::make());
        if (!call(input, input_manager::TRANSACTION_registerInputDevicesChangedListener, d0,
                  &r0)) {
            return 1;
        }
        printf("LISTENER registered\n");
        Parcel d, r;
        d.writeInterfaceToken(String16(kInputManager));
        if (!call(input, input_manager::TRANSACTION_getInputDeviceIds, d, &r)) return 1;
        std::vector<int32_t> ids;
        r.readInt32Vector(&ids);
        printf("IDS");
        for (int32_t i : ids) printf(" %d", i);
        printf("\n");
        for (int32_t i : ids) {
            Parcel d2, r2;
            d2.writeInterfaceToken(String16(kInputManager));
            d2.writeInt32(i);
            if (!call(input, input_manager::TRANSACTION_getInputDevice, d2, &r2)) return 1;
            if (r2.readInt32() != 1) {
                fprintf(stderr, "device %d: null\n", i);
                return 1;
            }
            if (!readDevice(r2)) {
                fprintf(stderr, "device %d: parcel longer than InputDevice reads\n", i);
                return 1;
            }
        }
        Parcel d3, r3;
        d3.writeInterfaceToken(String16(kInputManager));
        d3.writeInt32(99);
        if (!call(input, input_manager::TRANSACTION_getInputDevice, d3, &r3)) return 1;
        printf("MISSING_DEVICE null=%d\n", r3.readInt32() == 0 ? 1 : 0);
        // A method the service does not implement: no reply and no
        // exception, so the Java proxy gives the caller its default.
        Parcel d4, r4;
        d4.writeInterfaceToken(String16(kInputManager));
        status_t s4 = input->transact(input_manager::TRANSACTION_getMousePointerSpeed, d4, &r4);
        printf("UNANSWERED unknown=%d empty=%d\n", s4 == UNKNOWN_TRANSACTION ? 1 : 0,
               r4.dataSize() == 0 ? 1 : 0);
        // hasKeys(device, SOURCE_ANY, {back, enter, a controller's A}).
        for (int32_t device : {-1, 1, 2, 99}) {
            Parcel d6, r6;
            d6.writeInterfaceToken(String16(kInputManager));
            d6.writeInt32(device);
            d6.writeInt32(static_cast<int32_t>(0xffffff00));
            d6.writeInt32Vector(
                    std::vector<int32_t>{AKEYCODE_BACK, AKEYCODE_ENTER, AKEYCODE_BUTTON_A});
            d6.writeInt32(3);
            if (!call(input, input_manager::TRANSACTION_hasKeys, d6, &r6)) return 1;
            printf("HAS_KEYS device=%d any=%d", device, r6.readBool() ? 1 : 0);
            int32_t n = r6.readInt32();
            printf(" n=%d", n);
            for (int32_t i = 0; i < n && i < 8; i++) printf(" %d", r6.readBool() ? 1 : 0);
            printf("\n");
        }
        // An array for the answers that is shorter than the keys.
        Parcel d7, r7;
        d7.writeInterfaceToken(String16(kInputManager));
        d7.writeInt32(-1);
        d7.writeInt32(static_cast<int32_t>(0xffffff00));
        d7.writeInt32Vector(std::vector<int32_t>{AKEYCODE_BACK, AKEYCODE_ENTER});
        d7.writeInt32(1);
        input->transact(input_manager::TRANSACTION_hasKeys, d7, &r7);
        printf("HAS_KEYS_SHORT exception=%d\n", r7.readExceptionCode());
        for (int32_t device : {1, 3}) {
            Parcel d8, r8;
            d8.writeInterfaceToken(String16(kInputManager));
            d8.writeInt32(device);
            d8.writeInt32(AKEYCODE_Q);
            if (!call(input, input_manager::TRANSACTION_getKeyCodeForKeyLocation, d8, &r8)) {
                return 1;
            }
            printf("KEY_LOCATION device=%d Q=%d\n", device, r8.readInt32());
        }
        // setPointerIcon(PointerIcon TYPE_HAND, display 0, device 2, pointer 0, token).
        Parcel d5, r5;
        d5.writeInterfaceToken(String16(kInputManager));
        d5.writeInt32(1);     // non-null
        d5.writeInt32(1002);  // PointerIcon.TYPE_HAND
        d5.writeInt32(0);
        d5.writeInt32(2);
        d5.writeInt32(0);
        d5.writeStrongBinder(sp<BBinder>::make());
        if (!call(input, input_manager::TRANSACTION_setPointerIcon, d5, &r5)) return 1;
        printf("POINTER_ICON applied=%d\n", r5.readBool() ? 1 : 0);
    }

    sp<IBinder> imm = service("input_method");
    sp<IBinder> client = sp<FakeClient>::make();
    sp<IBinder> editor = sp<FakeConnection>::make();
    {
        Parcel d, r;
        d.writeInterfaceToken(String16(kImm));
        d.writeStrongBinder(client);
        d.writeStrongBinder(sp<FakeConnection>::make());  // fallback connection
        d.writeInt32(0);
        if (!call(imm, input_method_manager::TRANSACTION_addClient, d, &r)) return 1;
    }
    // startInputOrWindowGainedFocus, as InputMethodManager calls it for
    // a focused editor (EditorInfo left null here).
    int32_t seq = 0;
    auto startInput = [&](const sp<IBinder>& window, int32_t flags, int32_t mode,
                          int32_t windowFlags, int32_t sdk, bool requested) {
        Parcel d, r;
        d.writeInterfaceToken(String16(kImm));
        d.writeInt32(1);                    // startInputReason
        d.writeStrongBinder(client);        // client
        d.writeStrongBinder(window);        // windowToken
        d.writeInt32(flags);                // startInputFlags
        d.writeInt32(mode);                 // softInputMode
        d.writeInt32(windowFlags);          // windowFlags
        d.writeInt32(0);                    // editorInfo: null
        d.writeStrongBinder(editor);        // inputConnection
        d.writeStrongBinder(nullptr);       // accessibility connection
        d.writeStrongBinder(nullptr);       // computer control connection
        d.writeInt32(sdk);                  // targetSdkVersion
        d.writeInt32(0);                    // userId
        d.writeInt32(1);                    // ResultReceiver, non-null
        d.writeStrongBinder(sp<BBinder>::make());
        d.writeInt32(requested ? 1 : 0);    // imeRequestedVisible
        d.writeInt32(++seq);                // startInputSeq
        return call(imm, input_method_manager::TRANSACTION_startInputOrWindowGainedFocus, d, &r);
    };
    // Flags that do not focus: the keyboard stays as it is.
    sp<IBinder> first = sp<BBinder>::make();
    if (!startInput(first, 2, 0, 0, 36, false)) return 1;
    {
        // What softInputMode says of the on-screen keyboard (ADR 0271):
        // the client hears it before the result of the same start.
        const int32_t kFocus = 1 | 2 | 8;  // VIEW_HAS_FOCUS, IS_TEXT_EDITOR, WINDOW_GAINED_FOCUS
        const int32_t kNoEditor = 1 | 8, kForward = 0x100;
        const int32_t kResize = 0x10, kAltFocusable = 0x20000;
        const struct {
            const char* name;
            bool other;  // another window than the last
            int32_t flags, mode, windowFlags, sdk;
            bool requested;
        } cases[] = {
                {"visible-forward", true, kFocus, 4 | kForward, 0, 36, false},
                {"visible-back", true, kFocus, 4, 0, 36, false},
                {"visible-no-editor", true, kNoEditor, 4 | kForward, 0, 36, false},
                {"visible-no-editor-old-app", true, kNoEditor, 4 | kForward, 0, 27, false},
                {"always-visible-back", true, kFocus, 5, 0, 36, false},
                {"always-visible-same-window", false, kFocus, 5, 0, 36, false},
                {"hidden-forward", true, kFocus, 2 | kForward, 0, 36, false},
                {"always-hidden", true, kFocus, 3 | kForward | kResize, 0, 36, false},
                {"unspecified-forward", true, kFocus, kForward | kResize, 0, 36, false},
                {"unspecified-back", true, kFocus, kResize, 0, 36, false},
                {"unspecified-no-editor", true, kNoEditor, kForward, 0, 36, false},
                {"unspecified-popup", true, kNoEditor, 0, kAltFocusable, 36, false},
                {"same-window-no-editor", false, kNoEditor, 1, 0, 36, false},
                {"unchanged-no-editor-requested", true, kNoEditor, 1, 0, 36, true},
        };
        sp<IBinder> window = first;
        for (const auto& c : cases) {
            if (c.other) window = sp<BBinder>::make();
            gKeyboard = -1;
            if (!startInput(window, c.flags, c.mode, c.windowFlags, c.sdk, c.requested)) return 1;
            for (int i = 0; i < 500 && gStarted.load() != seq; i++) usleep(10000);
            const int k = gKeyboard.load();
            printf("SOFT_INPUT %s=%s\n", c.name, k < 0 ? "nothing" : k ? "show" : "hide");
        }
    }
    {
        // getImeTrackerService, as IInputMethodManagerGlobalInvoker asks
        // before each ImeTracker event: no tracker (null).
        Parcel d, r;
        d.writeInterfaceToken(String16(kImm));
        if (!call(imm, input_method_manager::TRANSACTION_getImeTrackerService, d, &r)) return 1;
        sp<IBinder> tracker;
        r.readNullableStrongBinder(&tracker);
        printf("IME_TRACKER %s\n", tracker == nullptr ? "null" : "set");
    }
    // The client's one-way calls (setActive, onStartInputResult).
    for (int i = 0; i < 500 && gClientCalls.load() < 2; i++) usleep(10000);
    printf("IME_READY\n");
    fflush(stdout);
    for (int i = 0; i < 1500 && gCalls.load() < expected; i++) usleep(10000);
    if (gCalls.load() < expected) {
        printf("TIMEOUT\n");
        fflush(stdout);
        return 3;
    }
    if (layout) {
        gUsLayout = false;  // only a change from now on counts
        printf("LAYOUT_WAIT\n");
        fflush(stdout);
        for (int i = 0; i < 1500 && !gUsLayout.load(); i++) usleep(10000);
        if (!gUsLayout.load()) {
            printf("TIMEOUT\n");
            fflush(stdout);
            return 3;
        }
    }
    printf("DONE\n");
    fflush(stdout);
    return 0;
}
