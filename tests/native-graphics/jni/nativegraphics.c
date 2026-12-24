// A NativeActivity drawing with the NDK's graphics paths
// (docs/decisions/0121), checked by crates/andruna-sysd/tests/native_graphics.rs
// in a screenshot of its window:
//
// - the window's buffers are a quarter of the window in each direction
//   (ANativeWindow_setBuffersGeometry), which the compositor stretches to
//   the window;
// - every frame is drawn when AChoreographer calls back (the first frame
//   too: until then the window shows the splash);
// - "cpu" (the default): ANativeWindow_lock in RGB_565, unlockAndPost;
//   "egl" (meta-data org.andruna.native.mode): EGL and GLES 2 with
//   scissored clears;
// - the left half is blue; the right half is green when an
//   android.graphics.Bitmap made through JNI was filled with
//   AndroidBitmap_lockPixels and reads back the color with getPixel, red
//   otherwise;
// - "sc" draws as "cpu" and shows, above the window's content in its middle,
//   a layer of its own (ASurfaceControl_createFromWindow) whose buffer is an
//   AHardwareBuffer holding the asset quadrants.png decoded by AImageDecoder:
//   four colored quadrants, magenta, yellow, cyan and white.
// - "vk" loads libvulkan.so with dlopen, as engines do, and draws with it
//   into a swapchain of a quarter of the window (docs/decisions/0265).
//   Where the system reports no Vulkan it draws as "cpu". The right half is
//   red when what the system reports and what loads do not agree.
//
// Progress is logged under the tag NativeGraphics.

#include <EGL/egl.h>
#include <GLES2/gl2.h>
#include <android/asset_manager.h>
#include <android/bitmap.h>
#include <android/choreographer.h>
#include <android/hardware_buffer.h>
#include <android/imagedecoder.h>
#include <android/surface_control.h>
#include <android/log.h>
#include <android/native_activity.h>
#include <android/native_window.h>
#include <dlfcn.h>
#include <jni.h>
#include <stdint.h>
#include <string.h>

#define VK_NO_PROTOTYPES
#define VK_USE_PLATFORM_ANDROID_KHR
#include <vulkan/vulkan.h>

#define TAG "NativeGraphics"
#define LOG(...) __android_log_print(ANDROID_LOG_INFO, TAG, __VA_ARGS__)

#define BITMAP_COLOR 0xFF4CAF50u  // ARGB, what the bitmap check fills

struct app {
  ANativeActivity* activity;
  ANativeWindow* window;
  int egl;
  int sc;  // "sc" mode: a layer of its own
  int vk;  // "vk" mode, on a system with Vulkan
  int bitmap_ok;
  int32_t window_w, window_h;  // the window's size before the buffers' geometry
  ASurfaceControl* layer;
  int frames;
  EGLDisplay dpy;
  EGLSurface surface;
  EGLContext ctx;
};

static struct app g_app;

// Makes a 4x4 ARGB_8888 Bitmap through JNI, fills it through
// AndroidBitmap_lockPixels and reads one pixel back with getPixel.
static int check_bitmap(JNIEnv* env) {
  jclass bitmap_class = (*env)->FindClass(env, "android/graphics/Bitmap");
  jclass config_class = (*env)->FindClass(env, "android/graphics/Bitmap$Config");
  if (!bitmap_class || !config_class) return 0;
  jfieldID argb = (*env)->GetStaticFieldID(env, config_class, "ARGB_8888",
                                           "Landroid/graphics/Bitmap$Config;");
  jobject config = (*env)->GetStaticObjectField(env, config_class, argb);
  jmethodID create = (*env)->GetStaticMethodID(
      env, bitmap_class, "createBitmap",
      "(IILandroid/graphics/Bitmap$Config;)Landroid/graphics/Bitmap;");
  jobject bitmap = (*env)->CallStaticObjectMethod(env, bitmap_class, create, 4, 4, config);
  if ((*env)->ExceptionCheck(env) || !bitmap) {
    (*env)->ExceptionClear(env);
    return 0;
  }
  AndroidBitmapInfo info;
  if (AndroidBitmap_getInfo(env, bitmap, &info) != ANDROID_BITMAP_RESULT_SUCCESS) return 0;
  LOG("bitmap %ux%u stride %u format %d", info.width, info.height, info.stride, info.format);
  void* pixels = NULL;
  if (AndroidBitmap_lockPixels(env, bitmap, &pixels) != ANDROID_BITMAP_RESULT_SUCCESS || !pixels) {
    return 0;
  }
  // RGBA_8888 in memory: R, G, B, A.
  for (uint32_t y = 0; y < info.height; y++) {
    uint8_t* row = (uint8_t*)pixels + y * info.stride;
    for (uint32_t x = 0; x < info.width; x++) {
      row[4 * x + 0] = (BITMAP_COLOR >> 16) & 0xFF;
      row[4 * x + 1] = (BITMAP_COLOR >> 8) & 0xFF;
      row[4 * x + 2] = BITMAP_COLOR & 0xFF;
      row[4 * x + 3] = 0xFF;
    }
  }
  AndroidBitmap_unlockPixels(env, bitmap);
  jmethodID get_pixel = (*env)->GetMethodID(env, bitmap_class, "getPixel", "(II)I");
  jint px = (*env)->CallIntMethod(env, bitmap, get_pixel, 2, 2);
  (*env)->ExceptionClear(env);
  LOG("bitmap pixel %08x", (unsigned)px);
  return (uint32_t)px == BITMAP_COLOR;
}

