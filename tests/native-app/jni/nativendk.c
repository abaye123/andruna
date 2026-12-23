// libnativendk.so: the NDK's media library (libmediandk.so, linked as an
// NDK build links it; ADR 0198), libandroid's shared memory, networking,
// thermal and hint functions, libsync and libamidi, and android_dlopen_ext as the Chromium
// linker calls it: libnativeext.so into a reserved address range, its
// RELRO pages written to a file.
//
// Each check reports one line ("ndk ..."), which MainActivity logs.
#define _GNU_SOURCE
#include <amidi/AMidi.h>
#include <android/dlext.h>
#include <android/multinetwork.h>
#include <android/obb.h>
#include <android/performance_hint.h>
#include <android/sharedmem.h>
#include <android/sharedmem_jni.h>
#include <android/storage_manager.h>
#include <sync.h>
#include <android/system_health.h>
#include <android/thermal.h>
#include <dlfcn.h>
#include <errno.h>
#include <fcntl.h>
#include <jni.h>
#include <media/NdkImageReader.h>
#include <media/NdkMediaCodec.h>
#include <media/NdkMediaCodecInfo.h>
// The header nests an enumeration without a declarator.
#pragma clang diagnostic push
#pragma clang diagnostic ignored "-Wmissing-declarations"
#include <media/NdkMediaCodecStore.h>
#pragma clang diagnostic pop
#include <media/NdkMediaCrypto.h>
#include <media/NdkMediaDrm.h>
#include <media/NdkMediaExtractor.h>
#include <media/NdkMediaMuxer.h>
#include <pthread.h>
#include <stdarg.h>
#include <stdatomic.h>
#include <stdbool.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/mman.h>
#include <sys/socket.h>
#include <sys/stat.h>
#include <time.h>
#include <unistd.h>

static char g_out[4096];

static void report(const char* format, ...) {
  size_t n = strlen(g_out);
  va_list args;
  va_start(args, format);
  vsnprintf(g_out + n, sizeof(g_out) - n, format, args);
  va_end(args);
  n = strlen(g_out);
  if (n + 1 < sizeof(g_out)) strcpy(g_out + n, "\n");
}

// The clip in the APK: assets/clip.mp4, stored.
typedef struct {
  int fd;
  off64_t offset;
  off64_t length;
  atomic_int closed;
} Clip;

static ssize_t clip_read(void* user, off64_t offset, void* buffer, size_t size) {
  Clip* c = user;
  if (offset >= c->length) return 0;
  if ((off64_t)size > c->length - offset) size = (size_t)(c->length - offset);
  return pread64(c->fd, buffer, size, c->offset + offset);
}

static ssize_t clip_size(void* user) { return ((Clip*)user)->length; }

static void clip_close(void* user) { atomic_fetch_add(&((Clip*)user)->closed, 1); }

// Selects the track of type `mime`; its format, or null.
static AMediaFormat* select_track(AMediaExtractor* x, const char* mime) {
  for (size_t i = 0; i < AMediaExtractor_getTrackCount(x); i++) {
    AMediaFormat* f = AMediaExtractor_getTrackFormat(x, i);
    const char* m = NULL;
    if (AMediaFormat_getString(f, AMEDIAFORMAT_KEY_MIME, &m) && strcmp(m, mime) == 0 &&
        AMediaExtractor_selectTrack(x, i) == AMEDIA_OK) {
      return f;
    }
    AMediaFormat_delete(f);
  }
  return NULL;
}

// Puts the extractor's next sample into input buffer `i`; false at the end.
static bool feed(AMediaCodec* c, AMediaExtractor* x, size_t i) {
  size_t capacity = 0;
  uint8_t* b = AMediaCodec_getInputBuffer(c, i, &capacity);
  ssize_t n = b != NULL ? AMediaExtractor_readSampleData(x, b, capacity) : -1;
  if (n < 0) {
    AMediaCodec_queueInputBuffer(c, i, 0, 0, 0, AMEDIACODEC_BUFFER_FLAG_END_OF_STREAM);
    return false;
  }
  AMediaCodec_queueInputBuffer(c, i, 0, (size_t)n, (uint64_t)AMediaExtractor_getSampleTime(x), 0);
  AMediaExtractor_advance(x);
  return true;
}

