// Andruna: libmedia_jni.so. android.media.MediaPlayer's natives, streaming
// on this library's MediaExtractor and MediaCodec host side (ADR 0150,
// replacing ADR 0114's whole-file decode), audio on the host's output
// streams (aosp/guest/media/andruna_audio.h), and JNI_OnLoad for the
// library's other classes (media_codec.cpp, media_extractor.cpp and others).
//
//   setDataSource      a file path or file:// URI, a file descriptor range
//                      (MediaPlayer resolves content URIs and assets to
//                      descriptors itself), a MediaDataSource, or an
//                      http(s) URI read through the app's own java.net
//                      with the headers given; other schemes fail with
//                      IOException
//   prepare,           opens the extractor and a decoder for the first
//   prepareAsync       audio and the first video track; MEDIA_SET_VIDEO_SIZE
//                      then MEDIA_PREPARED, as Android posts them; no
//                      decoder for any track: IOException (prepare) or
//                      MEDIA_ERROR MEDIA_ERROR_UNSUPPORTED (prepareAsync),
//                      data no extractor takes: MEDIA_ERROR_MALFORMED
//   start, pause,      a thread of the player reads samples as they are
//   stop, seekTo       needed, decodes them, writes the sound to a host
//                      output stream and draws the pictures to the video
//                      Surface when the sound's clock (or, without sound,
//                      the wall clock) reaches them; late pictures are
//                      dropped; MEDIA_INFO_VIDEO_RENDERING_START at the
//                      first picture, MEDIA_PLAYBACK_COMPLETE at the end
//                      unless looping, MEDIA_SEEK_COMPLETE after a seek (to
//                      the sync sample at or before the time, or exactly
//                      with SEEK_CLOSEST)
//   invoke             the track list (empty), for prepare's subtitle scan
//   position,          from the sound's presented frames or the wall clock
//   duration, volume,
//   looping, reset,
//   release, video size
// DRM, timed text, playback rate and sync parameters fail as on a device
// without them. Without the host's media functions every prepare fails as
// on a device without media playback.

#include <errno.h>
#include <jni.h>
#include <nativehelper/JNIHelp.h>
#include <nativehelper/jni_macros.h>
#include <pthread.h>
#include <stdint.h>
#include <stdio.h>
#include <string.h>
#include <time.h>
#include <unistd.h>

#include <android/log.h>

#include <algorithm>
#include <condition_variable>
#include <deque>
#include <memory>
#include <mutex>
#include <string>
#include <vector>

#include "andruna_audio.h"
#include "media_common.h"
#include "native_held.h"

using namespace andruna_media;

namespace {

constexpr const char* kTag = "MediaPlayer-JNI";
constexpr jint kStreamMusic = 3;  // AUDIO_STREAM_MUSIC
constexpr jint MEDIA_PREPARED = 1;
constexpr jint MEDIA_PLAYBACK_COMPLETE = 2;
constexpr jint MEDIA_SEEK_COMPLETE = 4;
constexpr jint MEDIA_SET_VIDEO_SIZE = 5;
constexpr jint MEDIA_ERROR = 100;
constexpr jint MEDIA_INFO = 200;
constexpr jint MEDIA_ERROR_UNKNOWN = 1;
constexpr jint MEDIA_ERROR_IO = -1004;
constexpr jint MEDIA_ERROR_MALFORMED = -1007;
constexpr jint MEDIA_ERROR_UNSUPPORTED = -1010;
constexpr jint MEDIA_INFO_VIDEO_RENDERING_START = 3;
constexpr jint kSeekClosest = 3;  // MediaPlayer.SEEK_CLOSEST
// Inputs a decoder may hold undecoded; decoded sound buffers held ahead.
constexpr uint32_t kMaxPending = 4;
constexpr size_t kMaxAudioAhead = 8;
// A picture this late is dropped instead of drawn.
constexpr int64_t kLateUs = 100000;
// A picture this early is drawn now.
constexpr int64_t kEarlyUs = 10000;

jfieldID gNativeContext;
jfieldID gDescriptor;
jclass gClass;
jmethodID gPost;

int64_t nowUs() {
    timespec t{};
    clock_gettime(CLOCK_MONOTONIC, &t);
    return int64_t(t.tv_sec) * 1000000 + t.tv_nsec / 1000;
}

struct Track {
    int32_t index = -1;
    uint64_t codec = 0;
    bool inEnd = false;   // end of stream queued
    bool outEnd = false;  // end of stream decoded
};

struct Pcm {
    Bytes data;
    size_t offset = 0;
    int64_t timeUs = 0;
};

struct Player {
    ~Player() {
        ScopedAttach a("MediaPlayer end");
        if (a.env() && weakRef) a.env()->DeleteGlobalRef(weakRef);
    }

