/*
 * andruna_inputd: the system's `input` and `input_method` services for
 * app processes, until sysd's system server provides them (ADR 0054).
 *
 * Usage: andruna_inputd --devices <file> --kcm <overlay.kcm>
 *                       [--base-kcm <Generic.kcm>] [--ime-fd <fd>]
 *
 * `input` (android.hardware.input.IInputManager), the methods the
 * framework's InputManager / InputManagerGlobal call to describe devices:
 *   getVelocityTrackerStrategy  ""  (the default strategy)
 *   getInputDevice(id)          the Java InputDevice parcel of the device
 *   getInputDeviceIds()         the ids the compositor reports
 *   getKeyCharacterMap(layout)  the device key character map (base map with
 *                               the compositor's layout overlay)
 *   registerInputDevicesChangedListener(listener)
 *                               InputManagerGlobal registers one before its
 *                               first device query; listeners get
 *                               onInputDevicesChanged([id, generation, ...])
 *                               when the keyboard layout changes (the
 *                               devices with a key character map get a new
 *                               generation, so the framework reloads them)
 *   setPointerIcon(...)         false: pointer icons are not shown yet
 *   hasKeys(device, sources, keys, exist)
 *                               which keys the compositor sends for the
 *                               device; a negative id is any device
 *   getKeyCodeForKeyLocation(device, key)
 *                               the same key: the compositor's key codes
 *                               are positions, in every layout
 * Every other method is answered as the system server answers one it does
 * not implement (Coverage, ADR 0052): no reply, which the caller's proxy
 * reads as null, 0, false or an empty list. The first call of each is
 * logged by name. So a device has no vibrators, lights, sensors or
 * battery, which is what these methods are asked for.
 *
 * `input_method` (com.android.internal.view.IInputMethodManager):
 *   addClient(client, fallbackConnection, displayId)
 *   startInputOrWindowGainedFocus(...): the editor's IRemoteInputConnection
 *     becomes the target of IME text; the client gets setActive(true) when
 *     its window takes the focus and onStartInputResult with the result
 *     Android's service gives when no Android input method is installed
 *     (ERROR_NO_IME: text comes from the Windows input method through the
 *     compositor, not from an input method process). What the window's
 *     softInputMode says of the on-screen keyboard (soft_input.h) goes to
 *     the client as setImeVisibility, before that: the client asks the
 *     window service for the keyboard (ADR 0271)
 *   getImeTrackerService(): null, no IME request tracker (the framework
 *     then drops its ImeTracker events, as it allows)
 * Every other method is answered the same way as those of `input`: there
 * are no Android input methods, so the lists of them are empty and the
 * current one is null.
 *
 * IME text: with --ime-fd, the descriptor (a socket connected to sysd,
 * ADR 0053) carries the compositor's IME events in its wire format
 * (crates/andruna-compositor/src/wire.rs, kind 3). Each becomes a one-way
 * call on the current input connection, with the parcel the Java proxy of
 * IRemoteInputConnection writes:
 *   Composing -> setComposingText(header, text, newCursorPosition)
 *                (0 when the compositor puts the caret before the text,
 *                else 1: after it)
 *   Commit    -> commitText(header, text, 1)
 *   Finish    -> finishComposingText(header)
 * A Commit whose header sequence is not 0 is acknowledged: after
 * commitText, getTextBeforeCursor(header, 0, 0, future) goes to the same
 * connection, which runs its calls in order on the editor's thread; when
 * the future completes (the editor took the text), a header-only message
 * of kind 0x41 with the same sequence goes back on the descriptor. The
 * compositor holds the key events typed after the text until then, so
 * keys and committed text reach the editor in the order they were typed.
 * Without a connection the acknowledgement goes at once. The ready line
 * says "acks=1".
 * The header's session id is 0: RemoteInputConnectionImpl starts at 0 and
 * moves on only through invalidateInput on a bound input method session,
 * which this service never hands out (the framework then falls back to
 * restartInput, a new connection with session 0).
 * The same descriptor carries kind 0x40 from sysd (no body): the keyboard
 * layout changed and the --kcm file has the new overlay
 * (crates/andruna-sysd/src/input.rs).
 * Text of an app-owned window (ADR 0172) comes as kind 0x42: the header,
 * the uid of the package the window belongs to (u32), then the body of
 * kind 3. It is given only to an input connection that a process of that
 * uid started (the calling uid of startInputOrWindowGainedFocus); any
 * other text is dropped, and a Commit with a sequence is answered with a
 * header-only message of kind 0x44 instead of 0x41. After every
 * startInputOrWindowGainedFocus a header-only message of kind 0x43 tells
 * sysd the uid whose editor has the input connection, in the sequence
 * field (0xFFFFFFFF: none). The ready line says "uid=1"
 * (crates/andruna-sysd/src/ime/channel.rs).
 *
 * Device descriptions: the text andruna_compositor::input::devices::to_config
 * writes. Transaction codes: generated from the .aidl files of the pinned
 * tag (aidl_codes.py).
 */