static void check_formats(void) {
  AMediaFormat* f = AMediaFormat_new();
  AMediaFormat_setString(f, AMEDIAFORMAT_KEY_MIME, "video/avc");
  AMediaFormat_setInt32(f, AMEDIAFORMAT_KEY_WIDTH, 160);
  AMediaFormat_setRect(f, AMEDIAFORMAT_KEY_DISPLAY_CROP, 1, 2, 3, 4);
  const char* s = NULL;
  int32_t w = 0, l = 0, t = 0, r = 0, b = 0;
  bool ok = AMediaFormat_getString(f, "mime", &s) && strcmp(s, "video/avc") == 0 &&
            AMediaFormat_getInt32(f, "width", &w) && w == 160 &&
            AMediaFormat_getRect(f, "crop", &l, &t, &r, &b) && l == 1 && b == 4 &&
            !AMediaFormat_getInt32(f, "height", &w);
  report("ndk formats %s", ok ? "ok" : "wrong");
  AMediaFormat_delete(f);
}

static atomic_int g_available;

static void on_image(void* context, AImageReader* reader) {
  (void)reader;
  atomic_fetch_add((atomic_int*)context, 1);
}

// Decodes the video into memory, or into an AImageReader's window.
static void check_video(const Clip* clip, bool images) {
  const char* what = images ? "images" : "video";
  AMediaExtractor* x = AMediaExtractor_new();
  media_status_t s = AMediaExtractor_setDataSourceFd(x, clip->fd, clip->offset, clip->length);
  if (!images) report("ndk extractor %d tracks %zu", s, AMediaExtractor_getTrackCount(x));
  AMediaFormat* track = select_track(x, "video/avc");
  AMediaCodec* c = track != NULL ? AMediaCodec_createDecoderByType("video/avc") : NULL;
  AImageReader* reader = NULL;
  ANativeWindow* window = NULL;
  if (images) {
    s = AImageReader_new(160, 120, AIMAGE_FORMAT_YUV_420_888, 2, &reader);
    if (s == AMEDIA_OK) {
      AImageReader_ImageListener l = {&g_available, on_image};
      AImageReader_setImageListener(reader, &l);
      AImageReader_getWindow(reader, &window);
    }
  }
  if (c == NULL || AMediaCodec_configure(c, track, window, NULL, 0) != AMEDIA_OK ||
      AMediaCodec_start(c) != AMEDIA_OK) {
    report("ndk %s not decoded: codec %d reader %d", what, c != NULL, s);
    return;
  }
  bool input = true, done = false;
  int frames = 0, right = 0, width = 0, height = 0;
  for (int turn = 0; turn < 5000 && !done; turn++) {
    if (input) {
      ssize_t i = AMediaCodec_dequeueInputBuffer(c, 1000);
      if (i >= 0) input = feed(c, x, (size_t)i);
    }
    AMediaCodecBufferInfo info;
    ssize_t o = AMediaCodec_dequeueOutputBuffer(c, &info, 2000);
    if (o < 0) continue;
    done = (info.flags & AMEDIACODEC_BUFFER_FLAG_END_OF_STREAM) != 0;
    uint8_t luma = 0;
    bool have = false;
    if (images) {
      AMediaCodec_releaseOutputBuffer(c, (size_t)o, info.size > 0);
      AImage* image = NULL;
      if (info.size > 0 && AImageReader_acquireNextImage(reader, &image) == AMEDIA_OK) {
        uint8_t* y = NULL;
        int length = 0, stride = 0, chroma = 0;
        int64_t time = 0;
        AImage_getWidth(image, &width);
        AImage_getHeight(image, &height);
        AImage_getTimestamp(image, &time);
        AImage_getPlaneRowStride(image, 0, &stride);
        AImage_getPlanePixelStride(image, 1, &chroma);
        if (AImage_getPlaneData(image, 0, &y, &length) == AMEDIA_OK &&
            time == info.presentationTimeUs * 1000 && chroma == 2 && length >= stride * height) {
          luma = y[stride * (height / 2) + width / 2];
          have = true;
        }
        AImage_delete(image);
      }
    } else {
      size_t size = 0;
      uint8_t* b = AMediaCodec_getOutputBuffer(c, (size_t)o, &size);
      if (info.size > 0 && b != NULL) {
        AMediaFormat* f = AMediaCodec_getOutputFormat(c);
        int32_t stride = 0;
        AMediaFormat_getInt32(f, AMEDIAFORMAT_KEY_WIDTH, &width);
        AMediaFormat_getInt32(f, AMEDIAFORMAT_KEY_HEIGHT, &height);
        if (!AMediaFormat_getInt32(f, AMEDIAFORMAT_KEY_STRIDE, &stride)) stride = width;
        luma = b[stride * (height / 2) + width / 2];
        have = true;
        AMediaFormat_delete(f);
      }
      AMediaCodec_releaseOutputBuffer(c, (size_t)o, false);
    }
    if (have) {
      // Frame n is flat gray (crates/andruna-media/src/synth.rs): 6 RGB
      // levels above the one before it.
      const int64_t n = (info.presentationTimeUs * 30 + 500000) / 1000000;
      const double want = 16.0 + (double)(30 + 6 * n) * 219.0 / 255.0;
      const double off = luma - want;
      frames++;
      if (off > -3.0 && off < 3.0) right++;
    }
  }
  report("ndk %s frames %d right %d size %dx%d end %d", what, frames, right, width, height, done);
  AMediaCodec_stop(c);
  AMediaCodec_delete(c);
  AMediaFormat_delete(track);
  AMediaExtractor_delete(x);
  if (reader != NULL) {
    for (int i = 0; i < 100 && atomic_load(&g_available) < frames; i++) usleep(20000);
    report("ndk images announced %d", atomic_load(&g_available));
    AImageReader_delete(reader);
  }
}

