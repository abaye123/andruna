// Andruna: the host's media extractor, codecs and codec list for guest
// code (ADR 0150), on Windows Media Foundation and the decoders in the
// process.
//
// Implemented by andruna-media (crates/andruna-media/src/host_codec.rs),
// bound by andruna-linker from its host table, declared weak like the
// audio functions (andruna_audio.h): check andruna_codec_available().
// Errors are negative Linux errno values.
//
// Formats (MediaFormat) are flat byte strings of entries:
//   type:u8 key_len:u16le key value_len:u32le value
// with type 1 int32, 2 int64, 3 float, 4 string (UTF-8), 5 bytes, all
// little-endian.
//
// The extractor reads the app's source through the guest thread that
// calls it: andruna_extractor_call() and andruna_extractor_supply() return
// ANDRUNA_MEDIA_READ with a read request in `io` until the operation is
// done; the caller reads `io->length` bytes at `io->offset` from its
// source and hands them to andruna_extractor_supply() (fewer at the end,
// a negative errno when the read fails). Host threads never call guest
// code.

#pragma once

#include <stdint.h>

#ifdef __cplusplus
extern "C" {
#endif

#define ANDRUNA_MEDIA_READ 1

#define ANDRUNA_FORMAT_INT 1
#define ANDRUNA_FORMAT_LONG 2
#define ANDRUNA_FORMAT_FLOAT 3
#define ANDRUNA_FORMAT_STRING 4
#define ANDRUNA_FORMAT_BYTES 5

// andruna_extractor_call ops
#define ANDRUNA_EXTRACTOR_OPEN 0u
#define ANDRUNA_EXTRACTOR_SELECT 1u    // arg: track
#define ANDRUNA_EXTRACTOR_UNSELECT 2u  // arg: track
#define ANDRUNA_EXTRACTOR_SEEK 3u      // arg: time in microseconds
#define ANDRUNA_EXTRACTOR_ADVANCE 4u
#define ANDRUNA_EXTRACTOR_PEEK 5u      // reads the current sample if needed
// For MediaMetadataRetriever (ADR 0277). The selection and the place of the
// extractor are other ones after a picture.
#define ANDRUNA_EXTRACTOR_METADATA 6u     // what the file says of itself
#define ANDRUNA_EXTRACTOR_PICTURE 8u      // + OPTION_*; arg: time in microseconds
#define ANDRUNA_EXTRACTOR_NTH_PICTURE 12u // arg: the picture's number, from 0

// andruna_extractor_format tracks that are none
#define ANDRUNA_TRACK_FILE (-1)
#define ANDRUNA_TRACK_METADATA (-2)  // after METADATA: strings by METADATA_KEY_*
                                     // in decimal, and "picture", bytes
#define ANDRUNA_TRACK_PICTURE (-3)   // after a picture: width, height, time-us

// andruna_codec_create flags
#define ANDRUNA_CODEC_BY_NAME 1u
#define ANDRUNA_CODEC_ENCODER 2u

// MediaCodec.BUFFER_FLAG_*
#define ANDRUNA_CODEC_FLAG_KEY_FRAME 1u
#define ANDRUNA_CODEC_FLAG_CODEC_CONFIG 2u
#define ANDRUNA_CODEC_FLAG_END_OF_STREAM 4u

// andruna_codec_dequeue results
#define ANDRUNA_CODEC_NONE 0
#define ANDRUNA_CODEC_BUFFER 1
#define ANDRUNA_CODEC_FORMAT_CHANGED 2

// andruna_nv12.flags
#define ANDRUNA_NV12_BT709 1u
#define ANDRUNA_NV12_FULL_RANGE 2u

struct andruna_media_io {
    uint32_t size;
    uint32_t length;
    uint64_t offset;
};

struct andruna_media_sample {
    uint32_t size;
    int32_t track;     // -1 at the end
    int64_t time_us;
    int32_t flags;     // MediaExtractor.SAMPLE_FLAG_*
    uint32_t reserved;
    uint64_t bytes;
};

struct andruna_codec_info {
    uint32_t size;
    uint32_t flags;    // MediaCodecInfo's attribute flags
    uint32_t video;
    uint32_t profile_count;
    char name[64];
    char mime[32];
    int32_t profiles[16][2];  // (profile, level)
};

struct andruna_codec_buffer {
    uint32_t size;
    uint32_t flags;    // ANDRUNA_CODEC_FLAG_*
    int64_t time_us;
    uint32_t bytes;
    uint32_t reserved;
};

struct andruna_nv12 {
    uint32_t size;
    uint32_t width;
    uint32_t height;
    uint32_t stride;
    uint32_t slice_height;
    uint32_t flags;
};

// A picture of a graphic buffer.
struct andruna_rgb {
    uint32_t size;
    uint32_t width;
    uint32_t height;
    uint32_t stride;     // bytes of a row
    uint32_t format;     // HAL_PIXEL_FORMAT_*
    uint32_t transform;  // NATIVE_WINDOW_TRANSFORM_*
};

#if defined(__cplusplus) && __cplusplus >= 201103L
static_assert(sizeof(struct andruna_rgb) == 24, "andruna_rgb");
static_assert(sizeof(struct andruna_media_io) == 16, "andruna_media_io");
static_assert(sizeof(struct andruna_media_sample) == 32, "andruna_media_sample");
static_assert(__builtin_offsetof(struct andruna_media_sample, bytes) == 24, "bytes");
static_assert(sizeof(struct andruna_codec_info) == 240, "andruna_codec_info");
static_assert(__builtin_offsetof(struct andruna_codec_info, profiles) == 112, "profiles");
static_assert(sizeof(struct andruna_codec_buffer) == 24, "andruna_codec_buffer");
static_assert(sizeof(struct andruna_nv12) == 24, "andruna_nv12");
#endif

#define ANDRUNA_CODEC_WEAK __attribute__((weak))

// A source of `length` bytes; nothing is read until OPEN.
ANDRUNA_CODEC_WEAK int32_t andruna_extractor_create(int64_t length, uint64_t* handle);
// 0, ANDRUNA_MEDIA_READ (serve `io`), or a negative errno (OPEN:
// -EOPNOTSUPP for a container Windows has no reader for, -EINVAL for data
// that is no media).
ANDRUNA_CODEC_WEAK int32_t andruna_extractor_call(uint64_t handle, uint32_t op, int64_t arg,
                                                  struct andruna_media_io* io);
ANDRUNA_CODEC_WEAK int32_t andruna_extractor_supply(uint64_t handle, const void* data,
                                                    int64_t bytes, struct andruna_media_io* io);
ANDRUNA_CODEC_WEAK int32_t andruna_extractor_track_count(uint64_t handle);
// The track's format (or that of an ANDRUNA_TRACK_*); returns its length,
// copies it when it fits in `cap`.
ANDRUNA_CODEC_WEAK int32_t andruna_extractor_format(uint64_t handle, int32_t track, uint8_t* out,
                                                    uint32_t cap);
// 0 and the current sample, or 1 at the end (track -1).
ANDRUNA_CODEC_WEAK int32_t andruna_extractor_sample(uint64_t handle,
                                                    struct andruna_media_sample* sample);
// Copies the current sample: its length, -ENOSPC, or -ENODATA at the end.
ANDRUNA_CODEC_WEAK int64_t andruna_extractor_sample_data(uint64_t handle, void* dst, uint64_t cap);
// Copies the picture decoded last, rows of R, G, B, A: its length, -ENOSPC,
// or -ENODATA when there is none. The host frees it then.
ANDRUNA_CODEC_WEAK int64_t andruna_extractor_picture(uint64_t handle, void* dst, uint64_t cap);
ANDRUNA_CODEC_WEAK int32_t andruna_extractor_close(uint64_t handle);

// The decoders and encoders of this PC (MediaCodecList).
ANDRUNA_CODEC_WEAK int32_t andruna_codec_count(void);
ANDRUNA_CODEC_WEAK int32_t andruna_codec_info(int32_t index, struct andruna_codec_info* out);
// Capability details (string values) as a format.
ANDRUNA_CODEC_WEAK int32_t andruna_codec_caps(int32_t index, uint8_t* out, uint32_t cap);

// -ENOENT: no codec has the name or decodes the type; -EIO: it cannot be
// made now.
ANDRUNA_CODEC_WEAK int32_t andruna_codec_create(const char* name_or_type, uint32_t flags,
                                                uint64_t* handle);
ANDRUNA_CODEC_WEAK int32_t andruna_codec_name(uint64_t handle, char* out, uint32_t cap);
// -EINVAL: the format lacks what the decoder needs; -EOPNOTSUPP: a
// variant the decoder does not take.
ANDRUNA_CODEC_WEAK int32_t andruna_codec_configure(uint64_t handle, const uint8_t* format,
                                                   uint32_t bytes);
// input != 0: the input format; otherwise the output format.
ANDRUNA_CODEC_WEAK int32_t andruna_codec_format(uint64_t handle, int32_t input, uint8_t* out,
                                                uint32_t cap);
// Queues one input buffer (decoded in order on the codec's thread);
// returns the inputs not yet decoded.
ANDRUNA_CODEC_WEAK int32_t andruna_codec_queue(uint64_t handle, const void* data, uint32_t bytes,
                                               int64_t time_us, uint32_t flags);
// ANDRUNA_CODEC_BUFFER (copied to `dst`), ANDRUNA_CODEC_FORMAT_CHANGED,
// ANDRUNA_CODEC_NONE after `timeout_us`, -ENOSPC when it does not fit
// (`b->bytes` says how much it needs), another negative errno on an error.
// A decoder's video buffers are NV12 (layout in the output format), its
// audio buffers interleaved 16-bit PCM; an encoder takes those (video as
// its input format says).
ANDRUNA_CODEC_WEAK int32_t andruna_codec_dequeue(uint64_t handle, void* dst, uint32_t cap,
                                                 int64_t timeout_us,
                                                 struct andruna_codec_buffer* b);
ANDRUNA_CODEC_WEAK int32_t andruna_codec_status(uint64_t handle, uint32_t* pending,
                                                uint32_t* ready);
ANDRUNA_CODEC_WEAK int32_t andruna_codec_flush(uint64_t handle);
// MediaCodec.setParameters (request-sync, video-bitrate), after the inputs
// already queued.
ANDRUNA_CODEC_WEAK int32_t andruna_codec_parameters(uint64_t handle, const uint8_t* format,
                                                    uint32_t bytes);
ANDRUNA_CODEC_WEAK int32_t andruna_codec_close(uint64_t handle);

// The rectangle (x, y, w, h) of an NV12 frame as RGBA rows of
// `dst_stride` pixels.
ANDRUNA_CODEC_WEAK int32_t andruna_media_nv12_to_rgba(const void* src, uint64_t bytes,
                                                      const struct andruna_nv12* layout,
                                                      uint32_t x, uint32_t y, uint32_t w,
                                                      uint32_t h, void* dst,
                                                      uint32_t dst_stride);
// The other way, for an encoder: scaled to `out` when the sizes differ.
// -EOPNOTSUPP for a format it does not read.
ANDRUNA_CODEC_WEAK int32_t andruna_media_rgb_to_nv12(const void* src, const struct andruna_rgb* in,
                                                     void* dst, uint64_t bytes,
                                                     const struct andruna_nv12* out);

static inline int andruna_codec_available(void) {
    return andruna_codec_create != 0 && andruna_extractor_create != 0;
}

#ifdef __cplusplus
}
#endif