    jobject weakRef = nullptr;  // global: the WeakReference<MediaPlayer>
    // Held by reset and release, which join the player's threads.
    std::mutex control;
    std::mutex mu;
    bool released = false;  // nothing is prepared any more
    std::condition_variable cv;
    std::unique_ptr<Source> src;
    uint64_t ex = 0;
    Track audio, video;
    // Sound output.
    uint64_t out = 0;
    uint32_t rate = 0, channels = 0;
    std::deque<Pcm> pcm;
    float left = 1.0f, right = 1.0f;
    // Pictures.
    std::unique_ptr<VideoOut> surface;
    Bytes frame;
    bool held = false;  // `frame` waits for its time
    int64_t frameUs = 0;
    uint32_t frameBytes = 0;
    bool firstShown = false;
    bool preroll = false;  // show one picture while paused
    int32_t width = 0, height = 0;
    Bytes sample;
    // State.
    int64_t durationUs = -1;
    bool prepared = false;
    bool playing = false;
    bool looping = false;
    bool completed = false;
    bool quit = false;
    bool failed = false;
    bool seekPending = false;
    bool seekQuiet = false;
    int64_t seekUs = 0;
    int32_t seekMode = 0;
    // SEEK_CLOSEST: decoded sound and pictures before this time are dropped
    // (-1: none).
    int64_t dropBeforeUs = -1;
    // The time of the first picture since the start or the last seek (-1:
    // none yet). Without sound the clock goes back to it.
    int64_t firstUs = -1;
    // The clock: media time `baseUs` at sound position `posBase` (when
    // anchored to the sound) or at monotonic time `wallBase`.
    bool anchored = false;
    int64_t baseUs = 0;
    uint64_t posBase = 0;
    int64_t wallBase = 0;
    pthread_t thread{};
    bool threadRunning = false;
    pthread_t preparer{};
    bool preparing = false;
};

andruna::Held<Player> playerOf(JNIEnv* env, jobject thiz) {
    return andruna::heldOf<Player>(env, thiz, gNativeContext);
}

void post(JNIEnv* env, Player* p, jint what, jint arg1, jint arg2) {
    env->CallStaticVoidMethod(gClass, gPost, p->weakRef, what, arg1, arg2, nullptr);
    if (env->ExceptionCheck()) env->ExceptionClear();
}

uint64_t streamPosition(Player* p) {
    struct andruna_audio_status st{};
    st.size = sizeof(st);
    return p->out && andruna_audio_status(p->out, &st) == 0 ? st.position : 0;
}

// The media time being presented.
int64_t clockUs(Player* p) {
    if (p->completed) return std::max<int64_t>(p->durationUs, p->baseUs);
    if (p->out && p->anchored && p->rate) {
        uint64_t pos = streamPosition(p);
        uint64_t played = pos >= p->posBase ? pos - p->posBase : 0;
        return p->baseUs + int64_t(played * 1000000 / p->rate);
    }
    if (!p->playing || p->audio.codec) return p->baseUs;
    return p->baseUs + (nowUs() - p->wallBase);
}

int64_t formatLong(const Bytes& f, const char* key) { return formatInt(f, key, -1); }

Bytes trackFormat(uint64_t ex, int32_t t) {
    int32_t n = andruna_extractor_format(ex, t, nullptr, 0);
    Bytes f(size_t(std::max(0, n)));
    if (n > 0) andruna_extractor_format(ex, t, f.data(), uint32_t(f.size()));
    return f;
}

// Opens (or reopens for another rate) the sound output.
int openOutput(Player* p, uint32_t rate, uint32_t channels) {
    if (p->out && rate == p->rate && channels == p->channels) return 0;
    if (p->out) andruna_audio_close(p->out);
    p->out = 0;
    andruna_audio_config c{};
    c.size = sizeof(c);
    c.direction = ANDRUNA_AUDIO_OUTPUT;
    c.sample_rate = rate;
    c.channels = channels;
    c.encoding = ANDRUNA_AUDIO_PCM_16;
    andruna_audio_info info{};
    info.size = sizeof(info);
    int r = andruna_audio_open(&c, &info, &p->out);
    if (r != 0) {
        p->out = 0;
        return r;
    }
    p->rate = rate;
    p->channels = channels;
    p->anchored = false;
    andruna_audio_set_volume(p->out, p->left, p->right);
    if (p->playing) andruna_audio_start(p->out);
    return 0;
}

void closeAll(Player* p) {
    if (p->out) andruna_audio_close(p->out);
    if (p->audio.codec) andruna_codec_close(p->audio.codec);
    if (p->video.codec) andruna_codec_close(p->video.codec);
    if (p->ex) andruna_extractor_close(p->ex);
    p->out = p->ex = 0;
    p->audio = Track{};
    p->video = Track{};
    p->pcm.clear();
    p->held = false;
}

// Opens the source and the decoders: 0, or a MEDIA_ERROR extra.
int openMedia(Player* p) {
    if (!andruna_codec_available() || !andruna_audio_available()) return MEDIA_ERROR_UNSUPPORTED;
    if (!p->src) return MEDIA_ERROR_IO;
    int64_t size = p->src->size();
    if (size <= 0) return MEDIA_ERROR_IO;
    if (andruna_extractor_create(size, &p->ex) != 0) {
        p->ex = 0;
        return MEDIA_ERROR_UNKNOWN;
    }
    if (extractorRun(p->ex, ANDRUNA_EXTRACTOR_OPEN, 0, p->src.get()) != 0) return MEDIA_ERROR_MALFORMED;
    int32_t n = andruna_extractor_track_count(p->ex);
    bool any = false;
    for (int32_t t = 0; t < n; ++t) {
        Bytes f = trackFormat(p->ex, t);
        std::string mime = formatString(f, "mime");
        bool isAudio = mime.rfind("audio/", 0) == 0, isVideo = mime.rfind("video/", 0) == 0;
        Track& track = isAudio ? p->audio : p->video;
        if ((!isAudio && !isVideo) || track.index >= 0) continue;
        any = true;
        uint64_t c = 0;
        if (andruna_codec_create(mime.c_str(), 0, &c) != 0) {
            __android_log_print(ANDROID_LOG_WARN, kTag, "no decoder for %s", mime.c_str());
            continue;
        }
        if (andruna_codec_configure(c, f.data(), uint32_t(f.size())) != 0) {
            __android_log_print(ANDROID_LOG_WARN, kTag, "the %s decoder refused the track", mime.c_str());
            andruna_codec_close(c);
            continue;
        }
        if (extractorRun(p->ex, ANDRUNA_EXTRACTOR_SELECT, t, p->src.get()) != 0) {
            andruna_codec_close(c);
            continue;
        }
        track.index = t;
        track.codec = c;
        p->durationUs = std::max(p->durationUs, formatLong(f, "durationUs"));
        if (isVideo) {
            p->width = int32_t(formatInt(f, "width", 0));
            p->height = int32_t(formatInt(f, "height", 0));
        } else {
            uint32_t rate = uint32_t(formatInt(f, "sample-rate", 44100));
            uint32_t ch = uint32_t(formatInt(f, "channel-count", 2));
            if (openOutput(p, rate, std::clamp<uint32_t>(ch, 1, 2)) != 0) {
                andruna_codec_close(c);
                track = Track{};
            }
        }
    }
    if (!p->audio.codec && !p->video.codec) return any ? MEDIA_ERROR_UNSUPPORTED : MEDIA_ERROR_MALFORMED;
    Bytes file = trackFormat(p->ex, -1);
    p->durationUs = std::max(p->durationUs, formatLong(file, "durationUs"));
    p->frame.resize(size_t(std::max(p->width, 16)) * size_t(std::max(p->height, 16)) * 3 / 2);
    p->preroll = p->video.codec != 0;
    return 0;
}

// Feeds the decoders from the extractor (the lock released for reads).
bool feed(Player* p, std::unique_lock<std::mutex>& g) {
    bool progress = false;
    for (int k = 0; k < 8 && !p->quit && !p->seekPending; ++k) {
        g.unlock();
        int32_t r = extractorRun(p->ex, ANDRUNA_EXTRACTOR_PEEK, 0, p->src.get());
        g.lock();
        andruna_media_sample s{};
        s.size = sizeof(s);
        if (r != 0 || andruna_extractor_sample(p->ex, &s) != 0) {
            for (Track* t : {&p->audio, &p->video}) {
                if (t->codec && !t->inEnd) {
                    andruna_codec_queue(t->codec, nullptr, 0, 0, ANDRUNA_CODEC_FLAG_END_OF_STREAM);
                    t->inEnd = true;
                    progress = true;
                }
            }
            return progress;
        }
        Track* t = s.track == p->audio.index ? &p->audio : s.track == p->video.index ? &p->video : nullptr;
        if (t && t->codec) {
            uint32_t pending = 0;
            andruna_codec_status(t->codec, &pending, nullptr);
            if (pending >= kMaxPending) return progress;
            p->sample.resize(size_t(s.bytes));
            andruna_extractor_sample_data(p->ex, p->sample.data(), p->sample.size());
            andruna_codec_queue(t->codec, p->sample.data(), uint32_t(p->sample.size()), s.time_us,
                                (s.flags & 1u) ? ANDRUNA_CODEC_FLAG_KEY_FRAME : 0u);
        }
        g.unlock();
        extractorRun(p->ex, ANDRUNA_EXTRACTOR_ADVANCE, 0, p->src.get());
        g.lock();
        progress = true;
    }
    return progress;
}

// Takes decoded sound and writes what is due to the output.
bool drainAudio(Player* p, std::unique_lock<std::mutex>& g) {
    if (!p->audio.codec) return false;
    bool progress = false;
    while (p->pcm.size() < kMaxAudioAhead && !p->audio.outEnd) {
        Pcm b;
        b.data.resize(64 * 1024);
        andruna_codec_buffer cb{};
        cb.size = sizeof(cb);
        int32_t r = andruna_codec_dequeue(p->audio.codec, b.data.data(), uint32_t(b.data.size()), 0, &cb);
        if (r == -ENOSPC) {
            b.data.resize(cb.bytes);
            r = andruna_codec_dequeue(p->audio.codec, b.data.data(), uint32_t(b.data.size()), 0, &cb);
        }
        if (r == ANDRUNA_CODEC_FORMAT_CHANGED) {
            int32_t n = andruna_codec_format(p->audio.codec, 0, nullptr, 0);
            Bytes f(size_t(std::max(0, n)));
            if (n > 0) andruna_codec_format(p->audio.codec, 0, f.data(), uint32_t(f.size()));
            uint32_t rate = uint32_t(formatInt(f, "sample-rate", p->rate));
            uint32_t ch = uint32_t(formatInt(f, "channel-count", p->channels));
            if (openOutput(p, rate, ch) != 0) p->failed = true;
            progress = true;
            continue;
        }
        if (r < 0) {
            p->failed = true;
            return progress;
        }
        if (r != ANDRUNA_CODEC_BUFFER) break;
        progress = true;
        if (cb.flags & ANDRUNA_CODEC_FLAG_END_OF_STREAM) p->audio.outEnd = true;
        b.data.resize(cb.bytes);
        b.timeUs = cb.time_us;
        if (p->dropBeforeUs >= 0 && p->rate && p->channels && !b.data.empty()) {
            // SEEK_CLOSEST: the sound before the target is not played.
            size_t frameBytes = 2 * p->channels;
            int64_t skip = (p->dropBeforeUs - b.timeUs) * int64_t(p->rate) / 1000000;
            if (skip > 0) {
                size_t bytes = std::min(b.data.size(), size_t(skip) * frameBytes);
                b.data.erase(b.data.begin(), b.data.begin() + ptrdiff_t(bytes));
                b.timeUs += int64_t(bytes / frameBytes) * 1000000 / p->rate;
            }
        }
        if (!b.data.empty()) p->pcm.push_back(std::move(b));
    }
    if (!p->playing || !p->out || p->channels == 0) return progress;
    // One write a step, briefly blocking, the lock released.
    if (!p->pcm.empty()) {
        Pcm& b = p->pcm.front();
        if (!p->anchored) {
            p->baseUs = b.timeUs + int64_t(b.offset / (2 * p->channels)) * 1000000 / p->rate;
            p->posBase = streamPosition(p);
            p->anchored = true;
        }
        uint32_t frameBytes = 2 * p->channels;
        uint32_t frames = uint32_t((b.data.size() - b.offset) / frameBytes);
        const uint8_t* data = b.data.data() + b.offset;
        uint64_t h = p->out;
        g.unlock();
        int64_t w = andruna_audio_write(h, data, frames, 5000000);
        g.lock();
        if (p->pcm.empty() || &p->pcm.front() != &b) return true;
        if (w > 0) {
            b.offset += size_t(w) * frameBytes;
            progress = true;
        }
        if (b.data.size() - b.offset < frameBytes) p->pcm.pop_front();
    }
    return progress;
}

// Takes decoded pictures and draws the one that is due.
bool drainVideo(JNIEnv* env, Player* p) {
    if (!p->video.codec) return false;
    bool progress = false;
    while (true) {
        if (p->playing && !p->audio.codec && !p->anchored && p->firstUs >= 0) {
            // A seek to the sync sample before: what plays is from there on,
            // as drainAudio does with sound.
            if (p->firstUs < p->baseUs) {
                p->baseUs = p->firstUs;
                p->wallBase = nowUs();
            }
            p->anchored = true;
        }
        if (p->held) {
            bool show = p->preroll || !p->playing ? p->preroll : p->frameUs <= clockUs(p) + kEarlyUs;
            if (!show) return progress;
            bool late = !p->preroll && p->firstShown && p->frameUs < clockUs(p) - kLateUs;
            if (!late && p->surface) p->surface->render(p->frame.data(), p->frameBytes, p->frameUs * 1000);
            p->held = false;
            progress = true;
            if (p->preroll) p->preroll = false;
            if (!p->firstShown) {
                p->firstShown = true;
                post(env, p, MEDIA_INFO, MEDIA_INFO_VIDEO_RENDERING_START, 0);
            }
            continue;
        }
        if (p->video.outEnd) return progress;
        andruna_codec_buffer cb{};
        cb.size = sizeof(cb);
        int32_t r = andruna_codec_dequeue(p->video.codec, p->frame.data(), uint32_t(p->frame.size()), 0, &cb);
        if (r == -ENOSPC) {
            p->frame.resize(cb.bytes);
            continue;
        }
        if (r == ANDRUNA_CODEC_FORMAT_CHANGED) {
            int32_t n = andruna_codec_format(p->video.codec, 0, nullptr, 0);
            Bytes f(size_t(std::max(0, n)));
            if (n > 0) andruna_codec_format(p->video.codec, 0, f.data(), uint32_t(f.size()));
            if (p->surface) p->surface->setFormat(f);
            int64_t w = formatInt(f, "crop-right", -1) >= 0
                                ? formatInt(f, "crop-right", 0) - formatInt(f, "crop-left", 0) + 1
                                : formatInt(f, "width", p->width);
            int64_t h = formatInt(f, "crop-bottom", -1) >= 0
                                ? formatInt(f, "crop-bottom", 0) - formatInt(f, "crop-top", 0) + 1
                                : formatInt(f, "height", p->height);
            if (w != p->width || h != p->height) {
                p->width = int32_t(w);
                p->height = int32_t(h);
                post(env, p, MEDIA_SET_VIDEO_SIZE, p->width, p->height);
            }
            progress = true;
            continue;
        }
        if (r < 0) {
            p->failed = true;
            return progress;
        }
        if (r != ANDRUNA_CODEC_BUFFER) return progress;
        progress = true;
        if (cb.flags & ANDRUNA_CODEC_FLAG_END_OF_STREAM) p->video.outEnd = true;
        if (cb.bytes > 0 && !(p->dropBeforeUs >= 0 && cb.time_us < p->dropBeforeUs)) {
            p->held = true;
            p->frameUs = cb.time_us;
            p->frameBytes = cb.bytes;
            if (p->firstUs < 0) p->firstUs = cb.time_us;
        }
    }
}

void doSeek(Player* p, std::unique_lock<std::mutex>& g, int64_t us) {
    g.unlock();
    extractorRun(p->ex, ANDRUNA_EXTRACTOR_SEEK, us, p->src.get());
    g.lock();
    for (Track* t : {&p->audio, &p->video}) {
        if (t->codec) andruna_codec_flush(t->codec);
        t->inEnd = t->outEnd = false;
    }
    p->pcm.clear();
    p->held = false;
    if (p->out) {
        andruna_audio_stop_now(p->out);
        andruna_audio_flush(p->out);
        if (p->playing) andruna_audio_start(p->out);
    }
    p->anchored = false;
    p->firstUs = -1;
    p->baseUs = us;
    p->wallBase = nowUs();
    p->completed = false;
    p->preroll = p->video.codec != 0 && !p->playing;
}

bool finished(Player* p) {
    return (!p->audio.codec || (p->audio.outEnd && p->pcm.empty())) &&
           (!p->video.codec || (p->video.outEnd && !p->held));
}

void* playMain(void* arg) {
    Player* p = static_cast<Player*>(arg);
    ScopedAttach attach("MediaPlayer");
    JNIEnv* env = attach.env();
    if (!env) return nullptr;
    std::unique_lock<std::mutex> g(p->mu);
    while (!p->quit) {
        if (p->seekPending) {
            p->seekPending = false;
            bool quiet = p->seekQuiet;
            p->dropBeforeUs = p->seekMode == kSeekClosest ? p->seekUs : -1;
            doSeek(p, g, p->seekUs);
            if (!quiet) {
                g.unlock();
                post(env, p, MEDIA_SEEK_COMPLETE, 0, 0);
                g.lock();
            }
            continue;
        }
        if (p->failed) {
            p->failed = false;
            p->playing = false;
            if (p->out) andruna_audio_stop_now(p->out);
            g.unlock();
            post(env, p, MEDIA_ERROR, MEDIA_ERROR_UNKNOWN, MEDIA_ERROR_MALFORMED);
            g.lock();
            continue;
        }
        if (!p->playing && !p->preroll) {
            p->cv.wait(g);
            continue;
        }
        bool progress = feed(p, g);
        progress |= drainAudio(p, g);
        progress |= drainVideo(env, p);
        if (p->playing && finished(p)) {
            // Play out what the output holds, then the end.
            uint64_t h = p->out;
            if (h) {
                andruna_audio_stop(h);
                struct andruna_audio_status st{};
                st.size = sizeof(st);
                while (!p->quit && !p->seekPending && p->playing && andruna_audio_status(h, &st) == 0 &&
                       st.state == ANDRUNA_AUDIO_STATE_STOPPING) {
                    p->cv.wait_for(g, std::chrono::milliseconds(5));
                }
                if (p->quit || p->seekPending || !p->playing) continue;
            }
            if (p->looping) {
                p->seekPending = true;
                p->seekQuiet = true;
                p->seekMode = 0;
                p->seekUs = 0;
                continue;
            }
            p->playing = false;
            p->completed = true;
            g.unlock();
            post(env, p, MEDIA_PLAYBACK_COMPLETE, 0, 0);
            g.lock();
            continue;
        }
        if (!progress) p->cv.wait_for(g, std::chrono::milliseconds(4));
    }
    return nullptr;
}

void stopThreads(Player* p) {
    {
        std::lock_guard<std::mutex> g(p->mu);
        p->quit = true;
        p->cv.notify_all();
    }
    if (p->out) andruna_audio_stop_now(p->out);
    if (p->preparing) {
        pthread_join(p->preparer, nullptr);
        p->preparing = false;
    }
    if (p->threadRunning) {
        pthread_join(p->thread, nullptr);
        p->threadRunning = false;
    }
    std::lock_guard<std::mutex> g(p->mu);
    closeAll(p);
    p->quit = false;
}

// Opens the media and starts the player's thread: 0 or a MEDIA_ERROR extra.
int prepareLocked(Player* p) {
    int r = openMedia(p);
    if (r != 0) {
        closeAll(p);
        return r;
    }
    if (pthread_create(&p->thread, nullptr, playMain, p) != 0) {
        closeAll(p);
        return MEDIA_ERROR_UNKNOWN;
    }
    p->threadRunning = true;
    p->prepared = true;
    p->cv.notify_all();
    return 0;
}

void* prepareMain(void* arg) {
    Player* p = static_cast<Player*>(arg);
    ScopedAttach a("MediaPlayerPrepare");
    if (!a.env()) return nullptr;
    int r;
    {
        std::lock_guard<std::mutex> g(p->mu);
        r = prepareLocked(p);
    }
    if (r == 0) {
        if (p->video.codec) post(a.env(), p, MEDIA_SET_VIDEO_SIZE, p->width, p->height);
        post(a.env(), p, MEDIA_PREPARED, 0, 0);
    } else {
        post(a.env(), p, MEDIA_ERROR, MEDIA_ERROR_UNKNOWN, r);
    }
    return nullptr;
}

andruna::Held<Player> need(JNIEnv* env, jobject thiz) {
    auto p = playerOf(env, thiz);
    if (!p) jniThrowException(env, "java/lang/IllegalStateException", nullptr);
    return p;
}

void cannotOpen(JNIEnv* env, const char* why) {
    __android_log_print(ANDROID_LOG_WARN, kTag, "setDataSource failed: %s", why);
    jniThrowException(env, "java/io/IOException", why);
}

void init(JNIEnv*, jclass) {}

void setup(JNIEnv* env, jobject thiz, jobject weakThis, jobject, jint) {
    auto p = std::make_shared<Player>();
    p->weakRef = env->NewGlobalRef(weakThis);
    andruna::setHeld(env, thiz, gNativeContext, std::move(p));
}

void release(JNIEnv* env, jobject thiz) {
    const auto p = andruna::takeHeld<Player>(env, thiz, gNativeContext);
    if (!p) return;
    std::lock_guard<std::mutex> control(p->control);
    {
        std::lock_guard<std::mutex> g(p->mu);
        p->released = true;
    }
    stopThreads(p);
    std::lock_guard<std::mutex> g(p->mu);
    p->prepared = p->playing = false;
    p->src.reset();
    p->surface.reset();
}

void reset(JNIEnv* env, jobject thiz) {
    const auto p = playerOf(env, thiz);
    if (!p) return;
    std::lock_guard<std::mutex> control(p->control);
    stopThreads(p);
    std::lock_guard<std::mutex> g(p->mu);
    p->src.reset();
    p->durationUs = -1;
    p->rate = p->channels = 0;
    p->width = p->height = 0;
    p->prepared = p->playing = p->looping = p->completed = p->failed = false;
    p->seekPending = p->anchored = p->firstShown = p->preroll = false;
    p->baseUs = 0;
    p->firstUs = -1;
    p->left = p->right = 1.0f;
    p->dropBeforeUs = -1;
    p->seekMode = 0;
}

void setSource(JNIEnv* env, Player* p, std::unique_ptr<Source> src, const char* why) {
    if (!src) {
        cannotOpen(env, why);
        return;
    }
    std::lock_guard<std::mutex> g(p->mu);
    if (p->src || p->prepared) {
        jniThrowException(env, "java/lang/IllegalStateException", nullptr);
        return;
    }
    p->src = std::move(src);
}

void dataSourceUrl(JNIEnv* env, jobject thiz, jobject, jstring path, jobjectArray keys,
                   jobjectArray values) {
    const auto p = need(env, thiz);
    if (!p) return;
    if (!path) {
        jniThrowException(env, "java/lang/IllegalArgumentException", nullptr);
        return;
    }
    const char* s = env->GetStringUTFChars(path, nullptr);
    std::string uri = s ? s : "";
    env->ReleaseStringUTFChars(path, s);
    std::vector<std::pair<std::string, std::string>> headers;
    if (keys && values) {
        jsize n = std::min(env->GetArrayLength(keys), env->GetArrayLength(values));
        for (jsize i = 0; i < n; ++i) {
            auto str = [&](jobjectArray a) {
                jstring js = static_cast<jstring>(env->GetObjectArrayElement(a, i));
                std::string r;
                if (js) {
                    const char* c = env->GetStringUTFChars(js, nullptr);
                    if (c) r = c;
                    env->ReleaseStringUTFChars(js, c);
                    env->DeleteLocalRef(js);
                }
                return r;
            };
            headers.emplace_back(str(keys), str(values));
        }
    }
    setSource(env, p, uriSource(env, uri, headers), "the URI cannot be opened");
}

void dataSourceFd(JNIEnv* env, jobject thiz, jobject fileDescriptor, jlong offset, jlong length) {
    const auto p = need(env, thiz);
    if (!p) return;
    int fd = fileDescriptor ? env->GetIntField(fileDescriptor, gDescriptor) : -1;
    if (fd < 0) {
        jniThrowException(env, "java/lang/IllegalArgumentException", nullptr);
        return;
    }
    // MediaPlayer passes 0x7ffffffffffffff for "to the end of the file".
    int64_t len = length >= (int64_t(1) << 50) ? -1 : int64_t(length);
    setSource(env, p, fdSource(fd, offset, len), "the file cannot be read");
}

void dataSourceCallback(JNIEnv* env, jobject thiz, jobject ds) {
    const auto p = need(env, thiz);
    if (!p) return;
    if (!ds) {
        jniThrowException(env, "java/lang/IllegalArgumentException", nullptr);
        return;
    }
    setSource(env, p, callbackSource(env, ds), "the data source cannot be read");
}

void setVideoSurface(JNIEnv* env, jobject thiz, jobject surface) {
    const auto p = need(env, thiz);
    if (!p) return;
    std::unique_ptr<VideoOut> out = surface ? VideoOut::fromSurface(env, surface) : nullptr;
    std::lock_guard<std::mutex> g(p->mu);
    p->surface = std::move(out);
    if (p->surface && p->video.codec) {
        int32_t n = andruna_codec_format(p->video.codec, 0, nullptr, 0);
        Bytes f(size_t(std::max(0, n)));
        if (n > 0) andruna_codec_format(p->video.codec, 0, f.data(), uint32_t(f.size()));
        p->surface->setFormat(f);
    }
}

jint prepare(JNIEnv* env, jobject thiz, jobject) {
    const auto p = need(env, thiz);
    if (!p) return -EINVAL;
    int r;
    {
        std::lock_guard<std::mutex> g(p->mu);
        if (p->prepared) {
            // Prepared again after stop().
            r = 0;
        } else if (!p->src || p->preparing || p->released) {
            jniThrowException(env, "java/lang/IllegalStateException", nullptr);
            return -EINVAL;
        } else {
            r = prepareLocked(p);
        }
    }
    if (r != 0) {
        // As Android's prepare: IOException with the status.
        char msg[96];
        snprintf(msg, sizeof msg, "Prepare failed.: status=0x%X (%s)", unsigned(r),
                 r == MEDIA_ERROR_UNSUPPORTED ? "no decoder for this format on this PC"
                 : r == MEDIA_ERROR_IO        ? "the data cannot be read"
                                              : "not a supported media file");
        jniThrowException(env, "java/io/IOException", msg);
        return r;
    }
    if (p->video.codec) post(env, p, MEDIA_SET_VIDEO_SIZE, p->width, p->height);
    post(env, p, MEDIA_PREPARED, 0, 0);
    return 0;
}

jint prepareAsync(JNIEnv* env, jobject thiz, jobject) {
    const auto p = need(env, thiz);
    if (!p) return -EINVAL;
    std::unique_lock<std::mutex> g(p->mu);
    if (p->prepared) {
        g.unlock();
        post(env, p, MEDIA_PREPARED, 0, 0);
        return 0;
    }
    if (!p->src || p->preparing || p->released) {
        jniThrowException(env, "java/lang/IllegalStateException", nullptr);
        return -EINVAL;
    }
    if (pthread_create(&p->preparer, nullptr, prepareMain, p) != 0) return -ENOMEM;
    p->preparing = true;
    return 0;
}

andruna::Held<Player> needPrepared(JNIEnv* env, jobject thiz) {
    auto p = need(env, thiz);
    if (p && !p->prepared) {
        jniThrowException(env, "java/lang/IllegalStateException", nullptr);
        return {};
    }
    return p;
}

void start(JNIEnv* env, jobject thiz) {
    const auto p = needPrepared(env, thiz);
    if (!p) return;
    std::lock_guard<std::mutex> g(p->mu);
    if (p->playing) return;
    if (p->completed) {
        // Started again after the end: from the start.
        p->seekPending = true;
        p->seekQuiet = true;
        p->seekMode = 0;
        p->seekUs = 0;
        p->completed = false;
        p->baseUs = 0;
    }
    p->wallBase = nowUs();
    p->preroll = false;
    p->playing = true;
    if (p->out) andruna_audio_start(p->out);
    p->cv.notify_all();
}

void pause(JNIEnv* env, jobject thiz) {
    const auto p = needPrepared(env, thiz);
    if (!p) return;
    std::lock_guard<std::mutex> g(p->mu);
    if (!p->playing) return;
    p->baseUs = clockUs(p);
    if (p->out) {
        andruna_audio_pause(p->out);
        p->posBase = streamPosition(p);
    }
    p->playing = false;
    p->cv.notify_all();
}

void stop(JNIEnv* env, jobject thiz) {
    const auto p = needPrepared(env, thiz);
    if (!p) return;
    std::lock_guard<std::mutex> g(p->mu);
    p->playing = false;
    p->completed = false;
    if (p->out) andruna_audio_stop_now(p->out);
    // Android needs prepare() again after stop(); the player stays open and
    // prepare() then only reports it. The next start() begins at 0.
    p->seekPending = true;
    p->seekQuiet = true;
    p->seekMode = 0;
    p->seekUs = 0;
    p->baseUs = 0;
    p->cv.notify_all();
}

// MediaPlayer's seek modes: SEEK_PREVIOUS_SYNC (seekTo(int)) plays from the
// sync sample at or before the time, as the extractor gives it (the position
// becomes that sample's time once playing); SEEK_CLOSEST decodes from there
// and drops what comes before the time. SEEK_NEXT_SYNC and
// SEEK_CLOSEST_SYNC are taken as SEEK_PREVIOUS_SYNC (quality debt).
void seekTo(JNIEnv* env, jobject thiz, jlong ms, jint mode) {
    const auto p = needPrepared(env, thiz);
    if (!p) return;
    std::lock_guard<std::mutex> g(p->mu);
    int64_t us = std::max<int64_t>(0, ms) * 1000;
    if (p->durationUs > 0) us = std::min(us, p->durationUs);
    p->seekPending = true;
    p->seekQuiet = false;
    p->seekUs = us;
    p->seekMode = mode;
    // getCurrentPosition answers the target at once, as Android does.
    p->baseUs = us;
    p->anchored = false;
    p->completed = false;
    p->wallBase = nowUs();
    p->cv.notify_all();
}

jboolean isPlaying(JNIEnv* env, jobject thiz) {
    const auto p = playerOf(env, thiz);
    if (!p) return JNI_FALSE;
    std::lock_guard<std::mutex> g(p->mu);
    return p->playing ? JNI_TRUE : JNI_FALSE;
}

jint currentPosition(JNIEnv* env, jobject thiz) {
    const auto p = need(env, thiz);
    if (!p) return 0;
    std::lock_guard<std::mutex> g(p->mu);
    if (!p->prepared) return 0;
    int64_t us = clockUs(p);
    if (p->durationUs > 0) us = std::min(us, p->durationUs);
    return jint(std::max<int64_t>(0, us) / 1000);
}

jint duration(JNIEnv* env, jobject thiz) {
    const auto p = need(env, thiz);
    if (!p) return 0;
    std::lock_guard<std::mutex> g(p->mu);
    if (!p->prepared || p->durationUs < 0) return -1;
    return jint(p->durationUs / 1000);
}

jint videoWidth(JNIEnv* env, jobject thiz) {
    const auto p = playerOf(env, thiz);
    if (!p) return 0;
    std::lock_guard<std::mutex> g(p->mu);
    return p->video.codec ? p->width : 0;
}

jint videoHeight(JNIEnv* env, jobject thiz) {
    const auto p = playerOf(env, thiz);
    if (!p) return 0;
    std::lock_guard<std::mutex> g(p->mu);
    return p->video.codec ? p->height : 0;
}

void setLooping(JNIEnv* env, jobject thiz, jboolean loop) {
    const auto p = need(env, thiz);
    if (!p) return;
    std::lock_guard<std::mutex> g(p->mu);
    p->looping = loop;
}

jboolean isLooping(JNIEnv* env, jobject thiz) {
    const auto p = playerOf(env, thiz);
    return p && p->looping ? JNI_TRUE : JNI_FALSE;
}

void setVolume(JNIEnv* env, jobject thiz, jfloat l, jfloat r) {
    const auto p = need(env, thiz);
    if (!p) return;
    std::lock_guard<std::mutex> g(p->mu);
    p->left = std::clamp(l, 0.0f, 1.0f);
    p->right = std::clamp(r, 0.0f, 1.0f);
    if (p->out) andruna_audio_set_volume(p->out, p->left, p->right);
}

jintArray routedDevices(JNIEnv* env, jobject thiz) {
    const auto p = playerOf(env, thiz);
    struct andruna_audio_status st{};
    st.size = sizeof(st);
    if (!p || !p->out || andruna_audio_status(p->out, &st) != 0 || st.device_id == 0) {
        return env->NewIntArray(0);
    }
    jintArray a = env->NewIntArray(1);
    jint id = jint(st.device_id);
    if (a) env->SetIntArrayRegion(a, 0, 1, &id);
    return a;
}

// MediaPlayer.invoke: the only request the framework itself sends on these
// paths is the track list (prepare scans it for subtitles): an empty list
// (quality debt: getTrackInfo lists no tracks). Other requests get the
// same empty reply.
jint invoke(JNIEnv* env, jobject thiz, jobject, jobject reply) {
    if (!need(env, thiz)) return -EINVAL;
    jclass c = env->FindClass("android/os/Parcel");
    jmethodID writeInt = c ? env->GetMethodID(c, "writeInt", "(I)V") : nullptr;
    if (!writeInt || !reply) {
        env->ExceptionClear();
        return -EINVAL;
    }
    env->CallVoidMethod(reply, writeInt, 0);
    return 0;
}

// What stays as on a device without the feature.
void invalid(JNIEnv* env) {
    jniThrowException(env, "java/lang/IllegalStateException", nullptr);
}
void nothing(JNIEnv*, jobject) {}
void ignore_i(JNIEnv*, jobject, jint) {}
void ignore_z(JNIEnv*, jobject, jboolean) {}
void ignore_f(JNIEnv*, jobject, jfloat) {}
void invalid_o(JNIEnv* env, jobject, jobject) { invalid(env); }
void invalid_j(JNIEnv* env, jobject, jlong) { invalid(env); }
void invalid_i(JNIEnv* env, jobject, jint) { invalid(env); }
void invalid_BB(JNIEnv* env, jobject, jbyteArray, jbyteArray) { invalid(env); }
jint invalidInt_oo(JNIEnv* env, jobject, jobject, jobject) {
    invalid(env);
    return 0;
}
jint invalidInt_o(JNIEnv* env, jobject, jobject) {
    invalid(env);
    return 0;
}
jint invalidInt_si(JNIEnv* env, jobject, jstring, jint) {
    invalid(env);
    return 0;
}
jobject invalidObject(JNIEnv* env, jobject) {
    invalid(env);
    return nullptr;
}
jobject invalidObject_i(JNIEnv* env, jobject, jint) {
    invalid(env);
    return nullptr;
}
jboolean getMetadata(JNIEnv*, jobject, jboolean, jboolean, jobject) { return JNI_FALSE; }
jboolean setParameter(JNIEnv*, jobject, jint, jobject) { return JNI_FALSE; }
jint zero(JNIEnv*, jobject) { return 0; }
jint streamType(JNIEnv*, jobject) { return kStreamMusic; }
jboolean setOutputDevice(JNIEnv*, jobject, jint id) { return id == 0 ? JNI_TRUE : JNI_FALSE; }

#define M(name, sig, fn) MAKE_JNI_NATIVE_METHOD(name, sig, fn)
const JNINativeMethod kMethods[] = {
        M("nativeSetDataSource",
          "(Landroid/os/IBinder;Ljava/lang/String;[Ljava/lang/String;[Ljava/lang/String;)V",
          dataSourceUrl),
        M("_setDataSource", "(Ljava/io/FileDescriptor;JJ)V", dataSourceFd),
        M("_setDataSource", "(Landroid/media/MediaDataSource;)V", dataSourceCallback),
        M("_setVideoSurface", "(Landroid/view/Surface;)V", setVideoSurface),
        M("_prepare", "(Landroid/os/Parcel;)I", prepare),
        M("_prepareAsync", "(Landroid/os/Parcel;)I", prepareAsync),
        M("_start", "()V", start),
        M("_stop", "()V", stop),
        M("getVideoWidth", "()I", videoWidth),
        M("getVideoHeight", "()I", videoHeight),
        M("native_getMetrics", "()Landroid/os/PersistableBundle;", invalidObject),
        M("setPlaybackParams", "(Landroid/media/PlaybackParams;)V", invalid_o),
        M("getPlaybackParams", "()Landroid/media/PlaybackParams;", invalidObject),
        M("setSyncParams", "(Landroid/media/SyncParams;)V", invalid_o),
        M("getSyncParams", "()Landroid/media/SyncParams;", invalidObject),
        M("_seekTo", "(JI)V", seekTo),
        M("_notifyAt", "(J)V", invalid_j),
        M("_pause", "()V", pause),
        M("isPlaying", "()Z", isPlaying),
        M("getCurrentPosition", "()I", currentPosition),
        M("getDuration", "()I", duration),
        M("_release", "()V", release),
        M("_reset", "()V", reset),
        M("_setAudioStreamType", "(I)V", ignore_i),
        M("_getAudioStreamType", "()I", streamType),
        M("setParameter", "(ILandroid/os/Parcel;)Z", setParameter),
        M("setLooping", "(Z)V", setLooping),
        M("isLooping", "()Z", isLooping),
        M("_setVolume", "(FF)V", setVolume),
        M("native_invoke", "(Landroid/os/Parcel;Landroid/os/Parcel;)I", invoke),
        M("native_setMetadataFilter", "(Landroid/os/Parcel;)I", invalidInt_o),
        M("native_getMetadata", "(ZZLandroid/os/Parcel;)Z", getMetadata),
        M("native_init", "()V", init),
        M("native_setup", "(Ljava/lang/Object;Landroid/os/Parcel;I)V", setup),
        M("native_finalize", "()V", release),
        M("getAudioSessionId", "()I", zero),
        M("native_setAudioSessionId", "(I)V", ignore_i),
        M("_setAuxEffectSendLevel", "(F)V", ignore_f),
        M("attachAuxEffect", "(I)V", invalid_i),
        M("native_pullBatteryData", "(Landroid/os/Parcel;)I", invalidInt_o),
        M("native_setRetransmitEndpoint", "(Ljava/lang/String;I)I", invalidInt_si),
        M("setNextMediaPlayer", "(Landroid/media/MediaPlayer;)V", invalid_o),
        M("native_applyVolumeShaper",
          "(Landroid/media/VolumeShaper$Configuration;Landroid/media/VolumeShaper$Operation;)I",
          invalidInt_oo),
        M("native_getVolumeShaperState", "(I)Landroid/media/VolumeShaper$State;",
          invalidObject_i),
        M("_prepareDrm", "([B[B)V", invalid_BB),
        M("_releaseDrm", "()V", nothing),
        M("native_setOutputDevice", "(I)Z", setOutputDevice),
        M("native_getRoutedDeviceIds", "()[I", routedDevices),
        M("native_enableDeviceCallback", "(Z)V", ignore_z),
};
#undef M

}  // namespace