// The audio in callback mode, from a data source of callbacks.
typedef struct {
  AMediaExtractor* x;
  pthread_mutex_t lock;
  pthread_cond_t changed;
  bool input;
  bool done;
  int errors;
  int formats;
  size_t bytes;
} Audio;

static void audio_input(AMediaCodec* c, void* user, int32_t index) {
  Audio* a = user;
  pthread_mutex_lock(&a->lock);
  if (a->input) a->input = feed(c, a->x, (size_t)index);
  pthread_mutex_unlock(&a->lock);
}

static void audio_output(AMediaCodec* c, void* user, int32_t index, AMediaCodecBufferInfo* info) {
  Audio* a = user;
  pthread_mutex_lock(&a->lock);
  a->bytes += (size_t)info->size;
  AMediaCodec_releaseOutputBuffer(c, (size_t)index, false);
  if (info->flags & AMEDIACODEC_BUFFER_FLAG_END_OF_STREAM) a->done = true;
  pthread_cond_signal(&a->changed);
  pthread_mutex_unlock(&a->lock);
}

static void audio_format(AMediaCodec* c, void* user, AMediaFormat* format) {
  (void)c;
  Audio* a = user;
  int32_t rate = 0;
  pthread_mutex_lock(&a->lock);
  if (AMediaFormat_getInt32(format, AMEDIAFORMAT_KEY_SAMPLE_RATE, &rate) && rate == 48000) {
    a->formats++;
  }
  pthread_mutex_unlock(&a->lock);
  AMediaFormat_delete(format);
}

static void audio_error(AMediaCodec* c, void* user, media_status_t error, int32_t action,
                        const char* detail) {
  (void)c;
  (void)error;
  (void)action;
  (void)detail;
  Audio* a = user;
  pthread_mutex_lock(&a->lock);
  a->errors++;
  a->done = true;
  pthread_cond_signal(&a->changed);
  pthread_mutex_unlock(&a->lock);
}