#include <errno.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/socket.h>
#include <unistd.h>
#include <linux/android/binder.h>

#include <atomic>
#include <fstream>
#include <map>
#include <mutex>
#include <set>
#include <sstream>
#include <string>
#include <thread>
#include <vector>

#include <binder/Binder.h>
#include <binder/IPCThreadState.h>
#include <binder/IServiceManager.h>
#include <binder/Parcel.h>
#include <binder/ProcessState.h>
#include <binder/Status.h>
#include <input/KeyCharacterMap.h>
#include <utils/String16.h>

#include "IInputManager_codes.h"
#include "IInputDevicesChangedListener_codes.h"
#include "IInputMethodClient_codes.h"
#include "IInputMethodManager_codes.h"
#include "IRemoteInputConnection_codes.h"
#include "soft_input.h"

using namespace android;

namespace {

const char16_t* const kInputManager = u"android.hardware.input.IInputManager";
const char16_t* const kImm = u"com.android.internal.view.IInputMethodManager";
const char16_t* const kRic = u"com.android.internal.inputmethod.IRemoteInputConnection";
const char16_t* const kFuture = u"com.android.internal.infra.IAndroidFuture";
// The IME descriptor, for acknowledgements of committed text.
int gImeFd = -1;

// A header-only message of `kind` with `seq` in the sequence field (the
// compositor's wire format: u32 length, u16 kind, u16 version, u32 seq).
void sendHeader(uint8_t kind, uint32_t seq) {
    if (gImeFd < 0) return;
    uint8_t m[12] = {12, 0, 0, 0, kind, 0, 1, 0, 0, 0, 0, 0};
    m[8] = seq & 0xFF;
    m[9] = (seq >> 8) & 0xFF;
    m[10] = (seq >> 16) & 0xFF;
    m[11] = (seq >> 24) & 0xFF;
    send(gImeFd, m, sizeof(m), MSG_DONTWAIT);
}

// Kind 0x41: the editor took the committed text with sequence `seq`.
void sendCommitAck(uint32_t seq) {
    if (seq != 0) sendHeader(0x41, seq);
}

// Kind 0x44: the committed text with sequence `seq` named a uid whose
// editor does not have the input connection; nobody got it.
void sendCommitRefused(uint32_t seq) {
    if (seq != 0) sendHeader(0x44, seq);
}

// Kind 0x43: the uid whose editor has the input connection now.
const uint32_t kNoEditor = 0xFFFFFFFF;
void sendEditor(uint32_t uid) {
    sendHeader(0x43, uid);
}

// The AndroidFuture of a probe call: its complete() (one-way, the first
// call transaction) says the editor ran everything sent before the probe.
class CommitAck : public BBinder {
public:
    explicit CommitAck(uint32_t seq) : mSeq(seq) {}
    const String16& getInterfaceDescriptor() const override { return mDescriptor; }

protected:
    status_t onTransact(uint32_t code, const Parcel& data, Parcel* reply,
                        uint32_t flags) override {
        if (code == IBinder::FIRST_CALL_TRANSACTION) {
            if (!mDone.exchange(true)) sendCommitAck(mSeq);
            return OK;
        }
        return BBinder::onTransact(code, data, reply, flags);
    }

private:
    const uint32_t mSeq;
    std::atomic<bool> mDone{false};
    String16 mDescriptor{kFuture};
};

struct Range {
    int32_t axis, source;
    float min, max, flat, fuzz, resolution;
};

struct Device {
    int32_t id;
    int32_t sources;
    int32_t keyboardType;
    bool hasKcm;
    std::string name;
    std::vector<Range> ranges;
    // The key codes the compositor sends for it.
    std::set<int32_t> keys;
};

std::vector<Device> gDevices;
// The device key character map (base map and overlay) and the generation
// of the devices that use it; replaced when the layout changes.
std::mutex gKcmLock;
std::shared_ptr<KeyCharacterMap> gKcm;
int32_t gKcmGeneration = 1;
const char* gBasePath = "/system/usr/keychars/Generic.kcm";
const char* gOverlayPath = nullptr;

bool loadDevices(const char* path) {
    std::ifstream in(path);
    if (!in) return false;
    std::string line;
    while (std::getline(in, line)) {
        std::istringstream s(line);
        std::string kind;
        s >> kind;
        if (kind == "device") {
            Device d;
            int hasKcm = 0;
            s >> d.id >> d.sources >> d.keyboardType >> hasKcm;
            d.hasKcm = hasKcm != 0;
            std::getline(s, d.name);
            if (!d.name.empty() && d.name[0] == ' ') d.name.erase(0, 1);
            gDevices.push_back(d);
        } else if (kind == "range" && !gDevices.empty()) {
            Range r;
            s >> r.axis >> r.source >> r.min >> r.max >> r.flat >> r.fuzz >> r.resolution;
            gDevices.back().ranges.push_back(r);
        } else if (kind == "keys" && !gDevices.empty()) {
            int32_t key;
            while (s >> key) gDevices.back().keys.insert(key);
        }
    }
    return true;
}

std::string readFile(const char* path) {
    std::ifstream in(path, std::ios::binary);
    std::stringstream b;
    b << in.rdbuf();
    return b.str();
}

const Device* findDevice(int32_t id) {
    for (const Device& d : gDevices) {
        if (d.id == id) return &d;
    }
    return nullptr;
}

std::shared_ptr<KeyCharacterMap> currentKcm(int32_t* generation = nullptr) {
    std::lock_guard<std::mutex> g(gKcmLock);
    if (generation != nullptr) *generation = gKcmGeneration;
    return gKcm;
}

// The base map with the overlay file (if any); null with a message on
// failure.
std::shared_ptr<KeyCharacterMap> loadKcm() {
    auto b = KeyCharacterMap::load(gBasePath, KeyCharacterMap::Format::BASE);
    if (!b.ok()) {
        fprintf(stderr, "andruna_inputd: %s: %s\n", gBasePath, b.error().message().c_str());
        return nullptr;
    }
    std::shared_ptr<KeyCharacterMap> kcm(std::move(*b));
    if (gOverlayPath != nullptr) {
        std::string text = readFile(gOverlayPath);
        auto o = KeyCharacterMap::loadContents(gOverlayPath, text.c_str(),
                                               KeyCharacterMap::Format::OVERLAY);
        if (!o.ok()) {
            fprintf(stderr, "andruna_inputd: %s: %s\n", gOverlayPath,
                    o.error().message().c_str());
            return nullptr;
        }
        kcm->combine(**o);
    }
    return kcm;
}

// android.view.KeyCharacterMap.writeToParcel (nativeWriteToParcel).
void writeKcm(Parcel* p, int32_t deviceId, bool has) {
    p->writeInt32(deviceId);
    std::shared_ptr<KeyCharacterMap> kcm = currentKcm();
    if (!has || !kcm) {
        p->writeBool(false);
        return;
    }
    p->writeBool(true);
    kcm->writeToParcel(p);
}

int32_t generationOf(const Device& d) {
    int32_t gen = 1;
    if (d.hasKcm) currentKcm(&gen);
    return gen;
}

// android.view.InputDevice.writeToParcel.
void writeInputDevice(Parcel* p, const Device& d) {
    writeKcm(p, d.id, d.hasKcm);
    p->writeInt32(d.id);
    p->writeInt32(generationOf(d));  // generation
    p->writeInt32(0);  // controller number
    p->writeString16(String16(d.name.c_str()));
    p->writeInt32(0);  // vendor id
    p->writeInt32(0);  // product id
    p->writeInt32(0);  // device bus
    p->writeString16(String16(("andruna:" + std::to_string(d.id)).c_str()));  // descriptor
    p->writeInt32(0);  // external
    p->writeInt32(d.id < 0 ? 1 : 0);  // virtual
    p->writeInt32(d.sources);
    p->writeInt32(d.keyboardType);
    p->writeString8(nullptr, 0);  // keyboard language tag: none, written as null
    p->writeString8(nullptr, 0);  // keyboard layout type
    p->writeInt32(0);  // vibrator
    p->writeInt32(0);  // microphone
    p->writeInt32(0);  // sensor
    p->writeInt32(0);  // battery
    p->writeInt32(-1); // HostUsiVersion major
    p->writeInt32(-1); // HostUsiVersion minor
    p->writeInt32(-1); // associated display: none
    p->writeInt32(1);  // enabled
    p->writeInt32(static_cast<int32_t>(d.ranges.size()));
    for (const Range& r : d.ranges) {
        p->writeInt32(r.axis);
        p->writeInt32(r.source);
        p->writeFloat(r.min);
        p->writeFloat(r.max);
        p->writeFloat(r.flat);
        p->writeFloat(r.fuzz);
        p->writeFloat(r.resolution);
    }
    p->writeInt32(0);  // view behavior: smooth scroll
    p->writeInt32(-1); // view behavior: primary directional motion axis (none)
}

// A method this service does not implement: no reply, as the system
// server's services answer one (Coverage), so the caller goes on with the
// value its proxy reads from an empty reply. An exception in the reply
// would be thrown in the app.
status_t unanswered(const char* service, const char* method) {
    static std::mutex lock;
    static std::set<std::string> logged;
    const std::string name = std::string(service) + "." + method;
    std::lock_guard<std::mutex> g(lock);
    if (logged.insert(name).second) {
        fprintf(stderr, "andruna_inputd: missing %s (asked by uid %d)\n", name.c_str(),
                static_cast<int>(IPCThreadState::self()->getCallingUid()));
    }
    return UNKNOWN_TRANSACTION;
}

// The most keys one hasKeys call may ask for; Android has a few hundred.
const int32_t kMaxKeys = 1 << 16;

// InputReader::hasKeys: marks in `exists` the keys of the devices that
// match, and says whether one of them has keys at all.
bool hasKeys(int32_t deviceId, uint32_t sourceMask, const std::vector<int32_t>& keyCodes,
             std::vector<bool>* exists) {
    bool any = false;
    for (const Device& d : gDevices) {
        if (deviceId >= 0 && d.id != deviceId) continue;
        // sourcesMatchMask: the class bits do not count.
        if ((static_cast<uint32_t>(d.sources) & sourceMask & ~0xffu) == 0) continue;
        any |= !d.keys.empty();
        for (size_t i = 0; i < keyCodes.size(); i++) {
            if (d.keys.count(keyCodes[i]) != 0) (*exists)[i] = true;
        }
    }
    return any;
}

// IInputDevicesChangedListener objects (one per app process).
std::mutex gListenerLock;
std::vector<sp<IBinder>> gListeners;

class ListenerDeath : public IBinder::DeathRecipient {
public:
    void binderDied(const wp<IBinder>& who) override {
        std::lock_guard<std::mutex> g(gListenerLock);
        for (auto it = gListeners.begin(); it != gListeners.end(); ++it) {
            if (it->get() == who.unsafe_get()) {
                gListeners.erase(it);
                return;
            }
        }
    }
};

// onInputDevicesChanged(int[] deviceIdAndGeneration) to every listener.
void notifyDevicesChanged() {
    std::vector<int32_t> pairs;
    for (const Device& d : gDevices) {
        pairs.push_back(d.id);
        pairs.push_back(generationOf(d));
    }
    std::vector<sp<IBinder>> ls;
    {
        std::lock_guard<std::mutex> g(gListenerLock);
        ls = gListeners;
    }
    for (const sp<IBinder>& l : ls) {
        Parcel data, reply;
        data.writeInterfaceToken(String16(u"android.hardware.input.IInputDevicesChangedListener"));
        data.writeInt32Vector(pairs);
        status_t s = l->transact(input_devices_changed_listener::TRANSACTION_onInputDevicesChanged,
                                 data, &reply, IBinder::FLAG_ONEWAY);
        if (s != OK) fprintf(stderr, "andruna_inputd: onInputDevicesChanged: %d\n", s);
    }
    fprintf(stderr, "andruna_inputd: devices changed, %zu listeners\n", ls.size());
}

// The keyboard layout changed: reload the overlay, new generation.
void reloadLayout() {
    std::shared_ptr<KeyCharacterMap> kcm = loadKcm();
    if (!kcm) return;
    {
        std::lock_guard<std::mutex> g(gKcmLock);
        gKcm = kcm;
        ++gKcmGeneration;
    }
    notifyDevicesChanged();
}

class InputManager : public BBinder {
public:
    const String16& getInterfaceDescriptor() const override { return mDescriptor; }

protected:
    status_t onTransact(uint32_t code, const Parcel& data, Parcel* reply,
                        uint32_t flags) override {
        if (code < FIRST_CALL_TRANSACTION || code > LAST_CALL_TRANSACTION) {
            return BBinder::onTransact(code, data, reply, flags);
        }
        if (!data.enforceInterface(mDescriptor)) return PERMISSION_DENIED;
        using namespace input_manager;
        switch (code) {
            case TRANSACTION_getVelocityTrackerStrategy:
                reply->writeNoException();
                reply->writeString16(String16());
                return OK;
            case TRANSACTION_getInputDevice: {
                const Device* d = findDevice(data.readInt32());
                reply->writeNoException();
                if (d == nullptr) {
                    reply->writeInt32(0);
                } else {
                    reply->writeInt32(1);
                    writeInputDevice(reply, *d);
                }
                return OK;
            }
            case TRANSACTION_getInputDeviceIds: {
                std::vector<int32_t> ids;
                for (const Device& d : gDevices) ids.push_back(d.id);
                reply->writeNoException();
                reply->writeInt32Vector(ids);
                return OK;
            }
            case TRANSACTION_getKeyCharacterMap:
                reply->writeNoException();
                reply->writeInt32(1);
                writeKcm(reply, 1, true);
                return OK;
            case TRANSACTION_registerInputDevicesChangedListener: {
                sp<IBinder> l = data.readStrongBinder();
                if (l == nullptr) {
                    return binder::Status::fromExceptionCode(binder::Status::EX_NULL_POINTER)
                            .writeToParcel(reply);
                }
                l->linkToDeath(mDeath);
                {
                    std::lock_guard<std::mutex> g(gListenerLock);
                    gListeners.push_back(l);
                }
                reply->writeNoException();
                return OK;
            }
            case TRANSACTION_setPointerIcon:
                // Not shown yet: the compositor keeps the arrow.
                reply->writeNoException();
                reply->writeBool(false);
                return OK;
            case TRANSACTION_hasKeys: {
                const int32_t device = data.readInt32();
                const uint32_t sources = data.readUint32();
                std::vector<int32_t> keys;
                data.readInt32Vector(&keys);
                // The caller's boolean[]: only its length is sent, and the
                // reply must have the same.
                const int32_t count = data.readInt32();
                if (count < 0 || static_cast<size_t>(count) < keys.size() || count > kMaxKeys) {
                    return binder::Status::fromExceptionCode(
                                   binder::Status::EX_ILLEGAL_ARGUMENT,
                                   "keyExists must be at least as large as keyCodes")
                            .writeToParcel(reply);
                }
                std::vector<bool> exists(count, false);
                const bool any = hasKeys(device, sources, keys, &exists);
                reply->writeNoException();
                reply->writeBool(any);
                reply->writeInt32(count);
                for (bool e : exists) reply->writeBool(e);
                return OK;
            }
            case TRANSACTION_getKeyCodeForKeyLocation: {
                const Device* d = findDevice(data.readInt32());
                const int32_t key = data.readInt32();
                reply->writeNoException();
                reply->writeInt32(d != nullptr && d->hasKcm && key > 0 ? key : 0);
                return OK;
            }
            default:
                return unanswered("input", method_name(code));
        }
    }

private:
    String16 mDescriptor{kInputManager};
    sp<ListenerDeath> mDeath = sp<ListenerDeath>::make();
};

// The editor that gets IME text.
std::mutex gImeLock;
sp<IBinder> gConnection;
// The uid of the process that started input with gConnection.
uint32_t gConnectionUid = kNoEditor;
// The client (IInputMethodClient) of the focused window.
sp<IBinder> gActiveClient;
// The window (its token) that started input last.
sp<IBinder> gFocusedWindow;
const int32_t gSessionId = 0;

const char16_t* const kClient = u"com.android.internal.inputmethod.IInputMethodClient";

// IInputMethodClient.setActive(active, fullscreen), one-way.
void setClientActive(const sp<IBinder>& client, bool active) {
    Parcel data, reply;
    data.writeInterfaceToken(String16(kClient));
    data.writeBool(active);
    data.writeBool(false);  // fullscreen
    client->transact(input_method_client::TRANSACTION_setActive, data, &reply,
                     IBinder::FLAG_ONEWAY);
}

// IInputMethodClient.setImeVisibility(visible, statsToken), one-way: the
// client's window asks for WindowInsets.Type.ime(), or not any more.
void setImeVisibility(const sp<IBinder>& client, bool visible) {
    Parcel data, reply;
    data.writeInterfaceToken(String16(kClient));
    data.writeBool(visible);
    data.writeInt32(0);  // ImeTracker.Token: null
    client->transact(input_method_client::TRANSACTION_setImeVisibility, data, &reply,
                     IBinder::FLAG_ONEWAY);
}

// IInputMethodClient.onStartInputResult(InputBindResult, startInputSeq),
// one-way, with InputBindResult.NO_IME (ResultCode.ERROR_NO_IME, no
// session, no channel, no id, sequence -1).
void sendStartInputResult(const sp<IBinder>& client, int32_t startInputSeq) {
    Parcel data, reply;
    data.writeInterfaceToken(String16(kClient));
    data.writeInt32(1);               // non-null
    data.writeInt32(6);               // result: ERROR_NO_IME
    data.writeStrongBinder(nullptr);  // method
    data.writeInt32(-1);              // accessibility sessions: none
    data.writeInt32(0);               // channel: none
    data.writeString8(nullptr, 0);    // id: null
    data.writeInt32(-1);              // sequence
    data.writeBool(false);            // isInputMethodSuppressingSpellChecker
    data.writeInt32(startInputSeq);
    client->transact(input_method_client::TRANSACTION_onStartInputResult, data, &reply,
                     IBinder::FLAG_ONEWAY);
}

class InputMethodManager : public BBinder {
public:
    const String16& getInterfaceDescriptor() const override { return mDescriptor; }

protected:
    status_t onTransact(uint32_t code, const Parcel& data, Parcel* reply,
                        uint32_t flags) override {
        if (code < FIRST_CALL_TRANSACTION || code > LAST_CALL_TRANSACTION) {
            return BBinder::onTransact(code, data, reply, flags);
        }
        if (!data.enforceInterface(mDescriptor)) return PERMISSION_DENIED;
        using namespace input_method_manager;
        switch (code) {
            case TRANSACTION_addClient: {
                sp<IBinder> client = data.readStrongBinder();
                sp<IBinder> fallback = data.readStrongBinder();
                int32_t display = data.readInt32();
                fprintf(stderr, "andruna_inputd: addClient display=%d\n", display);
                (void)client;
                (void)fallback;
                reply->writeNoException();
                return OK;
            }
            case TRANSACTION_startInputOrWindowGainedFocus:
                startInput(data);
                reply->writeNoException();
                return OK;
            case TRANSACTION_getImeTrackerService:
                // No IME request tracker: null, which the framework's
                // IInputMethodManagerGlobalInvoker takes as "do not track"
                // (each ImeTracker event is then dropped on the client).
                reply->writeNoException();
                reply->writeStrongBinder(nullptr);
                return OK;
            default:
                return unanswered("input_method", method_name(code));
        }
    }

private:
    // The arguments end with a fixed tail after the EditorInfo:
    //   inputConnection, accessibility connection, computer control
    //   connection (binder objects, written also when null),
    //   targetSdkVersion, userId, the typed ResultReceiver (int 1 and a
    //   binder object, or int 0), imeRequestedVisible, startInputSeq.
    // So the input connection is found from the end, and the EditorInfo
    // (variable length) is not parsed yet.
    void startInput(const Parcel& data) {
        // A binder in a parcel: the flat object and libbinder's stability
        // level (an int32) after it.
        const size_t fbo = sizeof(flat_binder_object) + 4;
        const size_t end = data.dataSize();
        const size_t start = data.dataPosition();
        data.readInt32();  // startInputReason
        sp<IBinder> client;
        data.readNullableStrongBinder(&client);
        sp<IBinder> windowToken;
        data.readNullableStrongBinder(&windowToken);
        soft_input::Start soft{};
        soft.startInputFlags = data.readInt32();
        soft.softInputMode = data.readInt32();
        soft.windowFlags = data.readInt32();
        bool tailRead = false;
        int32_t startInputSeq = 0;
        if (end >= start + 4) {
            data.setDataPosition(end - 4);
            startInputSeq = data.readInt32();
        }
        sp<IBinder> conn;
        if (end >= start + 3 * fbo + 5 * 4) {
            // A non-null ResultReceiver: a registered object 8 bytes before
            // the end (null objects are not registered, a receiver's binder
            // never is null).
            bool hasReceiver = false;
            if (end >= start + 4 * fbo + 6 * 4) {
                data.setDataPosition(end - 8 - fbo);  // the object starts there
                hasReceiver = data.readObject(true) != nullptr;
            }
            size_t tail = 3 * fbo + 2 * 4 + (hasReceiver ? 4 + fbo : 4) + 2 * 4;
            data.setDataPosition(end - tail);
            data.readNullableStrongBinder(&conn);
            data.setDataPosition(end - tail + 3 * fbo);
            soft.targetSdkVersion = data.readInt32();
            data.setDataPosition(end - 8);
            soft.requestedVisible = data.readInt32() != 0;
            tailRead = true;
        }
        data.setDataPosition(start);
        // Text that names a uid goes only to a connection of that uid.
        const uint32_t uid = static_cast<uint32_t>(IPCThreadState::self()->getCallingUid());
        bool focusChanged = false;
        soft_input::Do keyboard = soft_input::Do::kNothing;
        {
            std::lock_guard<std::mutex> g(gImeLock);
            gConnection = conn;
            gConnectionUid = conn != nullptr ? uid : kNoEditor;
            // Under the lock, so the reports reach sysd in the order the
            // connections changed (the send never waits).
            sendEditor(gConnectionUid);
            if (client != nullptr && windowToken != nullptr && gActiveClient != client) {
                gActiveClient = client;
                focusChanged = true;
            }
            if (client != nullptr && windowToken != nullptr && tailRead) {
                soft.windowChanged = gFocusedWindow != windowToken;
                gFocusedWindow = windowToken;
                keyboard = soft_input::decide(soft);
            }
        }
        fprintf(stderr, "andruna_inputd: startInput connection=%s uid=%u seq=%d\n",
                conn ? "set" : "none", uid, startInputSeq);
        if (client == nullptr) return;
        if (focusChanged) setClientActive(client, true);
        if (keyboard != soft_input::Do::kNothing) {
            setImeVisibility(client, keyboard == soft_input::Do::kShow);
        }
        sendStartInputResult(client, startInputSeq);
    }

