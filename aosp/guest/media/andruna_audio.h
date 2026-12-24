// Andruna: the host's audio interface for guest code (ADR 0114).
//
// The functions are implemented by andruna-media (crates/andruna-media,
// src/host.rs) and bound by andruna-linker from its host table. They are
// declared weak, so a library that uses them links and loads without the
// host (a function the host does not provide is null): call
// andruna_audio_available() first.
//
// Errors are negative Linux errno values. Streams are named by handles.

#pragma once

#include <stdint.h>

#ifdef __cplusplus
extern "C" {
#endif

// andruna_audio_config.direction. Input is the default microphone, captured
// by sysd after the package's RECORD_AUDIO check; refused (-EACCES) without
// the permission (ADR 0134).
#define ANDRUNA_AUDIO_OUTPUT 0u
#define ANDRUNA_AUDIO_INPUT 1u

// andruna_audio_config.encoding
#define ANDRUNA_AUDIO_PCM_16 1u
#define ANDRUNA_AUDIO_PCM_FLOAT 2u
#define ANDRUNA_AUDIO_PCM_8 3u
#define ANDRUNA_AUDIO_PCM_24_PACKED 4u
#define ANDRUNA_AUDIO_PCM_32 5u

// andruna_audio_config.flags
#define ANDRUNA_AUDIO_LOW_LATENCY 1u     // the engine's smallest period
#define ANDRUNA_AUDIO_DISCONNECT 2u      // report a disconnection when the endpoint changes

// andruna_audio_status.state
#define ANDRUNA_AUDIO_STATE_OPEN 0
#define ANDRUNA_AUDIO_STATE_STARTED 1
#define ANDRUNA_AUDIO_STATE_PAUSED 2
#define ANDRUNA_AUDIO_STATE_STOPPING 3
#define ANDRUNA_AUDIO_STATE_STOPPED 4

// andruna_audio_device.kind
#define ANDRUNA_AUDIO_KIND_UNKNOWN 0u
#define ANDRUNA_AUDIO_KIND_SPEAKER 1u
#define ANDRUNA_AUDIO_KIND_HEADPHONES 2u
#define ANDRUNA_AUDIO_KIND_HEADSET 3u
#define ANDRUNA_AUDIO_KIND_LINE 4u
#define ANDRUNA_AUDIO_KIND_SPDIF 5u
#define ANDRUNA_AUDIO_KIND_HDMI 6u
#define ANDRUNA_AUDIO_KIND_HANDSET 7u
#define ANDRUNA_AUDIO_KIND_MICROPHONE 8u
#define ANDRUNA_AUDIO_KIND_USB_DEVICE 9u
#define ANDRUNA_AUDIO_KIND_USB_HEADSET 10u
#define ANDRUNA_AUDIO_KIND_BLUETOOTH_A2DP 11u
#define ANDRUNA_AUDIO_KIND_BLUETOOTH_SCO 12u
#define ANDRUNA_AUDIO_KIND_REMOTE 13u

struct andruna_audio_config {
    uint32_t size;
    uint32_t direction;
    uint32_t sample_rate;      // 0: the endpoint's rate
    uint32_t channels;         // 1 to 8, in Android's canonical order
    uint32_t encoding;
    uint32_t capacity_frames;  // the queue's capacity; 0: 100 ms
    uint32_t flags;
};

struct andruna_audio_info {
    uint32_t size;
    uint32_t sample_rate;
    uint32_t channels;
    uint32_t capacity_frames;
    uint32_t burst_frames;     // the endpoint's period
    uint32_t device_rate;      // the engine's rate
    uint32_t latency_frames;   // what Windows reports for the stream
    uint32_t device_id;
    uint32_t flags;            // ANDRUNA_AUDIO_LOW_LATENCY when granted
};

struct andruna_audio_status {
    uint32_t size;
    int32_t state;
    uint64_t written;          // frames queued by the app (input: captured)
    uint64_t read;             // frames taken by the endpoint or dropped by a flush (input: read by the app)
    uint64_t position;         // output: frames presented; input: frames captured
    int64_t position_ns;       // CLOCK_MONOTONIC time of `position`, 0 when unknown
    uint32_t underruns;        // input: overruns
    uint32_t device_id;
    uint32_t disconnected;
    uint32_t buffer_frames;    // what the writer may queue
    uint32_t queued_frames;
    uint32_t reserved;
};

struct andruna_audio_device {
    uint32_t size;
    uint32_t id;               // positive, the same in every process
    uint32_t input;
    uint32_t kind;
    uint32_t sample_rate;
    uint32_t channels;
    uint32_t is_default;
    char name[128];            // UTF-8
};

// A decoded sound: interleaved 16-bit PCM owned by the host until
// andruna_audio_pcm_free(token).
struct andruna_audio_pcm {
    uint32_t size;
    uint32_t sample_rate;
    uint32_t channels;
    uint32_t reserved;
    uint64_t frames;
    const int16_t* data;
    uint64_t token;
};

#if defined(__cplusplus) && __cplusplus >= 201103L
static_assert(sizeof(struct andruna_audio_pcm) == 40, "andruna_audio_pcm");
static_assert(sizeof(struct andruna_audio_config) == 28, "andruna_audio_config");
static_assert(sizeof(struct andruna_audio_info) == 36, "andruna_audio_info");
static_assert(sizeof(struct andruna_audio_status) == 64, "andruna_audio_status");
static_assert(__builtin_offsetof(struct andruna_audio_status, position_ns) == 32, "position_ns");
static_assert(sizeof(struct andruna_audio_device) == 156, "andruna_audio_device");
#endif

#define ANDRUNA_AUDIO_WEAK __attribute__((weak))

ANDRUNA_AUDIO_WEAK int32_t andruna_audio_open(const struct andruna_audio_config* config,
                                              struct andruna_audio_info* info, uint64_t* handle);
ANDRUNA_AUDIO_WEAK int32_t andruna_audio_close(uint64_t handle);
ANDRUNA_AUDIO_WEAK int32_t andruna_audio_start(uint64_t handle);
ANDRUNA_AUDIO_WEAK int32_t andruna_audio_pause(uint64_t handle);
// Output: plays what is queued, then stops (a paused stream drops it).
ANDRUNA_AUDIO_WEAK int32_t andruna_audio_stop(uint64_t handle);
ANDRUNA_AUDIO_WEAK int32_t andruna_audio_stop_now(uint64_t handle);
ANDRUNA_AUDIO_WEAK int32_t andruna_audio_flush(uint64_t handle);
// Frames queued (read); timeout_ns < 0 waits for all of them while the
// stream runs. A stopped or paused stream never waits.
ANDRUNA_AUDIO_WEAK int64_t andruna_audio_write(uint64_t handle, const void* data, uint32_t frames,
                                               int64_t timeout_ns);
ANDRUNA_AUDIO_WEAK int64_t andruna_audio_read(uint64_t handle, void* data, uint32_t frames,
                                              int64_t timeout_ns);
// Frames that can be written (output) or read (input) once `frames` can be
// or the time-out passed.
ANDRUNA_AUDIO_WEAK int64_t andruna_audio_wait(uint64_t handle, uint32_t frames, int64_t timeout_ns);
ANDRUNA_AUDIO_WEAK int32_t andruna_audio_status(uint64_t handle, struct andruna_audio_status* status);
ANDRUNA_AUDIO_WEAK int32_t andruna_audio_set_volume(uint64_t handle, float left, float right);
// An output plays from now on `speed` times as fast and `pitch` times as
// high; its positions stay in the frames written. -EINVAL for what cannot be
// played (speed / pitch outside 0.01 to 20, pitch outside 1/256 to 256).
ANDRUNA_AUDIO_WEAK int32_t andruna_audio_set_rate(uint64_t handle, float speed, float pitch);
// Returns the frames the writer may queue after the change.
ANDRUNA_AUDIO_WEAK int32_t andruna_audio_set_buffer(uint64_t handle, uint32_t frames);
// The active endpoints, outputs first; returns how many there are.
ANDRUNA_AUDIO_WEAK int32_t andruna_audio_devices(struct andruna_audio_device* out, uint32_t max);
ANDRUNA_AUDIO_WEAK uint32_t andruna_audio_generation(void);
// which: 0 the default output's master volume, 1 this app's session (its
// volume mixer entry). set_* < 0 leaves the value.
ANDRUNA_AUDIO_WEAK int32_t andruna_audio_volume(int32_t which, int32_t set_permille,
                                                int32_t set_mute, int32_t* permille,
                                                int32_t* mute);

// Decodes a whole sound file (WAV, MP3, AAC, FLAC; Ogg Vorbis and Opus
// where Windows has the decoder) with Media Foundation. -EINVAL: no decoder
// takes the data. max_frames 0: no limit.
ANDRUNA_AUDIO_WEAK int32_t andruna_audio_decode(const void* data, uint64_t bytes,
                                                uint64_t max_frames,
                                                struct andruna_audio_pcm* out);
ANDRUNA_AUDIO_WEAK void andruna_audio_pcm_free(uint64_t token);

// Waits until the default output's volume or mute changes after
// generation `seen` (Windows' endpoint volume notification), up to the
// time-out; returns the current generation. `seen` 0 returns it at once.
ANDRUNA_AUDIO_WEAK uint32_t andruna_audio_volume_wait(uint32_t seen, int64_t timeout_ns);

static inline int andruna_audio_available(void) {
    return andruna_audio_open != 0 && andruna_audio_devices != 0;
}

#ifdef __cplusplus
}
#endif