static void check_audio(Clip* clip) {
  AMediaDataSource* source = AMediaDataSource_new();
  AMediaDataSource_setUserdata(source, clip);
  AMediaDataSource_setReadAt(source, clip_read);
  AMediaDataSource_setGetSize(source, clip_size);
  AMediaDataSource_setClose(source, clip_close);
  Audio a;
  memset(&a, 0, sizeof(a));
  pthread_mutex_init(&a.lock, NULL);
  pthread_cond_init(&a.changed, NULL);
  a.x = AMediaExtractor_new();
  a.input = true;
  media_status_t s = AMediaExtractor_setDataSourceCustom(a.x, source);
  AMediaFormat* track = select_track(a.x, "audio/mp4a-latm");
  AMediaCodec* c = track != NULL ? AMediaCodec_createDecoderByType("audio/mp4a-latm") : NULL;
  if (c == NULL) {
    report("ndk audio not decoded: source %d track %d", s, track != NULL);
    return;
  }
  AMediaCodecOnAsyncNotifyCallback cb = {audio_input, audio_output, audio_format, audio_error};
  media_status_t set = AMediaCodec_setAsyncNotifyCallback(c, cb, &a);
  AMediaCodec_configure(c, track, NULL, NULL, 0);
  AMediaCodec_start(c);
  struct timespec end;
  clock_gettime(CLOCK_REALTIME, &end);
  end.tv_sec += 20;
  pthread_mutex_lock(&a.lock);
  while (!a.done && pthread_cond_timedwait(&a.changed, &a.lock, &end) == 0) {
  }
  // 16-bit mono or stereo: about a second of it.
  report("ndk audio callbacks %d done %d errors %d formats %d samples %s", set, a.done, a.errors,
         a.formats, a.bytes >= 40000 * 2 && a.bytes <= 60000 * 4 ? "ok" : "wrong");
  pthread_mutex_unlock(&a.lock);
  AMediaCodec_delete(c);
  AMediaFormat_delete(track);
  AMediaExtractor_delete(a.x);
  AMediaDataSource_close(source);
  AMediaDataSource_delete(source);
  report("ndk data source closed %d", atomic_load(&clip->closed));
}

static void check_codec_info(void) {
  AMediaCodec* c = AMediaCodec_createDecoderByType("video/avc");
  char* name = NULL;
  if (c != NULL) AMediaCodec_getName(c, &name);
  const AMediaCodecInfo* info = NULL;
  const ACodecVideoCapabilities* video = NULL;
  media_status_t s = AMediaCodecStore_getCodecInfo(name != NULL ? name : "", &info);
  const char* type = "none";
  bool sizes = false;
  if (s == AMEDIA_OK && info != NULL) {
    type = AMediaCodecInfo_getMediaType(info);
    if (AMediaCodecInfo_getVideoCapabilities(info, &video) == AMEDIA_OK) {
      sizes = ACodecVideoCapabilities_isSizeSupported(video, 1920, 1080) == 1 &&
              ACodecVideoCapabilities_isSizeSupported(video, 100000, 100000) == 0;
    }
  }
  report("ndk codec info %d %s sizes %s", s, type, sizes ? "ok" : "wrong");
  AMediaCodec_releaseName(c, name);
  AMediaCodec_delete(c);
}

