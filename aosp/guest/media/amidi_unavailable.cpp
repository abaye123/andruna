// Andruna: libamidi.so on a device without MIDI (ADR 0198). There is no
// MIDI service (FEATURE_MIDI is absent), so an app never holds an
// android.media.midi.MidiDevice: AMidiDevice_fromJava refuses whatever
// object it gets, and the other functions refuse the null device or port.

#include <amidi/AMidi.h>

media_status_t AMidiDevice_fromJava(JNIEnv*, jobject, AMidiDevice** outDevice) {
    if (outDevice != nullptr) {
        *outDevice = nullptr;
    }
    return AMEDIA_ERROR_INVALID_OBJECT;
}

media_status_t AMidiDevice_release(const AMidiDevice*) {
    return AMEDIA_ERROR_INVALID_PARAMETER;
}

int32_t AMidiDevice_getType(const AMidiDevice*) {
    return AMEDIA_ERROR_INVALID_PARAMETER;
}

ssize_t AMidiDevice_getNumInputPorts(const AMidiDevice*) {
    return AMEDIA_ERROR_INVALID_PARAMETER;
}

ssize_t AMidiDevice_getNumOutputPorts(const AMidiDevice*) {
    return AMEDIA_ERROR_INVALID_PARAMETER;
}

AMidiDevice_Protocol AMidiDevice_getDefaultProtocol(const AMidiDevice*) {
    return AMIDI_DEVICE_PROTOCOL_UNKNOWN;
}

media_status_t AMidiOutputPort_open(const AMidiDevice*, int32_t, AMidiOutputPort** outPort) {
    if (outPort != nullptr) {
        *outPort = nullptr;
    }
    return AMEDIA_ERROR_INVALID_PARAMETER;
}

void AMidiOutputPort_close(const AMidiOutputPort*) {}

ssize_t AMidiOutputPort_receive(const AMidiOutputPort*, int32_t*, uint8_t*, size_t, size_t*,
                                int64_t*) {
    return AMEDIA_ERROR_INVALID_PARAMETER;
}

media_status_t AMidiInputPort_open(const AMidiDevice*, int32_t, AMidiInputPort** outPort) {
    if (outPort != nullptr) {
        *outPort = nullptr;
    }
    return AMEDIA_ERROR_INVALID_PARAMETER;
}

ssize_t AMidiInputPort_send(const AMidiInputPort*, const uint8_t*, size_t) {
    return AMEDIA_ERROR_INVALID_PARAMETER;
}

ssize_t AMidiInputPort_sendWithTimestamp(const AMidiInputPort*, const uint8_t*, size_t, int64_t) {
    return AMEDIA_ERROR_INVALID_PARAMETER;
}

media_status_t AMidiInputPort_sendFlush(const AMidiInputPort*) {
    return AMEDIA_ERROR_INVALID_PARAMETER;
}

void AMidiInputPort_close(const AMidiInputPort*) {}
