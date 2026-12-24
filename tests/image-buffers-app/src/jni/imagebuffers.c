// The native half of org.andruna.imagebuffers.MainActivity: OpenGL ES into
// an image reader, a buffer as a texture, and the NDK's AImageReader and
// AHardwareBuffer.

#include <EGL/egl.h>
#include <EGL/eglext.h>
#include <GLES2/gl2.h>
#include <GLES2/gl2ext.h>
#include <android/hardware_buffer.h>
#include <android/hardware_buffer_jni.h>
#include <android/native_window_jni.h>
#include <jni.h>
#include <media/NdkImageReader.h>
#include <stdatomic.h>
#include <stdio.h>
#include <stdlib.h>
#include <unistd.h>

#define JNI(ret, name) JNIEXPORT ret JNICALL Java_org_andruna_imagebuffers_MainActivity_##name

typedef struct {
    EGLDisplay display;
    EGLConfig config;
    EGLContext context;
    EGLSurface surface;
} Gl;

// A context current on `window`, or on a pbuffer without one.
static const char* open_gl(Gl* g, ANativeWindow* window, int w, int h) {
    g->display = eglGetDisplay(EGL_DEFAULT_DISPLAY);
    if (!eglInitialize(g->display, NULL, NULL)) return "eglInitialize";
    const EGLint config[] = {EGL_RENDERABLE_TYPE, EGL_OPENGL_ES2_BIT, EGL_SURFACE_TYPE,
                             window != NULL ? EGL_WINDOW_BIT : EGL_PBUFFER_BIT,
                             EGL_RED_SIZE, 8, EGL_GREEN_SIZE, 8, EGL_BLUE_SIZE, 8,
                             EGL_ALPHA_SIZE, 8, EGL_NONE};
    EGLint n = 0;
    if (!eglChooseConfig(g->display, config, &g->config, 1, &n) || n != 1) return "eglChooseConfig";
    const EGLint context[] = {EGL_CONTEXT_CLIENT_VERSION, 2, EGL_NONE};
    g->context = eglCreateContext(g->display, g->config, EGL_NO_CONTEXT, context);
    const EGLint size[] = {EGL_WIDTH, w, EGL_HEIGHT, h, EGL_NONE};
    g->surface = window != NULL ? eglCreateWindowSurface(g->display, g->config, window, NULL)
                                : eglCreatePbufferSurface(g->display, g->config, size);
    if (g->surface == EGL_NO_SURFACE) return "no EGL surface";
    if (!eglMakeCurrent(g->display, g->surface, g->surface, g->context)) return "eglMakeCurrent";
    return NULL;
}

static void close_gl(Gl* g) {
    eglMakeCurrent(g->display, EGL_NO_SURFACE, EGL_NO_SURFACE, EGL_NO_CONTEXT);
    if (g->surface != EGL_NO_SURFACE) eglDestroySurface(g->display, g->surface);
    eglDestroyContext(g->display, g->context);
}

// The picture: red and green above blue and white. OpenGL counts rows from
// the bottom.
static void draw(int w, int h) {
    static const float colors[4][3] = {{1, 0, 0}, {0, 1, 0}, {0, 0, 1}, {1, 1, 1}};
    glEnable(GL_SCISSOR_TEST);
    for (int i = 0; i < 4; i++) {
        glScissor(i % 2 * w / 2, i / 2 == 0 ? h / 2 : 0, w / 2, h / 2);
        glClearColor(colors[i][0], colors[i][1], colors[i][2], 1);
        glClear(GL_COLOR_BUFFER_BIT);
    }
    glDisable(GL_SCISSOR_TEST);
}

static const char* draw_into(ANativeWindow* window, int w, int h, int64_t time) {
    Gl g = {0};
    const char* error = open_gl(&g, window, w, h);
    if (error == NULL) {
        PFNEGLPRESENTATIONTIMEANDROIDPROC at =
                (PFNEGLPRESENTATIONTIMEANDROIDPROC)eglGetProcAddress("eglPresentationTimeANDROID");
        draw(w, h);
        if (at == NULL || !at(g.display, g.surface, time)) error = "eglPresentationTimeANDROID";
        if (!eglSwapBuffers(g.display, g.surface)) error = "eglSwapBuffers";
    }
    close_gl(&g);
    return error;
}