    String16 mDescriptor{kImm};
};

// IRemoteInputConnection calls, as the Java proxy writes them.
void writeHeader(Parcel* p) {
    p->writeInterfaceToken(String16(kRic));
    p->writeInt32(1);  // InputConnectionCommandHeader, non-null
    p->writeInt32(gSessionId);
}

void writeCharSequence(Parcel* p, const std::string& utf8) {
    p->writeInt32(1);  // non-null
    p->writeInt32(1);  // TextUtils: a plain string
    p->writeString8(utf8.c_str(), utf8.size());
}

// The input connection for one IME message: the current one, or with
// `forUid` only the one a process of `uid` started (else null).
sp<IBinder> connectionFor(bool forUid, uint32_t uid) {
    std::lock_guard<std::mutex> g(gImeLock);
    if (forUid && gConnectionUid != uid) return nullptr;
    return gConnection;
}

void imeCall(const sp<IBinder>& conn, uint32_t code, const std::string* text,
             int32_t newCursorPosition = 1) {
    if (conn == nullptr) {
        fprintf(stderr, "andruna_inputd: IME text without an input connection\n");
        return;
    }
    Parcel data, reply;
    writeHeader(&data);
    if (text != nullptr) {
        writeCharSequence(&data, *text);
        data.writeInt32(newCursorPosition);
    }
    status_t s = conn->transact(code, data, &reply, IBinder::FLAG_ONEWAY);
    if (s != OK) fprintf(stderr, "andruna_inputd: IME call %u failed: %d\n", code, s);
}

// getTextBeforeCursor(header, 0, 0, future) after a commit: its future
// completes once the editor's thread ran the commit (see the file comment).
void probeCommit(const sp<IBinder>& conn, uint32_t seq) {
    if (seq == 0) return;
    if (conn == nullptr) {
        sendCommitAck(seq);
        return;
    }
    Parcel data, reply;
    writeHeader(&data);
    data.writeInt32(0);  // length
    data.writeInt32(0);  // flags
    data.writeInt32(1);  // AndroidFuture, non-null
    data.writeBool(false);  // not done: the completion comes through the binder
    data.writeStrongBinder(sp<CommitAck>::make(seq));
    status_t st = conn->transact(remote_input_connection::TRANSACTION_getTextBeforeCursor, data,
                                 &reply, IBinder::FLAG_ONEWAY);
    if (st != OK) {
        fprintf(stderr, "andruna_inputd: commit probe failed: %d\n", st);
        sendCommitAck(seq);
    }
}

uint32_t rd32(const uint8_t* p) {
    return p[0] | (p[1] << 8) | (p[2] << 16) | (static_cast<uint32_t>(p[3]) << 24);
}

// The compositor's IME events (wire.rs: header u32 length, u16 kind,
// u16 version, u32 seq; kind 3: u8 op, i32 cursor, i32 target start,
// i32 target end, u32 n, n bytes UTF-8).
void imeLoop(int fd) {
    std::vector<uint8_t> buf(70000);
    for (;;) {
        ssize_t n = recv(fd, buf.data(), buf.size(), 0);
        if (n <= 0) {
            fprintf(stderr, "andruna_inputd: IME channel closed\n");
            return;
        }
        if (n < 12) continue;
        const uint8_t* b = buf.data();
        uint32_t len = rd32(b);
        uint16_t kind = b[4] | (b[5] << 8);
        if (len != static_cast<uint32_t>(n)) continue;
        if (kind == 0x40) {
            reloadLayout();
            continue;
        }
        // Kind 3 is text of one of sysd's own task windows. Kind 0x42 is
        // text of an app-owned window: the uid of its package comes
        // before the body.
        const bool forUid = kind == 0x42;
        if (kind != 3 && !forUid) continue;
        const size_t head = forUid ? 16 : 12;
        const size_t size = static_cast<size_t>(n);
        if (size < head + 17) continue;
        const uint32_t seq = rd32(b + 8);
        const uint32_t uid = forUid ? rd32(b + 12) : kNoEditor;
        const uint8_t* body = b + head;
        uint8_t op = body[0];
        int32_t cursor = static_cast<int32_t>(rd32(body + 1));
        uint32_t tn = rd32(body + 13);
        if (tn > size - head - 17) continue;
        std::string text(reinterpret_cast<const char*>(body + 17), tn);
        // One connection for the whole message, so the text and the probe
        // of a commit go to the same editor.
        sp<IBinder> conn = connectionFor(forUid, uid);
        if (forUid && conn == nullptr) {
            // Never the text.
            fprintf(stderr, "andruna_inputd: IME text of uid %u dropped: no editor of that uid\n",
                    uid);
            if (op == 2) sendCommitRefused(seq);
            continue;
        }
        using namespace remote_input_connection;
        switch (op) {
            case 1:
                // The caret before the composition: 0, else after it (a
                // caret inside it needs the editor's absolute offsets, a
                // setSelection).
                imeCall(conn, TRANSACTION_setComposingText, &text,
                        cursor == 0 && tn > 0 ? 0 : 1);
                break;
            case 2:
                imeCall(conn, TRANSACTION_commitText, &text);
                probeCommit(conn, seq);
                break;
            case 3:
                imeCall(conn, TRANSACTION_finishComposingText, nullptr);
                break;
        }
    }
}

} // namespace