// The clip's tracks copied with AMediaMuxer into a file, which is read back.
static void check_muxer(const Clip* clip) {
  enum { kSamples = 256 * 1024 };
  uint8_t* data = malloc(kSamples);
  const int fd = memfd_create("muxed", 0);
  AMediaMuxer* m = AMediaMuxer_new(fd, AMEDIAMUXER_OUTPUT_FORMAT_MPEG_4);
  if (data == NULL || m == NULL) {
    report("ndk muxer none");
    return;
  }
  AMediaExtractor* x = AMediaExtractor_new();
  AMediaExtractor_setDataSourceFd(x, clip->fd, clip->offset, clip->length);
  const size_t tracks = AMediaExtractor_getTrackCount(x);
  media_status_t s = AMediaMuxer_setOrientationHint(m, 90);
  for (size_t i = 0; i < tracks; i++) {
    AMediaFormat* f = AMediaExtractor_getTrackFormat(x, i);
    if (AMediaMuxer_addTrack(m, f) != (ssize_t)i) s = AMEDIA_ERROR_UNKNOWN;
    AMediaFormat_delete(f);
    AMediaExtractor_selectTrack(x, i);
  }
  if (s == AMEDIA_OK) s = AMediaMuxer_start(m);
  int wrote = 0;
  for (ssize_t n; s == AMEDIA_OK && (n = AMediaExtractor_readSampleData(x, data, kSamples)) >= 0;) {
    const AMediaCodecBufferInfo info = {0, (int32_t)n, AMediaExtractor_getSampleTime(x),
                                        AMediaExtractor_getSampleFlags(x)};
    s = AMediaMuxer_writeSampleData(m, (size_t)AMediaExtractor_getSampleTrackIndex(x), data, &info);
    wrote++;
    AMediaExtractor_advance(x);
  }
  if (s == AMEDIA_OK) s = AMediaMuxer_stop(m);
  AMediaMuxer_delete(m);

  // The same samples come back.
  AMediaExtractor* back = AMediaExtractor_new();
  const media_status_t opened =
      AMediaExtractor_setDataSourceFd(back, fd, 0, lseek(fd, 0, SEEK_END));
  const size_t tracks_back = AMediaExtractor_getTrackCount(back);
  for (size_t i = 0; i < tracks_back; i++) AMediaExtractor_selectTrack(back, i);
  int read = 0;
  while (AMediaExtractor_readSampleData(back, data, kSamples) >= 0) {
    read++;
    AMediaExtractor_advance(back);
  }
  AMediaExtractor_delete(back);
  AMediaExtractor_delete(x);
  close(fd);
  free(data);
  report("ndk muxer %d tracks %zu of %zu opened %d samples %s", s, tracks_back, tracks, opened,
         wrote > 30 && wrote == read ? "ok" : "wrong");
}

// What is not there fails as Android says.
static void check_unavailable(const Clip* clip) {
  static const uint8_t kScheme[16] = {0xed, 0xef, 0x8b, 0xa9, 0x79, 0xd6, 0x4a, 0xce,
                                      0xa3, 0xc8, 0x27, 0xdc, 0xd5, 0x1d, 0x21, 0xed};
  AMediaMuxer* m = AMediaMuxer_new(clip->fd, AMEDIAMUXER_OUTPUT_FORMAT_MPEG_4);
  AMediaFormat* f = AMediaFormat_new();
  AMediaFormat_setString(f, AMEDIAFORMAT_KEY_MIME, "video/x-vnd.on2.vp9");
  ssize_t added = m != NULL ? AMediaMuxer_addTrack(m, f) : 0;
  AMediaFormat_delete(f);
  if (m != NULL) AMediaMuxer_delete(m);
  AMediaCodec* encoder = AMediaCodec_createEncoderByType("video/x-vnd.on2.vp9");
  if (encoder != NULL) AMediaCodec_delete(encoder);
  AMediaDrmSessionId session;
  report("ndk unavailable muxer %d encoder %d drm %d session %d crypto %d",
         added == AMEDIA_ERROR_UNSUPPORTED, encoder != NULL,
         AMediaDrm_isCryptoSchemeSupported(kScheme, NULL),
         AMediaDrm_openSession(AMediaDrm_createByUUID(kScheme), &session) ==
             AMEDIA_ERROR_INVALID_OBJECT,
         AMediaCrypto_new(kScheme, NULL, 0) != NULL);
}