static const char* name(const uint8_t* p) {
    static _Thread_local char other[4][32];
    static _Thread_local int at;
    const int bits = (p[0] > 247) | (p[1] > 247) << 1 | (p[2] > 247) << 2;
    const int zero = (p[0] < 8) | (p[1] < 8) << 1 | (p[2] < 8) << 2;
    if ((bits | zero) == 7) {
        if (bits == 1) return "red";
        if (bits == 2) return "green";
        if (bits == 4) return "blue";
        if (bits == 7) return "white";
    }
    at = (at + 1) % 4;
    snprintf(other[at], sizeof(other[at]), "(%d %d %d)", p[0], p[1], p[2]);
    return other[at];
}

// The corners of RGBA pixels whose first row is the top one.
static void corners(const uint8_t* data, int row, int w, int h, char* out, size_t size) {
    const uint8_t* p[4];
    for (int i = 0; i < 4; i++) {
        p[i] = data + (h / 4 + i / 2 * h / 2) * row + (w / 4 + i % 2 * w / 2) * 4;
    }
    snprintf(out, size, "%s %s %s %s", name(p[0]), name(p[1]), name(p[2]), name(p[3]));
}

static GLuint shader(GLenum kind, const char* text) {
    GLuint s = glCreateShader(kind);
    glShaderSource(s, 1, &text, NULL);
    glCompileShader(s);
    return s;
}

// Draws the buffer as a texture and reads the corners back.
static const char* sample_buffer(AHardwareBuffer* buffer, int w, int h, char* out, size_t size) {
    Gl g = {0};
    const char* error = open_gl(&g, NULL, w, h);
    if (error != NULL) {
        close_gl(&g);
        return error;
    }
    PFNEGLGETNATIVECLIENTBUFFERANDROIDPROC client =
            (PFNEGLGETNATIVECLIENTBUFFERANDROIDPROC)eglGetProcAddress(
                    "eglGetNativeClientBufferANDROID");
    PFNEGLCREATEIMAGEKHRPROC create =
            (PFNEGLCREATEIMAGEKHRPROC)eglGetProcAddress("eglCreateImageKHR");
    PFNEGLDESTROYIMAGEKHRPROC destroy =
            (PFNEGLDESTROYIMAGEKHRPROC)eglGetProcAddress("eglDestroyImageKHR");
    PFNGLEGLIMAGETARGETTEXTURE2DOESPROC target =
            (PFNGLEGLIMAGETARGETTEXTURE2DOESPROC)eglGetProcAddress("glEGLImageTargetTexture2DOES");
    EGLImageKHR image = client == NULL || create == NULL || target == NULL
            ? EGL_NO_IMAGE_KHR
            : create(g.display, EGL_NO_CONTEXT, EGL_NATIVE_BUFFER_ANDROID, client(buffer), NULL);
    if (image == EGL_NO_IMAGE_KHR) {
        close_gl(&g);
        return "no EGLImage";
    }
    GLuint texture;
    glGenTextures(1, &texture);
    glBindTexture(GL_TEXTURE_2D, texture);
    target(GL_TEXTURE_2D, image);
    glTexParameteri(GL_TEXTURE_2D, GL_TEXTURE_MIN_FILTER, GL_NEAREST);
    glTexParameteri(GL_TEXTURE_2D, GL_TEXTURE_MAG_FILTER, GL_NEAREST);
    GLuint program = glCreateProgram();
    // The texture's first row goes to the bottom, which glReadPixels reads
    // first.
    glAttachShader(program, shader(GL_VERTEX_SHADER,
                                   "attribute vec2 p; varying vec2 t;"
                                   "void main() { t = p * 0.5 + 0.5; gl_Position = vec4(p, 0, 1); }"));
    glAttachShader(program, shader(GL_FRAGMENT_SHADER,
                                   "precision mediump float; varying vec2 t; uniform sampler2D s;"
                                   "void main() { gl_FragColor = texture2D(s, t); }"));
    glBindAttribLocation(program, 0, "p");
    glLinkProgram(program);
    glUseProgram(program);
    static const float quad[] = {-1, -1, 1, -1, -1, 1, 1, 1};
    glEnableVertexAttribArray(0);
    glVertexAttribPointer(0, 2, GL_FLOAT, GL_FALSE, 0, quad);
    glViewport(0, 0, w, h);
    glDrawArrays(GL_TRIANGLE_STRIP, 0, 4);
    uint8_t* pixels = malloc((size_t)w * (size_t)h * 4);
    glReadPixels(0, 0, w, h, GL_RGBA, GL_UNSIGNED_BYTE, pixels);
    if (glGetError() != GL_NO_ERROR) error = "OpenGL ES failed";
    corners(pixels, w * 4, w, h, out, size);
    free(pixels);
    destroy(g.display, image);
    close_gl(&g);
    return error;
}