extern "C" jint JNI_OnLoad(JavaVM* vm, void*) {
    JNIEnv* env = nullptr;
    if (vm->GetEnv(reinterpret_cast<void**>(&env), JNI_VERSION_1_4) != JNI_OK) {
        return JNI_ERR;
    }
    setVm(vm);
    jclass cls = env->FindClass("android/media/MediaPlayer");
    jclass fdClass = env->FindClass("java/io/FileDescriptor");
    if (cls == nullptr || fdClass == nullptr) {
        env->ExceptionClear();
        __android_log_print(ANDROID_LOG_ERROR, kTag, "android/media/MediaPlayer not found");
        return JNI_ERR;
    }
    gClass = static_cast<jclass>(env->NewGlobalRef(cls));
    // The natives first: looking up a static method initializes the class,
    // whose static block calls native_init (the library may be loaded by
    // another class first, MediaRecorder's for an AudioRecord).
    // One method at a time: a method the framework jar does not have is
    // logged and left out.
    for (const JNINativeMethod& m : kMethods) {
        if (env->RegisterNatives(cls, &m, 1) < 0) {
            env->ExceptionClear();
            __android_log_print(ANDROID_LOG_WARN, kTag, "%s%s not registered", m.name,
                                m.signature);
        }
    }
    gNativeContext = env->GetFieldID(cls, "mNativeContext", "J");
    gDescriptor = env->GetFieldID(fdClass, "descriptor", "I");
    gPost = env->GetStaticMethodID(cls, "postEventFromNative",
                                   "(Ljava/lang/Object;IIILjava/lang/Object;)V");
    if (!gNativeContext || !gDescriptor || !gPost) {
        env->ExceptionClear();
        __android_log_print(ANDROID_LOG_ERROR, kTag, "MediaPlayer's fields changed");
        return JNI_ERR;
    }
    env->DeleteLocalRef(cls);
    // MediaCodec, MediaCodecList, MediaExtractor and MediaMetadataRetriever
    // (a failure leaves that class's natives unregistered; MediaPlayer still
    // works).
    if (registerMediaCodec(env) != 0) __android_log_print(ANDROID_LOG_WARN, kTag, "MediaCodec not registered");
    if (registerMediaCodecList(env) != 0) {
        __android_log_print(ANDROID_LOG_WARN, kTag, "MediaCodecList not registered");
    }
    if (registerMediaExtractor(env) != 0) {
        __android_log_print(ANDROID_LOG_WARN, kTag, "MediaExtractor not registered");
    }
    if (registerMediaMetadataRetriever(env) != 0) {
        __android_log_print(ANDROID_LOG_WARN, kTag, "MediaMetadataRetriever not registered");
    }
    // MediaRecorder (media_recorder.cpp, ADR 0176): its static block loads
    // this library and calls native_init; AudioRecord uses its constants.
    if (registerMediaMuxer(env) != 0) {
        __android_log_print(ANDROID_LOG_WARN, kTag, "MediaMuxer not registered");
    }
    if (registerMediaRecorder(env) != 0) {
        __android_log_print(ANDROID_LOG_WARN, kTag, "MediaRecorder not registered");
    }
    return JNI_VERSION_1_4;
}
