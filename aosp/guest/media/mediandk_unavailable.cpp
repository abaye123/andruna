// Andruna: the parts of libmediandk.so that have nothing behind them yet
// (ADR 0198, docs/plan/quality-debt.md): DRM plugins and writing media
// files. Their functions answer as AOSP's do on a device without a DRM
// plugin for the scheme, and AMEDIA_ERROR_UNSUPPORTED for tracks of a
// muxer.

#include <fcntl.h>

#include <media/NdkMediaCrypto.h>
#include <media/NdkMediaDrm.h>
#include <media/NdkMediaMuxer.h>

extern "C" {

// ---------------------------------------------------------------------
// AMediaCrypto

bool AMediaCrypto_isCryptoSchemeSupported(const AMediaUUID) { return false; }
bool AMediaCrypto_requiresSecureDecoderComponent(const char*) { return false; }
AMediaCrypto* AMediaCrypto_new(const AMediaUUID, const void*, size_t) { return nullptr; }
void AMediaCrypto_delete(AMediaCrypto*) {}

// ---------------------------------------------------------------------
// AMediaDrm: no scheme is supported, so no object is made and every other
// function is called without one.

bool AMediaDrm_isCryptoSchemeSupported(const uint8_t*, const char*) { return false; }
AMediaDrm* AMediaDrm_createByUUID(const uint8_t*) { return nullptr; }
void AMediaDrm_release(AMediaDrm*) {}

#define NO_DRM(name, ...) \
    media_status_t name(AMediaDrm* __VA_OPT__(, ) __VA_ARGS__) { return AMEDIA_ERROR_INVALID_OBJECT; }

NO_DRM(AMediaDrm_setOnEventListener, AMediaDrmEventListener)
NO_DRM(AMediaDrm_setOnExpirationUpdateListener, AMediaDrmExpirationUpdateListener)
NO_DRM(AMediaDrm_setOnKeysChangeListener, AMediaDrmKeysChangeListener)
NO_DRM(AMediaDrm_openSession, AMediaDrmSessionId*)
NO_DRM(AMediaDrm_closeSession, const AMediaDrmSessionId*)
NO_DRM(AMediaDrm_getKeyRequest, const AMediaDrmScope*, const uint8_t*, size_t, const char*,
       AMediaDrmKeyType, const AMediaDrmKeyValue*, size_t, const uint8_t**, size_t*)
NO_DRM(AMediaDrm_getKeyRequestWithDefaultUrlAndType, const AMediaDrmScope*, const uint8_t*, size_t,
       const char*, AMediaDrmKeyType, const AMediaDrmKeyValue*, size_t, const uint8_t**, size_t*,
       const char**, AMediaDrmKeyRequestType*)
NO_DRM(AMediaDrm_provideKeyResponse, const AMediaDrmScope*, const uint8_t*, size_t,
       AMediaDrmKeySetId*)
NO_DRM(AMediaDrm_restoreKeys, const AMediaDrmSessionId*, const AMediaDrmKeySetId*)
NO_DRM(AMediaDrm_removeKeys, const AMediaDrmSessionId*)
NO_DRM(AMediaDrm_queryKeyStatus, const AMediaDrmSessionId*, AMediaDrmKeyValue*, size_t*)
NO_DRM(AMediaDrm_getProvisionRequest, const uint8_t**, size_t*, const char**)
NO_DRM(AMediaDrm_provideProvisionResponse, const uint8_t*, size_t)
NO_DRM(AMediaDrm_getSecureStops, AMediaDrmSecureStop*, size_t*)
NO_DRM(AMediaDrm_releaseSecureStops, const AMediaDrmSecureStop*)
NO_DRM(AMediaDrm_getPropertyString, const char*, const char**)
NO_DRM(AMediaDrm_getPropertyByteArray, const char*, AMediaDrmByteArray*)
NO_DRM(AMediaDrm_setPropertyString, const char*, const char*)
NO_DRM(AMediaDrm_setPropertyByteArray, const char*, const uint8_t*, size_t)
NO_DRM(AMediaDrm_encrypt, const AMediaDrmSessionId*, const char*, uint8_t*, uint8_t*,
       const uint8_t*, uint8_t*, size_t)
NO_DRM(AMediaDrm_decrypt, const AMediaDrmSessionId*, const char*, uint8_t*, uint8_t*,
       const uint8_t*, uint8_t*, size_t)
NO_DRM(AMediaDrm_sign, const AMediaDrmSessionId*, const char*, uint8_t*, uint8_t*, size_t, uint8_t*,
       size_t*)
NO_DRM(AMediaDrm_verify, const AMediaDrmSessionId*, const char*, uint8_t*, const uint8_t*, size_t,
       const uint8_t*, size_t)
#undef NO_DRM

// ---------------------------------------------------------------------
// AMediaMuxer: an object can be made, as on Android for any writable file,
// but it takes no track, so nothing is ever written.

struct AMediaMuxer {};

AMediaMuxer* AMediaMuxer_new(int fd, OutputFormat format) {
    if (fcntl(fd, F_GETFD) < 0) return nullptr;
    if (format < AMEDIAMUXER_OUTPUT_FORMAT_MPEG_4 || format > AMEDIAMUXER_OUTPUT_FORMAT_OGG) {
        return nullptr;
    }
    return new AMediaMuxer();
}
AMediaMuxer* AMediaMuxer_append(int, AppendMode) { return nullptr; }
media_status_t AMediaMuxer_delete(AMediaMuxer* muxer) {
    delete muxer;
    return AMEDIA_OK;
}
media_status_t AMediaMuxer_setLocation(AMediaMuxer*, float, float) { return AMEDIA_OK; }
media_status_t AMediaMuxer_setOrientationHint(AMediaMuxer*, int) { return AMEDIA_OK; }
ssize_t AMediaMuxer_addTrack(AMediaMuxer*, const AMediaFormat*) { return AMEDIA_ERROR_UNSUPPORTED; }
// Without a track: the wrong state, as on Android.
media_status_t AMediaMuxer_start(AMediaMuxer*) { return AMEDIA_ERROR_INVALID_OPERATION; }
media_status_t AMediaMuxer_stop(AMediaMuxer*) { return AMEDIA_ERROR_INVALID_OPERATION; }
media_status_t AMediaMuxer_writeSampleData(AMediaMuxer*, size_t, const uint8_t*,
                                           const AMediaCodecBufferInfo*) {
    return AMEDIA_ERROR_INVALID_OPERATION;
}
ssize_t AMediaMuxer_getTrackCount(AMediaMuxer*) { return 0; }
AMediaFormat* AMediaMuxer_getTrackFormat(AMediaMuxer*, size_t) { return nullptr; }

}  // extern "C"