JNI(jstring, drawWithGl)(JNIEnv* env, jclass c, jobject surface, jint w, jint h, jlong time) {
    (void)c;
    ANativeWindow* window = ANativeWindow_fromSurface(env, surface);
    const char* error = window != NULL ? draw_into(window, w, h, time) : "no window";
    if (window != NULL) ANativeWindow_release(window);
    return error != NULL ? (*env)->NewStringUTF(env, error) : NULL;
}

JNI(jstring, sample)(JNIEnv* env, jclass c, jobject buffer, jint w, jint h) {
    (void)c;
    char out[160];
    const char* error =
            sample_buffer(AHardwareBuffer_fromHardwareBuffer(env, buffer), w, h, out, sizeof(out));
    return (*env)->NewStringUTF(env, error != NULL ? error : out);
}

JNI(jstring, described)(JNIEnv* env, jclass c, jobject buffer) {
    (void)c;
    AHardwareBuffer_Desc d;
    AHardwareBuffer_describe(AHardwareBuffer_fromHardwareBuffer(env, buffer), &d);
    char out[96];
    snprintf(out, sizeof(out), "%ux%u format %u usage %llx", d.width, d.height, d.format,
             (unsigned long long)d.usage);
    return (*env)->NewStringUTF(env, out);
}

JNI(jobject, same)(JNIEnv* env, jclass c, jobject buffer) {
    (void)c;
    return AHardwareBuffer_toHardwareBuffer(env, AHardwareBuffer_fromHardwareBuffer(env, buffer));
}

// A YCbCr buffer: its planes, written and read again.
JNI(jstring, planes)(JNIEnv* env, jclass c) {
    (void)c;
    const AHardwareBuffer_Desc d = {
            .width = 32,
            .height = 16,
            .layers = 1,
            .format = AHARDWAREBUFFER_FORMAT_Y8Cb8Cr8_420,
            .usage = AHARDWAREBUFFER_USAGE_CPU_READ_OFTEN | AHARDWAREBUFFER_USAGE_CPU_WRITE_OFTEN};
    AHardwareBuffer* b = NULL;
    int r = AHardwareBuffer_allocate(&d, &b);
    char out[96];
    if (r != 0) {
        snprintf(out, sizeof(out), "not allocated: %d", r);
        return (*env)->NewStringUTF(env, out);
    }
    int wrong = 0;
    AHardwareBuffer_Planes p;
    for (int pass = 0; pass < 2 && r == 0; pass++) {
        r = AHardwareBuffer_lockPlanes(b, d.usage, -1, NULL, &p);
        for (uint32_t k = 0; r == 0 && k < p.planeCount; k++) {
            const uint32_t half = k == 0 ? 1 : 2;
            for (uint32_t y = 0; y < d.height / half; y++) {
                for (uint32_t x = 0; x < d.width / half; x++) {
                    uint8_t* v = (uint8_t*)p.planes[k].data + y * p.planes[k].rowStride +
                            x * p.planes[k].pixelStride;
                    const uint8_t want = (uint8_t)(k * 80 + y * 5 + x);
                    if (pass == 0) *v = want;
                    if (*v != want) wrong++;
                }
            }
        }
        if (r == 0) r = AHardwareBuffer_unlock(b, NULL);
    }
    snprintf(out, sizeof(out), "%d planes %u wrong %d", r, p.planeCount, wrong);
    AHardwareBuffer_release(b);
    return (*env)->NewStringUTF(env, out);
}