// Shared memory made here and in Java.
static void check_shared_memory(JNIEnv* env) {
  const int fd = ASharedMemory_create("ndk", 8192);
  char* p = mmap(NULL, 8192, PROT_READ | PROT_WRITE, MAP_SHARED, fd, 0);
  if (p != MAP_FAILED) p[5] = 42;
  const int prot = ASharedMemory_setProt(fd, PROT_READ);
  const void* write = mmap(NULL, 8192, PROT_READ | PROT_WRITE, MAP_SHARED, fd, 0);
  const char* read = mmap(NULL, 8192, PROT_READ, MAP_SHARED, fd, 0);
  jclass cls = (*env)->FindClass(env, "android/os/SharedMemory");
  jmethodID create = (*env)->GetStaticMethodID(env, cls, "create",
                                               "(Ljava/lang/String;I)Landroid/os/SharedMemory;");
  jobject java = (*env)->CallStaticObjectMethod(env, cls, create, NULL, 4096);
  const int dup = ASharedMemory_dupFromJava(env, java);
  report("ndk shared memory size %zu prot %d write %d read %d java %zu file %zu",
         ASharedMemory_getSize(fd), prot, write != MAP_FAILED, read != MAP_FAILED ? read[5] : -1,
         ASharedMemory_getSize(dup), ASharedMemory_getSize(0));
  close(dup);
  close(fd);
}

static void on_thermal(void* data, AThermalStatus status) {
  atomic_store((atomic_int*)data, status + 1);
}

// libandroid's functions on system services, libsync and libamidi.
static void check_services(JNIEnv* env, const Clip* clip) {
  static atomic_int thermal;
  AThermalManager* t = AThermal_acquireManager();
  const int registered = AThermal_registerThermalStatusListener(t, on_thermal, &thermal);
  const int again = AThermal_registerThermalStatusListener(t, on_thermal, &thermal);
  for (int i = 0; i < 100 && atomic_load(&thermal) == 0; i++) usleep(20000);
  const float headroom = AThermal_getThermalHeadroom(t, 0);
  report("ndk thermal %d listener %d %d told %d headroom %s", AThermal_getCurrentThermalStatus(t),
         registered, again == EINVAL, atomic_load(&thermal) - 1,
         headroom != headroom ? "unknown" : "known");
  AThermal_unregisterThermalStatusListener(t, on_thermal, &thermal);
  AThermal_releaseManager(t);

  APerformanceHintManager* m = APerformanceHint_getManager();
  const int32_t tid = gettid();
  float cpu = 0;
  ACpuHeadroomParams* params = ACpuHeadroomParams_create();
  report("ndk hints manager %d session %d rate %lld cpu headroom %d", m != NULL,
         APerformanceHint_createSession(m, &tid, 1, 16000000) != NULL,
         (long long)APerformanceHint_getPreferredUpdateRateNanos(m),
         ASystemHealth_getCpuHeadroom(params, &cpu) == ENOTSUP);
  ACpuHeadroomParams_destroy(params);

  // A local socket: the app has no INTERNET permission.
  const int s = socket(AF_UNIX, SOCK_DGRAM, 0);
  net_handle_t bound = 1;
  const int got = android_getprocnetwork(&bound);
  const int any = android_setsocknetwork(NETWORK_UNSPECIFIED, s);
  const int wrong = android_setsocknetwork(1234, s);
  const int wrong_error = errno;
  const int absent = android_setsocknetwork(((net_handle_t)9999 << 32) | 0xcafed00d, s);
  const int absent_error = errno;
  report("ndk network bound %d %llu any %d wrong %d %d absent %d %d", got,
         (unsigned long long)bound, any, wrong, wrong_error == EINVAL, absent,
         absent_error == ENONET);
  close(s);

  char file[64];
  snprintf(file, sizeof(file), "/proc/self/fd/%d", clip->fd);
  AMidiDevice* midi = NULL;
  report("ndk obb %d sync %d midi %d", AObbScanner_getObbInfo(file) != NULL,
         sync_file_info(clip->fd) != NULL,
         AMidiDevice_fromJava(env, NULL, &midi) == AMEDIA_ERROR_INVALID_OBJECT);
}