static uint16_t rgb565(uint32_t argb) {
  return (uint16_t)((((argb >> 16) & 0xF8) << 8) | (((argb >> 8) & 0xFC) << 3) |
                    ((argb & 0xFF) >> 3));
}

static void draw_cpu(struct app* a) {
  ANativeWindow_Buffer buf;
  if (ANativeWindow_lock(a->window, &buf, NULL) != 0) {
    LOG("ANativeWindow_lock failed");
    return;
  }
  uint16_t left = rgb565(0xFF0000FFu);
  uint16_t right = rgb565(a->bitmap_ok ? 0xFF00FF00u : 0xFFFF0000u);
  for (int y = 0; y < buf.height; y++) {
    uint16_t* row = (uint16_t*)buf.bits + y * buf.stride;
    for (int x = 0; x < buf.width; x++) row[x] = x < buf.width / 2 ? left : right;
  }
  ANativeWindow_unlockAndPost(a->window);
}

static int start_egl(struct app* a) {
  a->dpy = eglGetDisplay(EGL_DEFAULT_DISPLAY);
  if (!eglInitialize(a->dpy, NULL, NULL)) return 0;
  const EGLint attribs[] = {EGL_RED_SIZE, 8, EGL_GREEN_SIZE, 8, EGL_BLUE_SIZE, 8,
                            EGL_RENDERABLE_TYPE, EGL_OPENGL_ES2_BIT, EGL_SURFACE_TYPE,
                            EGL_WINDOW_BIT, EGL_NONE};
  EGLConfig config;
  EGLint n = 0;
  if (!eglChooseConfig(a->dpy, attribs, &config, 1, &n) || n == 0) return 0;
  const EGLint ctx_attribs[] = {EGL_CONTEXT_CLIENT_VERSION, 2, EGL_NONE};
  a->ctx = eglCreateContext(a->dpy, config, EGL_NO_CONTEXT, ctx_attribs);
  a->surface = eglCreateWindowSurface(a->dpy, config, a->window, NULL);
  if (a->ctx == EGL_NO_CONTEXT || a->surface == EGL_NO_SURFACE) return 0;
  return eglMakeCurrent(a->dpy, a->surface, a->surface, a->ctx);
}

static void draw_egl(struct app* a) {
  EGLint w = 0, h = 0;
  eglQuerySurface(a->dpy, a->surface, EGL_WIDTH, &w);
  eglQuerySurface(a->dpy, a->surface, EGL_HEIGHT, &h);
  glViewport(0, 0, w, h);
  glEnable(GL_SCISSOR_TEST);
  glScissor(0, 0, w / 2, h);
  glClearColor(0, 0, 1, 1);
  glClear(GL_COLOR_BUFFER_BIT);
  glScissor(w / 2, 0, w - w / 2, h);
  if (a->bitmap_ok) {
    glClearColor(0, 1, 0, 1);
  } else {
    glClearColor(1, 0, 0, 1);
  }
  glClear(GL_COLOR_BUFFER_BIT);
  glDisable(GL_SCISSOR_TEST);
  eglSwapBuffers(a->dpy, a->surface);
}