static void on_image(void* context, AImageReader* reader) {
    (void)reader;
    atomic_fetch_add((atomic_int*)context, 1);
}

static void on_removed(void* context, AImageReader* reader, AHardwareBuffer* buffer) {
    (void)reader;
    AHardwareBuffer_Desc d;
    AHardwareBuffer_describe(buffer, &d);
    atomic_store((atomic_int*)context, (int)d.width);
}

static int wait_for(atomic_int* n) {
    for (int i = 0; i < 1000 && atomic_load(n) == 0; i++) usleep(5000);
    return atomic_load(n);
}

JNI(jstring, ndkReader)(JNIEnv* env, jclass c, jint w, jint h) {
    (void)c;
    AImageReader* reader = NULL;
    const uint64_t usage = AHARDWAREBUFFER_USAGE_CPU_READ_OFTEN |
            AHARDWAREBUFFER_USAGE_GPU_FRAMEBUFFER | AHARDWAREBUFFER_USAGE_GPU_SAMPLED_IMAGE;
    int s = AImageReader_newWithUsage(w, h, AIMAGE_FORMAT_RGBA_8888, usage, 2, &reader);
    char out[400], read[160] = "", sampled[160] = "";
    if (s != AMEDIA_OK) {
        snprintf(out, sizeof(out), "no reader: %d", s);
        return (*env)->NewStringUTF(env, out);
    }
    atomic_int images = 0, removed = 0;
    AImageReader_ImageListener image_listener = {&images, on_image};
    AImageReader_setImageListener(reader, &image_listener);
    AImageReader_BufferRemovedListener removed_listener = {&removed, on_removed};
    AImageReader_setBufferRemovedListener(reader, &removed_listener);

    ANativeWindow* window = NULL;
    AImageReader_getWindow(reader, &window);
    const char* error = draw_into(window, w, h, 5000);
    AImage* image = NULL;
    int64_t time = 0;
    if (error == NULL && wait_for(&images) == 0) error = "the listener was not called";
    if (error == NULL && AImageReader_acquireNextImage(reader, &image) != AMEDIA_OK) {
        error = "no image";
    }
    if (error == NULL) {
        uint8_t* data = NULL;
        int length = 0;
        int32_t row = 0;
        AHardwareBuffer* buffer = NULL;
        AImage_getTimestamp(image, &time);
        if (AImage_getPlaneData(image, 0, &data, &length) != AMEDIA_OK ||
            AImage_getPlaneRowStride(image, 0, &row) != AMEDIA_OK) {
            error = "no plane";
        } else {
            corners(data, row, w, h, read, sizeof(read));
        }
        if (AImage_getHardwareBuffer(image, &buffer) != AMEDIA_OK) {
            error = "no buffer";
        } else if (error == NULL) {
            error = sample_buffer(buffer, w, h, sampled, sizeof(sampled));
        }
        AImage_delete(image);
    }
    // The producer is gone, and now the last of its buffers is.
    const int width = error == NULL ? wait_for(&removed) : 0;
    snprintf(out, sizeof(out), "%s%s at %lld, sampled %s, removed %d", error != NULL ? error : "",
             read, (long long)time, sampled, width);
    AImageReader_delete(reader);
    return (*env)->NewStringUTF(env, out);
}