int main(int argc, char** argv) {
    const char* devices = nullptr;
    int imeFd = -1;
    for (int i = 1; i + 1 < argc; i += 2) {
        if (!strcmp(argv[i], "--devices")) devices = argv[i + 1];
        else if (!strcmp(argv[i], "--kcm")) gOverlayPath = argv[i + 1];
        else if (!strcmp(argv[i], "--base-kcm")) gBasePath = argv[i + 1];
        else if (!strcmp(argv[i], "--ime-fd")) imeFd = atoi(argv[i + 1]);
    }
    if (devices == nullptr || !loadDevices(devices)) {
        fprintf(stderr, "andruna_inputd: no device descriptions (--devices)\n");
        return 2;
    }
    gKcm = loadKcm();
    if (!gKcm) return 2;
    // Before the services exist: the first startInput reports its editor.
    gImeFd = imeFd;

    sp<ProcessState> ps = ProcessState::self();
    ps->setThreadPoolMaxThreadCount(4);
    ps->startThreadPool();
    sp<IServiceManager> sm = defaultServiceManager();
    if (sm->addService(String16("input"), sp<InputManager>::make()) != OK ||
        sm->addService(String16("input_method"), sp<InputMethodManager>::make()) != OK) {
        fprintf(stderr, "andruna_inputd: addService failed\n");
        return 1;
    }
    printf("INPUTD_READY devices=%zu acks=1 uid=1\n", gDevices.size());
    fflush(stdout);
    if (imeFd >= 0) {
        std::thread(imeLoop, imeFd).detach();
    }
    IPCThreadState::self()->joinThreadPool();
    return 0;
}