// ---- vk ----
static PFN_vkGetInstanceProcAddr g_gipa;
static struct {
  VkInstance inst;
  VkPhysicalDevice pd;
  VkDevice dev;
  VkQueue queue;
  uint32_t family;
  VkSurfaceKHR surface;
  VkSwapchainKHR swapchain;
  VkExtent2D size;
  VkImage images[8];
  VkBuffer pixels;
  VkDeviceMemory memory;
  VkCommandPool pool;
  VkCommandBuffer cb;
  VkSemaphore acquired, drawn;
  VkFence fence;
} g_vk;

#define VK(name) ((PFN_##name)g_gipa(g_vk.inst, #name))
#define TRY(e)                          \
  do {                                  \
    VkResult r_ = (e);                  \
    if (r_ != VK_SUCCESS) {             \
      LOG("vulkan: %s gave %d", #e, r_); \
      return 0;                         \
    }                                   \
  } while (0)

static int has_feature(ANativeActivity* activity, const char* name, int version) {
  JNIEnv* env = activity->env;
  jclass cls = (*env)->GetObjectClass(env, activity->clazz);
  jmethodID pm_m = (*env)->GetMethodID(env, cls, "getPackageManager",
                                       "()Landroid/content/pm/PackageManager;");
  jobject pm = (*env)->CallObjectMethod(env, activity->clazz, pm_m);
  jmethodID has = (*env)->GetMethodID(env, (*env)->GetObjectClass(env, pm), "hasSystemFeature",
                                      "(Ljava/lang/String;I)Z");
  jboolean r = (*env)->CallBooleanMethod(env, pm, has, (*env)->NewStringUTF(env, name), version);
  if ((*env)->ExceptionCheck(env)) {
    (*env)->ExceptionClear(env);
    return 0;
  }
  return r;
}

// Whether to draw with Vulkan; *agree is 0 when the system's features and
// its library say different things.
static int find_vulkan(ANativeActivity* activity, int* agree) {
  int level = has_feature(activity, "android.hardware.vulkan.level", 0);
  int v1_0_3 = has_feature(activity, "android.hardware.vulkan.version", VK_MAKE_VERSION(1, 0, 3));
  int later = has_feature(activity, "android.hardware.vulkan.version", VK_MAKE_VERSION(9, 0, 0));
  void* lib = dlopen("libvulkan.so", RTLD_NOW);
  LOG("vulkan: level %d, version 1.0.3 %d, version 9 %d, library %s", level, v1_0_3, later,
      lib ? "loaded" : dlerror());
  *agree = level == v1_0_3 && level == (lib != NULL) && !later;
  if (!lib || !level) return 0;
  g_gipa = (PFN_vkGetInstanceProcAddr)dlsym(lib, "vkGetInstanceProcAddr");
  return g_gipa != NULL;
}

static int start_vulkan(struct app* a) {
  const char* const inst_ext[] = {"VK_KHR_surface", "VK_KHR_android_surface"};
  const char* const dev_ext[] = {"VK_KHR_swapchain"};
  VkApplicationInfo ai = {VK_STRUCTURE_TYPE_APPLICATION_INFO, 0, TAG, 1, TAG, 1, VK_API_VERSION_1_0};
  VkInstanceCreateInfo ii = {VK_STRUCTURE_TYPE_INSTANCE_CREATE_INFO, 0, 0, &ai, 0, 0, 2, inst_ext};
  TRY(VK(vkCreateInstance)(&ii, 0, &g_vk.inst));
  uint32_t n = 1;
  VkResult r = VK(vkEnumeratePhysicalDevices)(g_vk.inst, &n, &g_vk.pd);
  if ((r != VK_SUCCESS && r != VK_INCOMPLETE) || n != 1) return 0;
  VkPhysicalDeviceProperties props;
  VK(vkGetPhysicalDeviceProperties)(g_vk.pd, &props);
  VkAndroidSurfaceCreateInfoKHR si = {VK_STRUCTURE_TYPE_ANDROID_SURFACE_CREATE_INFO_KHR, 0, 0, a->window};
  TRY(VK(vkCreateAndroidSurfaceKHR)(g_vk.inst, &si, 0, &g_vk.surface));
  VkQueueFamilyProperties qf[16];
  n = 16;
  VK(vkGetPhysicalDeviceQueueFamilyProperties)(g_vk.pd, &n, qf);
  while (g_vk.family < n && !(qf[g_vk.family].queueFlags & VK_QUEUE_GRAPHICS_BIT)) g_vk.family++;
  VkBool32 presents = 0;
  TRY(VK(vkGetPhysicalDeviceSurfaceSupportKHR)(g_vk.pd, g_vk.family, g_vk.surface, &presents));
  if (!presents) return 0;
  float priority = 1;
  VkDeviceQueueCreateInfo qi = {VK_STRUCTURE_TYPE_DEVICE_QUEUE_CREATE_INFO, 0, 0, g_vk.family, 1, &priority};
  VkDeviceCreateInfo di = {VK_STRUCTURE_TYPE_DEVICE_CREATE_INFO, 0, 0, 1, &qi, 0, 0, 1, dev_ext};
  TRY(VK(vkCreateDevice)(g_vk.pd, &di, 0, &g_vk.dev));
  VK(vkGetDeviceQueue)(g_vk.dev, g_vk.family, 0, &g_vk.queue);
  VkSurfaceCapabilitiesKHR caps;
  TRY(VK(vkGetPhysicalDeviceSurfaceCapabilitiesKHR)(g_vk.pd, g_vk.surface, &caps));
  g_vk.size = (VkExtent2D){caps.currentExtent.width / 4, caps.currentExtent.height / 4};
  VkSwapchainCreateInfoKHR ci = {VK_STRUCTURE_TYPE_SWAPCHAIN_CREATE_INFO_KHR, 0, 0, g_vk.surface,
                                 caps.minImageCount, VK_FORMAT_R8G8B8A8_UNORM,
                                 VK_COLOR_SPACE_SRGB_NONLINEAR_KHR, g_vk.size, 1, VK_IMAGE_USAGE_TRANSFER_DST_BIT};
  ci.preTransform = caps.currentTransform;
  ci.compositeAlpha = VK_COMPOSITE_ALPHA_INHERIT_BIT_KHR;
  ci.presentMode = VK_PRESENT_MODE_FIFO_KHR;
  TRY(VK(vkCreateSwapchainKHR)(g_vk.dev, &ci, 0, &g_vk.swapchain));
  n = 8;
  TRY(VK(vkGetSwapchainImagesKHR)(g_vk.dev, g_vk.swapchain, &n, g_vk.images));

  // The picture, copied into every image.
  VkDeviceSize bytes = (VkDeviceSize)g_vk.size.width * g_vk.size.height * 4;
  VkBufferCreateInfo bi = {VK_STRUCTURE_TYPE_BUFFER_CREATE_INFO, 0, 0, bytes, VK_BUFFER_USAGE_TRANSFER_SRC_BIT};
  TRY(VK(vkCreateBuffer)(g_vk.dev, &bi, 0, &g_vk.pixels));
  VkMemoryRequirements mr;
  VK(vkGetBufferMemoryRequirements)(g_vk.dev, g_vk.pixels, &mr);
  VkPhysicalDeviceMemoryProperties mp;
  VK(vkGetPhysicalDeviceMemoryProperties)(g_vk.pd, &mp);
  const VkMemoryPropertyFlags want = VK_MEMORY_PROPERTY_HOST_VISIBLE_BIT | VK_MEMORY_PROPERTY_HOST_COHERENT_BIT;
  uint32_t t = 0;
  while (t < mp.memoryTypeCount &&
         !((mr.memoryTypeBits >> t & 1) && (mp.memoryTypes[t].propertyFlags & want) == want)) {
    t++;
  }
  VkMemoryAllocateInfo mi = {VK_STRUCTURE_TYPE_MEMORY_ALLOCATE_INFO, 0, mr.size, t};
  TRY(VK(vkAllocateMemory)(g_vk.dev, &mi, 0, &g_vk.memory));
  TRY(VK(vkBindBufferMemory)(g_vk.dev, g_vk.pixels, g_vk.memory, 0));
  uint32_t* p;
  TRY(VK(vkMapMemory)(g_vk.dev, g_vk.memory, 0, VK_WHOLE_SIZE, 0, (void**)&p));
  for (uint32_t y = 0; y < g_vk.size.height; y++) {
    for (uint32_t x = 0; x < g_vk.size.width; x++) {
      // RGBA in memory: blue, then green or red.
      *p++ = x < g_vk.size.width / 2 ? 0xFFFF0000u : a->bitmap_ok ? 0xFF00FF00u : 0xFF0000FFu;
    }
  }
  VkCommandPoolCreateInfo pi = {VK_STRUCTURE_TYPE_COMMAND_POOL_CREATE_INFO, 0,
                                VK_COMMAND_POOL_CREATE_RESET_COMMAND_BUFFER_BIT, g_vk.family};
  TRY(VK(vkCreateCommandPool)(g_vk.dev, &pi, 0, &g_vk.pool));
  VkCommandBufferAllocateInfo ca = {VK_STRUCTURE_TYPE_COMMAND_BUFFER_ALLOCATE_INFO, 0, g_vk.pool,
                                    VK_COMMAND_BUFFER_LEVEL_PRIMARY, 1};
  TRY(VK(vkAllocateCommandBuffers)(g_vk.dev, &ca, &g_vk.cb));
  VkSemaphoreCreateInfo sm = {VK_STRUCTURE_TYPE_SEMAPHORE_CREATE_INFO};
  VkFenceCreateInfo fi = {VK_STRUCTURE_TYPE_FENCE_CREATE_INFO};
  TRY(VK(vkCreateSemaphore)(g_vk.dev, &sm, 0, &g_vk.acquired));
  TRY(VK(vkCreateSemaphore)(g_vk.dev, &sm, 0, &g_vk.drawn));
  TRY(VK(vkCreateFence)(g_vk.dev, &fi, 0, &g_vk.fence));
  LOG("vulkan: %s, api %u.%u, swapchain %ux%u", props.deviceName, VK_VERSION_MAJOR(props.apiVersion),
      VK_VERSION_MINOR(props.apiVersion), g_vk.size.width, g_vk.size.height);
  return 1;
}

static void image_barrier(VkImage image, VkImageLayout from, VkImageLayout to) {
  VkImageMemoryBarrier b = {VK_STRUCTURE_TYPE_IMAGE_MEMORY_BARRIER, 0, VK_ACCESS_TRANSFER_WRITE_BIT,
                            VK_ACCESS_TRANSFER_WRITE_BIT, from, to, VK_QUEUE_FAMILY_IGNORED,
                            VK_QUEUE_FAMILY_IGNORED, image, {VK_IMAGE_ASPECT_COLOR_BIT, 0, 1, 0, 1}};
  VK(vkCmdPipelineBarrier)(g_vk.cb, VK_PIPELINE_STAGE_TRANSFER_BIT, VK_PIPELINE_STAGE_TRANSFER_BIT, 0,
                           0, 0, 0, 0, 1, &b);
}

static int draw_vulkan(void) {
  uint32_t i;
  TRY(VK(vkAcquireNextImageKHR)(g_vk.dev, g_vk.swapchain, UINT64_MAX, g_vk.acquired, 0, &i));
  VkCommandBufferBeginInfo bi = {VK_STRUCTURE_TYPE_COMMAND_BUFFER_BEGIN_INFO};
  TRY(VK(vkBeginCommandBuffer)(g_vk.cb, &bi));
  image_barrier(g_vk.images[i], VK_IMAGE_LAYOUT_UNDEFINED, VK_IMAGE_LAYOUT_TRANSFER_DST_OPTIMAL);
  VkBufferImageCopy c = {0, 0, 0, {VK_IMAGE_ASPECT_COLOR_BIT, 0, 0, 1}, {0}, {g_vk.size.width, g_vk.size.height, 1}};
  VK(vkCmdCopyBufferToImage)(g_vk.cb, g_vk.pixels, g_vk.images[i], VK_IMAGE_LAYOUT_TRANSFER_DST_OPTIMAL, 1, &c);
  image_barrier(g_vk.images[i], VK_IMAGE_LAYOUT_TRANSFER_DST_OPTIMAL, VK_IMAGE_LAYOUT_PRESENT_SRC_KHR);
  TRY(VK(vkEndCommandBuffer)(g_vk.cb));
  VkPipelineStageFlags stage = VK_PIPELINE_STAGE_TRANSFER_BIT;
  VkSubmitInfo si = {VK_STRUCTURE_TYPE_SUBMIT_INFO, 0, 1, &g_vk.acquired, &stage, 1, &g_vk.cb, 1, &g_vk.drawn};
  TRY(VK(vkQueueSubmit)(g_vk.queue, 1, &si, g_vk.fence));
  VkPresentInfoKHR pi = {VK_STRUCTURE_TYPE_PRESENT_INFO_KHR, 0, 1, &g_vk.drawn, 1, &g_vk.swapchain, &i};
  TRY(VK(vkQueuePresentKHR)(g_vk.queue, &pi));
  TRY(VK(vkWaitForFences)(g_vk.dev, 1, &g_vk.fence, VK_TRUE, UINT64_MAX));
  TRY(VK(vkResetFences)(g_vk.dev, 1, &g_vk.fence));
  return 1;
}

static void end_vulkan(void) {
  if (g_vk.dev) {
    VK(vkDeviceWaitIdle)(g_vk.dev);
    VK(vkDestroyFence)(g_vk.dev, g_vk.fence, 0);
    VK(vkDestroySemaphore)(g_vk.dev, g_vk.acquired, 0);
    VK(vkDestroySemaphore)(g_vk.dev, g_vk.drawn, 0);
    VK(vkDestroyCommandPool)(g_vk.dev, g_vk.pool, 0);
    VK(vkDestroyBuffer)(g_vk.dev, g_vk.pixels, 0);
    VK(vkFreeMemory)(g_vk.dev, g_vk.memory, 0);
    VK(vkDestroySwapchainKHR)(g_vk.dev, g_vk.swapchain, 0);
    VK(vkDestroyDevice)(g_vk.dev, 0);
  }
  if (g_vk.inst) {
    VK(vkDestroySurfaceKHR)(g_vk.inst, g_vk.surface, 0);
    VK(vkDestroyInstance)(g_vk.inst, 0);
  }
  memset(&g_vk, 0, sizeof(g_vk));
}

static void on_complete(void* context, ASurfaceTransactionStats* stats) {
  (void)context;
  ASurfaceControl** controls = NULL;
  size_t n = 0;
  ASurfaceTransactionStats_getASurfaceControls(stats, &controls, &n);
  ASurfaceTransactionStats_releaseASurfaceControls(controls);
  LOG("surface transaction complete: %zu controls, latch time %s, present fence %d", n,
      ASurfaceTransactionStats_getLatchTime(stats) > 0 ? "set" : "unset",
      ASurfaceTransactionStats_getPresentFenceFd(stats));
}

// Decodes the asset quadrants.png into a new AHardwareBuffer; null on failure.
static AHardwareBuffer* decode_asset(struct app* a) {
  AAsset* asset = AAssetManager_open(a->activity->assetManager, "quadrants.png",
                                     AASSET_MODE_STREAMING);
  if (!asset) {
    LOG("image decoder: no asset quadrants.png");
    return NULL;
  }
  AImageDecoder* decoder = NULL;
  int r = AImageDecoder_createFromAAsset(asset, &decoder);
  if (r != ANDROID_IMAGE_DECODER_SUCCESS) {
    LOG("image decoder: create failed: %s", AImageDecoder_resultToString(r));
    AAsset_close(asset);
    return NULL;
  }
  const AImageDecoderHeaderInfo* info = AImageDecoder_getHeaderInfo(decoder);
  int32_t w = AImageDecoderHeaderInfo_getWidth(info), h = AImageDecoderHeaderInfo_getHeight(info);
  LOG("image decoder: %dx%d %s, format %d", w, h, AImageDecoderHeaderInfo_getMimeType(info),
      AImageDecoderHeaderInfo_getAndroidBitmapFormat(info));
  AHardwareBuffer_Desc desc = {
      .width = (uint32_t)w,
      .height = (uint32_t)h,
      .layers = 1,
      .format = AHARDWAREBUFFER_FORMAT_R8G8B8A8_UNORM,
      .usage = AHARDWAREBUFFER_USAGE_CPU_WRITE_OFTEN | AHARDWAREBUFFER_USAGE_CPU_READ_OFTEN |
               AHARDWAREBUFFER_USAGE_GPU_SAMPLED_IMAGE | AHARDWAREBUFFER_USAGE_COMPOSER_OVERLAY,
  };
  AHardwareBuffer* buffer = NULL;
  void* pixels = NULL;
  if (AHardwareBuffer_allocate(&desc, &buffer) != 0 ||
      AHardwareBuffer_lock(buffer, AHARDWAREBUFFER_USAGE_CPU_WRITE_OFTEN, -1, NULL, &pixels) !=
          0) {
    LOG("image decoder: no hardware buffer");
    AImageDecoder_delete(decoder);
    AAsset_close(asset);
    if (buffer) AHardwareBuffer_release(buffer);
    return NULL;
  }
  AHardwareBuffer_describe(buffer, &desc);
  size_t stride = (size_t)desc.stride * 4;
  r = AImageDecoder_decodeImage(decoder, pixels, stride, stride * desc.height);
  AHardwareBuffer_unlock(buffer, NULL);
  LOG("image decoder: decoded %dx%d into a hardware buffer (stride %u, minimum %zu): %s", w, h,
      desc.stride, AImageDecoder_getMinimumStride(decoder), AImageDecoder_resultToString(r));
  AImageDecoder_delete(decoder);
  AAsset_close(asset);
  if (r != ANDROID_IMAGE_DECODER_SUCCESS) {
    AHardwareBuffer_release(buffer);
    return NULL;
  }
  return buffer;
}

// A layer of its own above the window's content, in its middle.
static void show_layer(struct app* a) {
  AHardwareBuffer* buffer = decode_asset(a);
  if (!buffer) return;
  AHardwareBuffer_Desc desc;
  AHardwareBuffer_describe(buffer, &desc);
  a->layer = ASurfaceControl_createFromWindow(a->window, "nativegraphics-layer");
  if (!a->layer) {
    LOG("surface control: createFromWindow failed");
    AHardwareBuffer_release(buffer);
    return;
  }
  int32_t x = (a->window_w - (int32_t)desc.width) / 2, y = (a->window_h - (int32_t)desc.height) / 2;
  ASurfaceTransaction* t = ASurfaceTransaction_create();
  ASurfaceTransaction_setBuffer(t, a->layer, buffer, -1);
  ASurfaceTransaction_setBufferTransparency(t, a->layer, ASURFACE_TRANSACTION_TRANSPARENCY_OPAQUE);
  ASurfaceTransaction_setPosition(t, a->layer, x, y);
  ASurfaceTransaction_setZOrder(t, a->layer, 1);
  ASurfaceTransaction_setVisibility(t, a->layer, ASURFACE_TRANSACTION_VISIBILITY_SHOW);
  ASurfaceTransaction_setOnComplete(t, a, on_complete);
  ASurfaceTransaction_apply(t);
  ASurfaceTransaction_delete(t);
  AHardwareBuffer_release(buffer);
  LOG("surface control: layer %ux%u at %d,%d", desc.width, desc.height, x, y);
}

static void on_frame(int64_t frame_time_nanos, void* data) {
  struct app* a = data;
  (void)frame_time_nanos;
  if (!a->window) return;
  if (a->egl) {
    draw_egl(a);
  } else if (a->vk) {
    if (!draw_vulkan()) return;
  } else {
    draw_cpu(a);
  }
  if (a->frames++ == 0) {
    int32_t w = ANativeWindow_getWidth(a->window), h = ANativeWindow_getHeight(a->window);
    LOG("first frame from AChoreographer: %s, buffers %dx%d", a->egl ? "egl" : a->vk ? "vulkan" : "cpu", w, h);
  }
  // The layer once the window has shown a frame.
  if (a->sc && a->frames == 2 && !a->layer) show_layer(a);
  // A few frames, each from the next vsync.
  if (a->frames < 30) AChoreographer_postFrameCallback64(AChoreographer_getInstance(), on_frame, a);
}

static void on_window_created(ANativeActivity* activity, ANativeWindow* window) {
  struct app* a = activity->instance;
  a->window = window;
  int32_t w = ANativeWindow_getWidth(window), h = ANativeWindow_getHeight(window);
  a->window_w = w;
  a->window_h = h;
  if (a->vk) {
    if (!start_vulkan(a)) return;
    a->frames = 0;
    AChoreographer_postFrameCallback64(AChoreographer_getInstance(), on_frame, a);
    return;
  }
  int32_t format = a->egl ? 0 : WINDOW_FORMAT_RGB_565;
  int r = ANativeWindow_setBuffersGeometry(window, w / 4 > 0 ? w / 4 : 1, h / 4 > 0 ? h / 4 : 1,
                                           format);
  ANativeWindow_setFrameRate(window, 60.0f, ANATIVEWINDOW_FRAME_RATE_COMPATIBILITY_DEFAULT);
  LOG("window %dx%d, buffers set to %dx%d: %d, format %d", w, h, w / 4, h / 4, r,
      ANativeWindow_getFormat(window));
  if (a->egl && !start_egl(a)) {
    LOG("EGL failed: 0x%x", eglGetError());
    return;
  }
  a->frames = 0;
  AChoreographer_postFrameCallback64(AChoreographer_getInstance(), on_frame, a);
}

static void on_window_destroyed(ANativeActivity* activity, ANativeWindow* window) {
  struct app* a = activity->instance;
  (void)window;
  if (a->layer) {
    ASurfaceControl_release(a->layer);
    a->layer = NULL;
  }
  if (a->vk) end_vulkan();
  if (a->egl && a->dpy != EGL_NO_DISPLAY) {
    eglMakeCurrent(a->dpy, EGL_NO_SURFACE, EGL_NO_SURFACE, EGL_NO_CONTEXT);
    if (a->surface != EGL_NO_SURFACE) eglDestroySurface(a->dpy, a->surface);
    if (a->ctx != EGL_NO_CONTEXT) eglDestroyContext(a->dpy, a->ctx);
    a->surface = EGL_NO_SURFACE;
    a->ctx = EGL_NO_CONTEXT;
  }
  a->window = NULL;
}

// The activity's meta-data org.andruna.native.mode ("cpu", "egl", "sc" or "vk").
static int mode_is(ANativeActivity* activity, const char* mode) {
  JNIEnv* env = activity->env;
  jclass cls = (*env)->GetObjectClass(env, activity->clazz);
  jmethodID pm_m = (*env)->GetMethodID(env, cls, "getPackageManager",
                                       "()Landroid/content/pm/PackageManager;");
  jmethodID cn_m = (*env)->GetMethodID(env, cls, "getComponentName",
                                       "()Landroid/content/ComponentName;");
  jobject pm = (*env)->CallObjectMethod(env, activity->clazz, pm_m);
  jobject cn = (*env)->CallObjectMethod(env, activity->clazz, cn_m);
  jclass pm_class = (*env)->GetObjectClass(env, pm);
  jmethodID info_m = (*env)->GetMethodID(env, pm_class, "getActivityInfo",
                                         "(Landroid/content/ComponentName;I)"
                                         "Landroid/content/pm/ActivityInfo;");
  jobject info = (*env)->CallObjectMethod(env, pm, info_m, cn, 0x80 /* GET_META_DATA */);
  int egl = 0;
  if (!(*env)->ExceptionCheck(env) && info) {
    jclass info_class = (*env)->GetObjectClass(env, info);
    jfieldID meta_f = (*env)->GetFieldID(env, info_class, "metaData", "Landroid/os/Bundle;");
    jobject meta = (*env)->GetObjectField(env, info, meta_f);
    if (meta) {
      jclass bundle = (*env)->GetObjectClass(env, meta);
      jmethodID get = (*env)->GetMethodID(env, bundle, "getString",
                                          "(Ljava/lang/String;)Ljava/lang/String;");
      jstring key = (*env)->NewStringUTF(env, "org.andruna.native.mode");
      jstring v = (*env)->CallObjectMethod(env, meta, get, key);
      if (v) {
        const char* s = (*env)->GetStringUTFChars(env, v, NULL);
        egl = s && strcmp(s, mode) == 0;
        (*env)->ReleaseStringUTFChars(env, v, s);
      }
    }
  }
  (*env)->ExceptionClear(env);
  return egl;
}

JNIEXPORT void ANativeActivity_onCreate(ANativeActivity* activity, void* saved, size_t size) {
  (void)saved;
  (void)size;
  memset(&g_app, 0, sizeof(g_app));
  g_app.activity = activity;
  g_app.dpy = EGL_NO_DISPLAY;
  g_app.surface = EGL_NO_SURFACE;
  g_app.ctx = EGL_NO_CONTEXT;
  activity->instance = &g_app;
  g_app.egl = mode_is(activity, "egl");
  g_app.sc = mode_is(activity, "sc");
  g_app.bitmap_ok = check_bitmap(activity->env);
  if (mode_is(activity, "vk")) {
    int agree;
    g_app.vk = find_vulkan(activity, &agree);
    g_app.bitmap_ok &= agree;
  }
  LOG("onCreate: mode %s, checks %s", g_app.egl ? "egl" : g_app.sc ? "sc" : g_app.vk ? "vk" : "cpu",
      g_app.bitmap_ok ? "ok" : "failed");
  activity->callbacks->onNativeWindowCreated = on_window_created;
  activity->callbacks->onNativeWindowDestroyed = on_window_destroyed;
}
