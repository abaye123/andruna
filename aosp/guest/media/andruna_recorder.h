// Andruna: the host's MediaRecorder for guest code (ADR 0176): the default
// microphone, captured by sysd after the package's RECORD_AUDIO check
// (ADR 0134), encoded by Windows Media Foundation into an AAC (MPEG-4,
// 3GPP, ADTS) or AMR-NB (3GPP, raw AMR) file. The guest takes the file's
// writes while it is recorded and does them on the app's file descriptor
// (ADR 0235).
//
// Implemented by andruna-media (crates/andruna-media/src/host_recorder.rs),
// bound by andruna-linker from its host table, declared weak like the
// audio functions (andruna_audio.h): check andruna_recorder_available().
// Errors are negative Linux errno values.

#pragma once

#include <stdint.h>

#ifdef __cplusplus
extern "C" {
#endif

// andruna_recorder_event results besides errors.
#define ANDRUNA_RECORDER_INFO_MAX_DURATION 800
#define ANDRUNA_RECORDER_INFO_MAX_FILESIZE 801

struct andruna_recorder_config {
    uint32_t size;
    uint32_t output_format;    // MediaRecorder.OutputFormat
    uint32_t audio_encoder;    // MediaRecorder.AudioEncoder
    uint32_t sample_rate;      // 0: not set
    uint32_t channels;         // 0: not set
    uint32_t bit_rate;         // 0: not set
    int64_t max_duration_ms;   // <= 0: none
    int64_t max_file_bytes;    // <= 0: none
    uint32_t video;            // 1: the file has a video track (MPEG-4, 3GPP)
    uint32_t silent;           // 1: no sound is recorded (with video only)
    int32_t rotation;          // degrees a player turns the video clockwise
    uint32_t has_location;
    int32_t latitude;          // degrees * 10000
    int32_t longitude;
};

// What the file gets (Windows' encoders take fewer values than Android's).
struct andruna_recorder_info {
    uint32_t size;
    uint32_t sample_rate;
    uint32_t channels;
    uint32_t bit_rate;
};

#if defined(__cplusplus) && __cplusplus >= 201103L
static_assert(sizeof(struct andruna_recorder_config) == 64, "andruna_recorder_config");
static_assert(__builtin_offsetof(struct andruna_recorder_config, max_duration_ms) == 24,
              "max_duration_ms");
static_assert(__builtin_offsetof(struct andruna_recorder_config, video) == 40, "video");
static_assert(sizeof(struct andruna_recorder_info) == 16, "andruna_recorder_info");
#endif

#define ANDRUNA_RECORDER_WEAK __attribute__((weak))

// -EACCES: RECORD_AUDIO not held or Windows' microphone setting off;
// -ENODEV: no microphone; -EOPNOTSUPP: no encoder for the pair.
ANDRUNA_RECORDER_WEAK int32_t andruna_recorder_prepare(const struct andruna_recorder_config* config,
                                                       struct andruna_recorder_info* info,
                                                       uint64_t* handle);
// Starts, or resumes after a pause.
ANDRUNA_RECORDER_WEAK int32_t andruna_recorder_start(uint64_t handle);
ANDRUNA_RECORDER_WEAK int32_t andruna_recorder_pause(uint64_t handle);
// The video's encoder is guest code's (andruna_codec.h): its output format
// before its first picture, then each picture in order. Times count from
// the start of the recording, without its pauses.
ANDRUNA_RECORDER_WEAK int32_t andruna_recorder_video_format(uint64_t handle, const uint8_t* format,
                                                            uint32_t bytes);
ANDRUNA_RECORDER_WEAK int32_t andruna_recorder_video(uint64_t handle, const void* data,
                                                     uint32_t bytes, int64_t time_us,
                                                     uint32_t flags);
// Ends the file; its length in `bytes`, once the writes left are taken and
// done. -ENODATA: nothing (no picture of a
// video) was recorded.
ANDRUNA_RECORDER_WEAK int32_t andruna_recorder_stop(uint64_t handle, uint64_t* bytes);
// The next bytes for the app's file, to be written at `offset`; returns how
// many, 0 when there are none now. They must be written in this order.
ANDRUNA_RECORDER_WEAK int64_t andruna_recorder_take(uint64_t handle, uint64_t* offset, void* data,
                                                    uint32_t len);
// The largest sample magnitude since the last call (0 to 32767).
ANDRUNA_RECORDER_WEAK int32_t andruna_recorder_max_amplitude(uint64_t handle);
// The next event: ANDRUNA_RECORDER_INFO_*, a negative errno when the
// capture failed, 0 after the time-out or once the recorder is closed.
ANDRUNA_RECORDER_WEAK int32_t andruna_recorder_event(uint64_t handle, int64_t timeout_ns);
ANDRUNA_RECORDER_WEAK int32_t andruna_recorder_close(uint64_t handle);

static inline int andruna_recorder_available(void) {
    return andruna_recorder_prepare != 0 && andruna_recorder_close != 0;
}

#ifdef __cplusplus
}
#endif