// Opens the file that holds library `path`: the file itself, or the APK of
// a path "<apk>!/lib/<abi>/<name>", with the library's offset in it.
static int open_library(const char* path, off64_t* offset) {
  char file[1024];
  snprintf(file, sizeof(file), "%s", path);
  *offset = 0;
  char* name = strstr(file, "!/");
  if (name == NULL) return open(file, O_RDONLY | O_CLOEXEC);
  *name = 0;
  name += 2;
  const int fd = open(file, O_RDONLY | O_CLOEXEC);
  struct stat st;
  if (fd < 0 || fstat(fd, &st) != 0) return -1;
  const uint8_t* zip = mmap(NULL, (size_t)st.st_size, PROT_READ, MAP_PRIVATE, fd, 0);
  if (zip == MAP_FAILED) return -1;
  // The entry's local header: 30 bytes, the name, the extra field.
  const uint8_t* at = memmem(zip, (size_t)st.st_size, name, strlen(name));
  if (at != NULL && at - zip >= 30 && memcmp(at - 30, "PK\3\4", 4) == 0) {
    *offset = (at - zip) + (off64_t)strlen(name) + (at[-2] | at[-1] << 8);
  }
  munmap((void*)zip, (size_t)st.st_size);
  return fd;
}

// The library by descriptor and offset, then closed.
static void check_dlopen_fd(const char* path) {
  android_dlextinfo ext;
  memset(&ext, 0, sizeof(ext));
  ext.flags = ANDROID_DLEXT_USE_LIBRARY_FD | ANDROID_DLEXT_USE_LIBRARY_FD_OFFSET;
  ext.library_fd = open_library(path, &ext.library_fd_offset);
  void* h = android_dlopen_ext("libnativeext.so", RTLD_NOW, &ext);
  int (*value)(void) = h != NULL ? (int (*)(void))dlsym(h, "nativeext_value") : NULL;
  report("ndk dlopen_ext descriptor in apk %d value %d", ext.library_fd_offset > 0,
         value != NULL ? value() : -1);
  if (h == NULL) report("ndk dlopen_ext descriptor refused: %s", dlerror());
  if (h != NULL) dlclose(h);
  close(ext.library_fd);
}

// As the Chromium linker: libnativeext.so beside this library, at an
// address reserved for it, its RELRO pages written to a file.
static void check_dlopen_ext(void) {
  Dl_info self;
  char path[1024];
  if (dladdr((void*)check_dlopen_ext, &self) == 0) {
    report("ndk dlopen_ext no path");
    return;
  }
  snprintf(path, sizeof(path), "%s", self.dli_fname);
  char* slash = strrchr(path, '/');
  if (slash == NULL) return;
  snprintf(slash + 1, sizeof(path) - (size_t)(slash + 1 - path), "libnativeext.so");
  check_dlopen_fd(path);
  const size_t size = 8 << 20;
  char* reserved = mmap(NULL, size, PROT_NONE, MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
  android_dlextinfo ext;
  memset(&ext, 0, sizeof(ext));
  ext.flags = ANDROID_DLEXT_RESERVED_ADDRESS | ANDROID_DLEXT_WRITE_RELRO;
  ext.reserved_addr = reserved;
  ext.reserved_size = size;
  ext.relro_fd = memfd_create("relro", 0);
  void* h = android_dlopen_ext(path, RTLD_NOW, &ext);
  if (h == NULL) {
    report("ndk dlopen_ext refused: %s", dlerror());
    return;
  }
  int (*value)(void) = (int (*)(void))dlsym(h, "nativeext_value");
  Dl_info at;
  bool inside = value != NULL && dladdr((void*)value, &at) != 0 &&
                (char*)at.dli_fbase >= reserved && (char*)at.dli_fbase < reserved + size;
  report("ndk dlopen_ext value %d inside %d relro %d", value != NULL ? value() : -1, inside,
         lseek(ext.relro_fd, 0, SEEK_END) > 0);
  close(ext.relro_fd);
}

JNIEXPORT jstring JNICALL Java_org_andruna_nativeapp_Native_ndk(JNIEnv* env, jclass cls, jint fd,
                                                                jlong offset, jlong length) {
  (void)cls;
  Clip clip = {fd, offset, length, 0};
  check_formats();
  check_video(&clip, false);
  check_video(&clip, true);
  check_audio(&clip);
  check_codec_info();
  check_muxer(&clip);
  check_unavailable(&clip);
  check_shared_memory(env);
  check_services(env, &clip);
  check_dlopen_ext();
  return (*env)->NewStringUTF(env, g_out);
}
