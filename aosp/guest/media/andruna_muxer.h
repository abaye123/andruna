// Andruna: the host's MediaMuxer for guest code (ADR 0258): MPEG-4 and
// 3GPP files from encoded samples.
//
// Implemented by andruna-media (crates/andruna-media/src/host_mux.rs),
// bound by andruna-linker from its host table, declared weak: check
// andruna_muxer_create. Errors are negative Linux errno values. Formats are
// those of andruna_codec.h.
//
// The host never touches the app's file: after start, write and stop the
// caller does the writes andruna_muxer_take gives, in order.

#pragma once

#include <errno.h>
#include <stdint.h>
#include <unistd.h>

#include <vector>

#ifdef __cplusplus
extern "C" {
#endif

#define ANDRUNA_MUXER_WEAK __attribute__((weak))

// MediaMuxer.OutputFormat; -EOPNOTSUPP for a container the host does not
// write.
ANDRUNA_MUXER_WEAK int32_t andruna_muxer_create(uint32_t output_format, uint64_t* handle);
// The track's index; -EOPNOTSUPP for a type the container does not take.
ANDRUNA_MUXER_WEAK int32_t andruna_muxer_add_track(uint64_t handle, const uint8_t* format,
                                                   uint32_t bytes);
ANDRUNA_MUXER_WEAK int32_t andruna_muxer_set_rotation(uint64_t handle, int32_t degrees);
// Degrees * 10000.
ANDRUNA_MUXER_WEAK int32_t andruna_muxer_set_location(uint64_t handle, int32_t latitude,
                                                      int32_t longitude);
ANDRUNA_MUXER_WEAK int32_t andruna_muxer_start(uint64_t handle);
// flags: MediaCodec.BUFFER_FLAG_*.
ANDRUNA_MUXER_WEAK int32_t andruna_muxer_write(uint64_t handle, uint32_t track, const void* data,
                                               uint32_t bytes, int64_t time_us, uint32_t flags);
// The last writes are taken after it, also when it fails.
ANDRUNA_MUXER_WEAK int32_t andruna_muxer_stop(uint64_t handle);
// The bytes of the next write, which go to `*offset` in the file; 0: none.
ANDRUNA_MUXER_WEAK int32_t andruna_muxer_take(uint64_t handle, uint64_t* offset, void* dst,
                                              uint32_t cap);
ANDRUNA_MUXER_WEAK int32_t andruna_muxer_close(uint64_t handle);

#ifdef __cplusplus
}

namespace andruna_media {

// Does the muxer's writes on `fd`: 0 or a negative errno.
inline int muxerFlush(uint64_t handle, int fd) {
    std::vector<uint8_t> buf(64 * 1024);
    while (true) {
        uint64_t offset = 0;
        const int32_t n = andruna_muxer_take(handle, &offset, buf.data(), uint32_t(buf.size()));
        if (n <= 0) return n;
        for (int32_t done = 0; done < n;) {
            const ssize_t w = pwrite(fd, buf.data() + done, size_t(n - done), off_t(offset) + done);
            if (w < 0 && errno == EINTR) continue;
            if (w <= 0) return w < 0 ? -errno : -EIO;
            done += int32_t(w);
        }
    }
}

}  // namespace andruna_media
#endif
