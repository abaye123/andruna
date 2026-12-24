// Vulkan as an Android app uses it, built freestanding (no libc) as Android
// ELF by tools/build_guest.py and run by tests/guest.rs through
// andruna-linker, x86_64 directly and arm64 through the translation.
//
//   vk_test               every check, windows never shown
//   vk_test show <frames> draws in a visible window, resized half way
//   vk_test window        draws in the task window Andruna gives, with a new
//                         swapchain for each new size, until it is closed
//
//   vk_test lost [poll]   the device is lost with a present
//                         (ANDRUNA_VULKAN_LOSE): the acquire that waits
//                         for ever, or polls, says so, and the window takes
//                         a new device
//   vk_test etc2          copies random blocks into images of the ten ETC2 and
//                         EAC formats and keeps the texels they give, which
//                         vk_host writes to its standard output
//
// Every frame is drawn with a pipeline: red above, blue below, and a green
// square in the middle. Before presenting, the program reads three pixels
// of the image back. Exit code 0, or the line of the first failed check.
//
// arm64 code runs as a library of an x86_64 process on an x64 PC, so the
// same source is also built as libvktest.so, and as vk_host (VK_HOST), which
// loads that library and calls its main:
//
//   vk_host <library> [arguments of vk_test]

#include <stdint.h>
#include <stddef.h>

#ifdef VK_HOST
void *dlopen(const char *name, int flags);
void *dlsym(void *lib, const char *name);
long write(int fd, const void *p, size_t n);
int main(int argc, char **argv) {
  void *lib = argc > 1 ? dlopen(argv[1], 2) : 0;
  int (*run)(int, char **) = lib ? (int (*)(int, char **))dlsym(lib, "main") : 0;
  int r = run ? run(argc - 1, argv + 1) : 250;
  const char *p = lib ? dlsym(lib, "texels") : 0;
  size_t *n = lib ? dlsym(lib, "texel_bytes") : 0;
  while (r == 0 && p && n && *n) {
    long w = write(1, p, *n);
    if (w <= 0) return 251;
    p += w, *n -= (size_t)w;
  }
  return r;
}
#else

#define VK_USE_PLATFORM_ANDROID_KHR
#include <vulkan/vulkan.h>
#include "shaders.h"
#include "state.h"

struct ANativeWindow *andruna_window_create(int w, int h, const char *title);
void andruna_window_destroy(struct ANativeWindow *w);
int andruna_window_is_open(struct ANativeWindow *w);
int andruna_window_resize(struct ANativeWindow *w, int width, int height);

void *memset(void *d, int c, size_t n) {
  for (volatile char *p = d; n--;) *p++ = (char)c;
  return d;
}
void *memcpy(void *d, const void *s, size_t n) {
  volatile char *p = d;
  for (const char *q = s; n--;) *p++ = *q++;
  return d;
}
static int same(const char *a, const char *b) {
  while (*a && *a == *b) a++, b++;
  return *a == *b;
}

#define CHECK(c) do { if (!(c)) return __LINE__; } while (0)
#define OK(e) CHECK((e) == VK_SUCCESS)
#define RUN(e) do { int r_ = (e); if (r_) return r_; } while (0)
#define MS 1000000ull

// ---- callbacks ----
static _Alignas(16) char heap[8 << 20];
static size_t heap_used;
static int allocs, frees, messages;
static void *VKAPI_PTR my_alloc(void *u, size_t n, size_t align, VkSystemAllocationScope s) {
  if (u != heap || align > 4096) return 0;
  size_t at = (__atomic_load_n(&heap_used, __ATOMIC_RELAXED) + 16 + align - 1) & ~(align - 1);
  if (at + n > sizeof heap) return 0;
  __atomic_store_n(&heap_used, at + n, __ATOMIC_RELAXED);
  *(size_t *)(heap + at - 8) = n;
  allocs++;
  return heap + at;
}
static void VKAPI_PTR my_free(void *u, void *p) { if (p && u == heap) frees++; }
static void *VKAPI_PTR my_realloc(void *u, void *p, size_t n, size_t align, VkSystemAllocationScope s) {
  if (!p) return my_alloc(u, n, align, s);
  if (!n) { my_free(u, p); return 0; }
  void *q = my_alloc(u, n, align, s);
  size_t old = ((size_t *)p)[-1];
  if (q) { memcpy(q, p, old < n ? old : n); my_free(u, p); }
  return q;
}
static VkBool32 VKAPI_PTR my_message(VkDebugUtilsMessageSeverityFlagBitsEXT sev, VkDebugUtilsMessageTypeFlagsEXT t,
                                     const VkDebugUtilsMessengerCallbackDataEXT *d, void *u) {
  if (u == &messages && d->pMessage && same(d->pMessage, "hello")) messages++;
  return VK_FALSE;
}

// ---- one device ----
struct Gpu {
  VkInstance inst;
  VkPhysicalDevice pd;
  VkDevice dev;
  VkQueue q;
  uint32_t family;
  VkCommandPool pool;
  VkBuffer vbuf, rbuf;
  VkDeviceMemory vmem, rmem;
  uint32_t *read;
};
static VkInstance g_inst;

static int make_instance(const VkAllocationCallbacks *a, VkInstance *out) {
  uint32_t n = 0, layers = 7;
  OK(vkEnumerateInstanceLayerProperties(&layers, 0));
  CHECK(layers == 0);
  static VkExtensionProperties e[64];
  OK(vkEnumerateInstanceExtensionProperties(0, &n, 0));
  CHECK(n >= 3 && n <= 64);
  uint32_t two = 2;
  CHECK(vkEnumerateInstanceExtensionProperties(0, &two, e) == VK_INCOMPLETE && two == 2);
  OK(vkEnumerateInstanceExtensionProperties(0, &n, e));
  int found = 0;
  for (uint32_t i = 0; i < n; i++) {
    found |= same(e[i].extensionName, "VK_KHR_surface") | same(e[i].extensionName, "VK_KHR_android_surface") << 1 |
             same(e[i].extensionName, "VK_EXT_debug_utils") << 2 | same(e[i].extensionName, "VK_KHR_win32_surface") << 3;
  }
  CHECK(found == 7);
  static const char *const want[] = {"VK_KHR_surface", "VK_KHR_android_surface", "VK_EXT_debug_utils", "VK_KHR_win32_surface"};
  VkDebugUtilsMessengerCreateInfoEXT m = {VK_STRUCTURE_TYPE_DEBUG_UTILS_MESSENGER_CREATE_INFO_EXT};
  m.messageSeverity = 0x1111, m.messageType = 7, m.pfnUserCallback = my_message, m.pUserData = &messages;
  // An app made for Vulkan 1.0.
  VkApplicationInfo app = {VK_STRUCTURE_TYPE_APPLICATION_INFO, 0, "vk_test", 1, "none", 1, VK_API_VERSION_1_0};
  VkInstanceCreateInfo ci = {VK_STRUCTURE_TYPE_INSTANCE_CREATE_INFO, &m, 0, &app, 0, 0, 4, want};
  CHECK(vkCreateInstance(&ci, a, out) == VK_ERROR_EXTENSION_NOT_PRESENT);
  ci.enabledExtensionCount = 3;
  OK(vkCreateInstance(&ci, a, out));
  CHECK(vkGetInstanceProcAddr(0, "vkCreateInstance") != 0);
  CHECK(vkGetInstanceProcAddr(0, "vkCreateDevice") == 0);
  CHECK(vkGetInstanceProcAddr(*out, "vkCreateAndroidSurfaceKHR") != 0);
  CHECK(vkGetInstanceProcAddr(*out, "vkCreateWin32SurfaceKHR") == 0);
  CHECK(vkGetInstanceProcAddr(*out, "vkNoSuchFunction") == 0);
  return 0;
}

static int message(VkInstance i, const VkAllocationCallbacks *a) {
  PFN_vkCreateDebugUtilsMessengerEXT create = (void *)vkGetInstanceProcAddr(i, "vkCreateDebugUtilsMessengerEXT");
  PFN_vkDestroyDebugUtilsMessengerEXT destroy = (void *)vkGetInstanceProcAddr(i, "vkDestroyDebugUtilsMessengerEXT");
  PFN_vkSubmitDebugUtilsMessageEXT submit = (void *)vkGetInstanceProcAddr(i, "vkSubmitDebugUtilsMessageEXT");
  CHECK(create && destroy && submit);
  VkDebugUtilsMessengerCreateInfoEXT m = {VK_STRUCTURE_TYPE_DEBUG_UTILS_MESSENGER_CREATE_INFO_EXT};
  m.messageSeverity = 0x1111, m.messageType = 7, m.pfnUserCallback = my_message, m.pUserData = &messages;
  VkDebugUtilsMessengerCallbackDataEXT d = {VK_STRUCTURE_TYPE_DEBUG_UTILS_MESSENGER_CALLBACK_DATA_EXT};
  d.pMessage = "hello";
  VkDebugUtilsMessengerEXT h[2];
  OK(create(i, &m, a, &h[0]));
  OK(create(i, &m, a, &h[1]));
  messages = 0;
  submit(i, VK_DEBUG_UTILS_MESSAGE_SEVERITY_INFO_BIT_EXT, 1, &d);
  CHECK(messages == 2);
  destroy(i, h[0], a);
  submit(i, VK_DEBUG_UTILS_MESSAGE_SEVERITY_INFO_BIT_EXT, 1, &d);
  CHECK(messages == 3);
  destroy(i, h[1], a);
  submit(i, VK_DEBUG_UTILS_MESSAGE_SEVERITY_INFO_BIT_EXT, 1, &d);
  CHECK(messages == 3);
  return 0;
}

static int buffer(struct Gpu *g, VkDeviceSize n, VkBufferUsageFlags u, VkBuffer *b, VkDeviceMemory *m, void **map) {
  VkBufferCreateInfo bi = {VK_STRUCTURE_TYPE_BUFFER_CREATE_INFO, 0, 0, n, u};
  OK(vkCreateBuffer(g->dev, &bi, 0, b));
  VkMemoryRequirements r;
  vkGetBufferMemoryRequirements(g->dev, *b, &r);
  VkPhysicalDeviceMemoryProperties mp;
  vkGetPhysicalDeviceMemoryProperties(g->pd, &mp);
  uint32_t t = 0;
  for (; t < mp.memoryTypeCount; t++)
    if (r.memoryTypeBits >> t & 1 && (mp.memoryTypes[t].propertyFlags & 6) == 6) break;
  CHECK(t < mp.memoryTypeCount);
  VkMemoryAllocateInfo ai = {VK_STRUCTURE_TYPE_MEMORY_ALLOCATE_INFO, 0, r.size, t};
  OK(vkAllocateMemory(g->dev, &ai, 0, m));
  OK(vkBindBufferMemory(g->dev, *b, *m, 0));
  OK(vkMapMemory(g->dev, *m, 0, VK_WHOLE_SIZE, 0, map));
  return 0;
}

static int make_device(struct Gpu *g, VkInstance inst, int swapchain) {
  g->inst = inst;
  uint32_t n = 0;
  OK(vkEnumeratePhysicalDevices(inst, &n, 0));
  CHECK(n >= 1);
  n = 1;
  VkResult r = vkEnumeratePhysicalDevices(inst, &n, &g->pd);
  CHECK((r == VK_SUCCESS || r == VK_INCOMPLETE) && n == 1);
  static VkExtensionProperties e[512];
  n = 512;
  OK(vkEnumerateDeviceExtensionProperties(g->pd, 0, &n, e));
  int found = 0;
  for (uint32_t i = 0; i < n; i++)
    found |= same(e[i].extensionName, "VK_KHR_swapchain") | same(e[i].extensionName, "VK_KHR_external_memory_win32") << 1;
  CHECK(found == 1);
  static VkQueueFamilyProperties qf[16];
  n = 16;
  vkGetPhysicalDeviceQueueFamilyProperties(g->pd, &n, qf);
  for (g->family = 0; g->family < n && !(qf[g->family].queueFlags & VK_QUEUE_GRAPHICS_BIT);) g->family++;
  CHECK(g->family < n);
  float prio = 1;
  VkDeviceQueueCreateInfo qi = {VK_STRUCTURE_TYPE_DEVICE_QUEUE_CREATE_INFO, 0, 0, g->family, 1, &prio};
  static const char *const ext[] = {"VK_KHR_swapchain"};
  VkDeviceCreateInfo di = {VK_STRUCTURE_TYPE_DEVICE_CREATE_INFO, 0, 0, 1, &qi, 0, 0, swapchain ? 1 : 0, ext};
  OK(vkCreateDevice(g->pd, &di, 0, &g->dev));
  CHECK(!!vkGetDeviceProcAddr(g->dev, "vkCreateSwapchainKHR") == swapchain);
  CHECK(vkGetDeviceProcAddr(g->dev, "vkCmdDraw") != 0);
  CHECK(vkGetDeviceProcAddr(g->dev, "vkCreateInstance") == 0);
  CHECK(vkGetDeviceProcAddr(g->dev, "vkGetMemoryWin32HandleKHR") == 0);
  vkGetDeviceQueue(g->dev, g->family, 0, &g->q);
  CHECK(g->q);
  VkCommandPoolCreateInfo pi = {VK_STRUCTURE_TYPE_COMMAND_POOL_CREATE_INFO, 0, VK_COMMAND_POOL_CREATE_RESET_COMMAND_BUFFER_BIT, g->family};
  OK(vkCreateCommandPool(g->dev, &pi, 0, &g->pool));
  float *v;
  RUN(buffer(g, 4096, VK_BUFFER_USAGE_VERTEX_BUFFER_BIT, &g->vbuf, &g->vmem, (void **)&v));
  static const float quad[3][8] = {{-1, -1, 1, 0, 1, 0, 0, 1}, {-1, 0, 1, 1, 0, 0, 1, 1}, {-.25f, -.25f, .25f, .25f, 0, 1, 0, 1}};
  for (int q = 0; q < 3; q++)
    for (int c = 0; c < 6; c++) {
      static const int cx[] = {0, 2, 0, 0, 2, 2}, cy[] = {1, 1, 3, 3, 1, 3};
      *v++ = quad[q][cx[c]], *v++ = quad[q][cy[c]];
      for (int k = 4; k < 8; k++) *v++ = quad[q][k];
    }
  return buffer(g, 64, VK_BUFFER_USAGE_TRANSFER_DST_BIT, &g->rbuf, &g->rmem, (void **)&g->read);
}

static void end_device(struct Gpu *g) {
  vkDeviceWaitIdle(g->dev);
  vkDestroyBuffer(g->dev, g->vbuf, 0);
  vkDestroyBuffer(g->dev, g->rbuf, 0);
  vkFreeMemory(g->dev, g->vmem, 0);
  vkFreeMemory(g->dev, g->rmem, 0);
  vkDestroyCommandPool(g->dev, g->pool, 0);
  vkDestroyDevice(g->dev, 0);
}

// ---- one swapchain ----
struct Swap {
  VkSwapchainKHR sc;
  VkExtent2D size;
  uint32_t n;
  VkImage images[8];
  VkImageView views[8];
  VkFramebuffer fb[8];
  int drawn[8];
  VkRenderPass pass;
  VkPipelineLayout layout;
  VkPipeline pipe;
  VkSemaphore acquired, done;
  VkFence fence, got;
  VkCommandBuffer cb;
};

static int make_swap(struct Gpu *g, VkSurfaceKHR s, VkPresentModeKHR mode, VkFormat format, VkSwapchainKHR old, struct Swap *w) {
  memset(w, 0, sizeof *w);
  VkSurfaceCapabilitiesKHR c;
  OK(vkGetPhysicalDeviceSurfaceCapabilitiesKHR(g->pd, s, &c));
  CHECK(c.currentTransform == VK_SURFACE_TRANSFORM_IDENTITY_BIT_KHR);
  w->size = c.currentExtent;
  VkSwapchainCreateInfoKHR ci = {VK_STRUCTURE_TYPE_SWAPCHAIN_CREATE_INFO_KHR, 0, 0, s, c.minImageCount, format,
                                 VK_COLOR_SPACE_SRGB_NONLINEAR_KHR, w->size, 1,
                                 VK_IMAGE_USAGE_COLOR_ATTACHMENT_BIT | VK_IMAGE_USAGE_TRANSFER_SRC_BIT};
  ci.preTransform = c.currentTransform, ci.compositeAlpha = VK_COMPOSITE_ALPHA_INHERIT_BIT_KHR, ci.presentMode = mode;
  ci.clipped = VK_TRUE, ci.oldSwapchain = old;
  OK(vkCreateSwapchainKHR(g->dev, &ci, 0, &w->sc));
  OK(vkGetSwapchainImagesKHR(g->dev, w->sc, &w->n, 0));
  CHECK(w->n >= 3 && w->n <= 8);
  OK(vkGetSwapchainImagesKHR(g->dev, w->sc, &w->n, w->images));
  VkAttachmentDescription at = {0, format, VK_SAMPLE_COUNT_1_BIT, VK_ATTACHMENT_LOAD_OP_CLEAR, VK_ATTACHMENT_STORE_OP_STORE,
                                VK_ATTACHMENT_LOAD_OP_DONT_CARE, VK_ATTACHMENT_STORE_OP_DONT_CARE, VK_IMAGE_LAYOUT_UNDEFINED,
                                VK_IMAGE_LAYOUT_TRANSFER_SRC_OPTIMAL};
  VkAttachmentReference ar = {0, VK_IMAGE_LAYOUT_COLOR_ATTACHMENT_OPTIMAL};
  VkSubpassDescription sp = {0, VK_PIPELINE_BIND_POINT_GRAPHICS, 0, 0, 1, &ar};
  VkSubpassDependency dep[2] = {{VK_SUBPASS_EXTERNAL, 0, VK_PIPELINE_STAGE_COLOR_ATTACHMENT_OUTPUT_BIT, VK_PIPELINE_STAGE_COLOR_ATTACHMENT_OUTPUT_BIT, 0, VK_ACCESS_COLOR_ATTACHMENT_WRITE_BIT},
                                {0, VK_SUBPASS_EXTERNAL, VK_PIPELINE_STAGE_COLOR_ATTACHMENT_OUTPUT_BIT, VK_PIPELINE_STAGE_TRANSFER_BIT, VK_ACCESS_COLOR_ATTACHMENT_WRITE_BIT, VK_ACCESS_TRANSFER_READ_BIT}};
  VkRenderPassCreateInfo rp = {VK_STRUCTURE_TYPE_RENDER_PASS_CREATE_INFO, 0, 0, 1, &at, 1, &sp, 2, dep};
  OK(vkCreateRenderPass(g->dev, &rp, 0, &w->pass));
  for (uint32_t i = 0; i < w->n; i++) {
    VkImageViewCreateInfo vi = {VK_STRUCTURE_TYPE_IMAGE_VIEW_CREATE_INFO, 0, 0, w->images[i], VK_IMAGE_VIEW_TYPE_2D, format,
                                {0}, {VK_IMAGE_ASPECT_COLOR_BIT, 0, 1, 0, 1}};
    OK(vkCreateImageView(g->dev, &vi, 0, &w->views[i]));
    VkFramebufferCreateInfo fi = {VK_STRUCTURE_TYPE_FRAMEBUFFER_CREATE_INFO, 0, 0, w->pass, 1, &w->views[i], w->size.width, w->size.height, 1};
    OK(vkCreateFramebuffer(g->dev, &fi, 0, &w->fb[i]));
  }
  VkShaderModule vs, fs;
  VkShaderModuleCreateInfo mi = {VK_STRUCTURE_TYPE_SHADER_MODULE_CREATE_INFO, 0, 0, sizeof kVertex, kVertex};
  OK(vkCreateShaderModule(g->dev, &mi, 0, &vs));
  mi.codeSize = sizeof kFragment, mi.pCode = kFragment;
  OK(vkCreateShaderModule(g->dev, &mi, 0, &fs));
  VkPipelineLayoutCreateInfo li = {VK_STRUCTURE_TYPE_PIPELINE_LAYOUT_CREATE_INFO};
  OK(vkCreatePipelineLayout(g->dev, &li, 0, &w->layout));
  VkPipelineShaderStageCreateInfo st[2] = {
      {VK_STRUCTURE_TYPE_PIPELINE_SHADER_STAGE_CREATE_INFO, 0, 0, VK_SHADER_STAGE_VERTEX_BIT, vs, "main"},
      {VK_STRUCTURE_TYPE_PIPELINE_SHADER_STAGE_CREATE_INFO, 0, 0, VK_SHADER_STAGE_FRAGMENT_BIT, fs, "main"}};
  VkVertexInputBindingDescription vb = {0, 24, VK_VERTEX_INPUT_RATE_VERTEX};
  VkVertexInputAttributeDescription va[2] = {{0, 0, VK_FORMAT_R32G32_SFLOAT, 0}, {1, 0, VK_FORMAT_R32G32B32A32_SFLOAT, 8}};
  VkPipelineVertexInputStateCreateInfo vin = {VK_STRUCTURE_TYPE_PIPELINE_VERTEX_INPUT_STATE_CREATE_INFO, 0, 0, 1, &vb, 2, va};
  VkPipelineInputAssemblyStateCreateInfo ia = {VK_STRUCTURE_TYPE_PIPELINE_INPUT_ASSEMBLY_STATE_CREATE_INFO, 0, 0, VK_PRIMITIVE_TOPOLOGY_TRIANGLE_LIST};
  VkViewport vp = {0, 0, (float)w->size.width, (float)w->size.height, 0, 1};
  VkRect2D sr = {{0, 0}, w->size};
  VkPipelineViewportStateCreateInfo vs2 = {VK_STRUCTURE_TYPE_PIPELINE_VIEWPORT_STATE_CREATE_INFO, 0, 0, 1, &vp, 1, &sr};
  VkPipelineRasterizationStateCreateInfo rs = {VK_STRUCTURE_TYPE_PIPELINE_RASTERIZATION_STATE_CREATE_INFO};
  rs.lineWidth = 1;
  VkPipelineMultisampleStateCreateInfo ms = {VK_STRUCTURE_TYPE_PIPELINE_MULTISAMPLE_STATE_CREATE_INFO, 0, 0, VK_SAMPLE_COUNT_1_BIT};
  VkPipelineColorBlendAttachmentState ba = {0};
  ba.colorWriteMask = 15;
  VkPipelineColorBlendStateCreateInfo cb = {VK_STRUCTURE_TYPE_PIPELINE_COLOR_BLEND_STATE_CREATE_INFO, 0, 0, 0, 0, 1, &ba};
  VkGraphicsPipelineCreateInfo gp = {VK_STRUCTURE_TYPE_GRAPHICS_PIPELINE_CREATE_INFO, 0, 0, 2, st, &vin, &ia, 0, &vs2, &rs, &ms, 0, &cb, 0, w->layout, w->pass};
  OK(vkCreateGraphicsPipelines(g->dev, 0, 1, &gp, 0, &w->pipe));
  vkDestroyShaderModule(g->dev, vs, 0);
  vkDestroyShaderModule(g->dev, fs, 0);
  VkSemaphoreCreateInfo si = {VK_STRUCTURE_TYPE_SEMAPHORE_CREATE_INFO};
  VkFenceCreateInfo fi = {VK_STRUCTURE_TYPE_FENCE_CREATE_INFO};
  OK(vkCreateSemaphore(g->dev, &si, 0, &w->acquired));
  OK(vkCreateSemaphore(g->dev, &si, 0, &w->done));
  OK(vkCreateFence(g->dev, &fi, 0, &w->fence));
  OK(vkCreateFence(g->dev, &fi, 0, &w->got));
  VkCommandBufferAllocateInfo ai = {VK_STRUCTURE_TYPE_COMMAND_BUFFER_ALLOCATE_INFO, 0, g->pool, VK_COMMAND_BUFFER_LEVEL_PRIMARY, 1};
  OK(vkAllocateCommandBuffers(g->dev, &ai, &w->cb));
  return 0;
}

static void end_swap(struct Gpu *g, struct Swap *w) {
  vkDeviceWaitIdle(g->dev);
  vkFreeCommandBuffers(g->dev, g->pool, 1, &w->cb);
  vkDestroySemaphore(g->dev, w->acquired, 0);
  vkDestroySemaphore(g->dev, w->done, 0);
  vkDestroyFence(g->dev, w->fence, 0);
  vkDestroyFence(g->dev, w->got, 0);
  vkDestroyPipeline(g->dev, w->pipe, 0);
  vkDestroyPipelineLayout(g->dev, w->layout, 0);
  for (uint32_t i = 0; i < w->n; i++) {
    vkDestroyFramebuffer(g->dev, w->fb[i], 0);
    vkDestroyImageView(g->dev, w->views[i], 0);
  }
  vkDestroyRenderPass(g->dev, w->pass, 0);
  vkDestroySwapchainKHR(g->dev, w->sc, 0);
}

static void barrier(VkCommandBuffer cb, VkImage im, VkImageLayout from, VkImageLayout to) {
  VkImageMemoryBarrier b = {VK_STRUCTURE_TYPE_IMAGE_MEMORY_BARRIER, 0, VK_ACCESS_MEMORY_WRITE_BIT, VK_ACCESS_MEMORY_READ_BIT, from, to,
                            VK_QUEUE_FAMILY_IGNORED, VK_QUEUE_FAMILY_IGNORED, im, {VK_IMAGE_ASPECT_COLOR_BIT, 0, 1, 0, 1}};
  vkCmdPipelineBarrier(cb, VK_PIPELINE_STAGE_ALL_COMMANDS_BIT, VK_PIPELINE_STAGE_ALL_COMMANDS_BIT, 0, 0, 0, 0, 0, 1, &b);
}

static void read_pixels(struct Gpu *g, struct Swap *w, VkCommandBuffer cb, uint32_t i, int at) {
  int x = (int)w->size.width / 2, h = (int)w->size.height;
  VkBufferImageCopy r[3] = {{at * 4, 0, 0, {VK_IMAGE_ASPECT_COLOR_BIT, 0, 0, 1}, {1, 1, 0}, {1, 1, 1}},
                            {at * 4 + 4, 0, 0, {VK_IMAGE_ASPECT_COLOR_BIT, 0, 0, 1}, {1, h - 2, 0}, {1, 1, 1}},
                            {at * 4 + 8, 0, 0, {VK_IMAGE_ASPECT_COLOR_BIT, 0, 0, 1}, {x, h / 2, 0}, {1, 1, 1}}};
  vkCmdCopyImageToBuffer(cb, w->images[i], VK_IMAGE_LAYOUT_TRANSFER_SRC_OPTIMAL, g->rbuf, 3, r);
}

// Acquires, draws and submits; the caller presents. The acquired image's
// last frame must still be in it.
static uint64_t patience = 2000 * MS;
static VkResult acquire;
static int draw(struct Gpu *g, struct Swap *w, uint32_t *index) {
  do acquire = vkAcquireNextImageKHR(g->dev, w->sc, patience, w->acquired, w->got, index);
  while (acquire == VK_TIMEOUT && patience < 100 * MS);
  OK(acquire);
  uint32_t i = *index;
  CHECK(i < w->n);
  OK(vkWaitForFences(g->dev, 1, &w->got, VK_TRUE, 2000 * MS));
  OK(vkResetFences(g->dev, 1, &w->got));
  memset(g->read, 0, 32);
  VkCommandBufferBeginInfo bi = {VK_STRUCTURE_TYPE_COMMAND_BUFFER_BEGIN_INFO};
  OK(vkBeginCommandBuffer(w->cb, &bi));
  if (w->drawn[i]) {
    barrier(w->cb, w->images[i], VK_IMAGE_LAYOUT_PRESENT_SRC_KHR, VK_IMAGE_LAYOUT_TRANSFER_SRC_OPTIMAL);
    read_pixels(g, w, w->cb, i, 4);
    barrier(w->cb, w->images[i], VK_IMAGE_LAYOUT_TRANSFER_SRC_OPTIMAL, VK_IMAGE_LAYOUT_PRESENT_SRC_KHR);
  }
  VkClearValue cv = {{{0, 0, 0, 1}}};
  VkRenderPassBeginInfo rb = {VK_STRUCTURE_TYPE_RENDER_PASS_BEGIN_INFO, 0, w->pass, w->fb[i], {{0, 0}, w->size}, 1, &cv};
  vkCmdBeginRenderPass(w->cb, &rb, VK_SUBPASS_CONTENTS_INLINE);
  vkCmdBindPipeline(w->cb, VK_PIPELINE_BIND_POINT_GRAPHICS, w->pipe);
  VkDeviceSize zero = 0;
  vkCmdBindVertexBuffers(w->cb, 0, 1, &g->vbuf, &zero);
  vkCmdDraw(w->cb, 18, 1, 0, 0);
  vkCmdEndRenderPass(w->cb);
  read_pixels(g, w, w->cb, i, 0);
  barrier(w->cb, w->images[i], VK_IMAGE_LAYOUT_TRANSFER_SRC_OPTIMAL, VK_IMAGE_LAYOUT_PRESENT_SRC_KHR);
  OK(vkEndCommandBuffer(w->cb));
  VkPipelineStageFlags ws = VK_PIPELINE_STAGE_ALL_COMMANDS_BIT;
  VkSubmitInfo si = {VK_STRUCTURE_TYPE_SUBMIT_INFO, 0, 1, &w->acquired, &ws, 1, &w->cb, 1, &w->done};
  OK(vkQueueSubmit(g->q, 1, &si, w->fence));
  OK(vkWaitForFences(g->dev, 1, &w->fence, VK_TRUE, 2000 * MS));
  OK(vkResetFences(g->dev, 1, &w->fence));
  CHECK(g->read[0] == 0xff0000ff && g->read[1] == 0xffff0000 && g->read[2] == 0xff00ff00);
  if (w->drawn[i]) CHECK(g->read[4] == 0xff0000ff && g->read[5] == 0xffff0000 && g->read[6] == 0xff00ff00);
  w->drawn[i] = 1;
  return 0;
}

static int frames(struct Gpu *g, struct Swap *w, int n) {
  while (n--) {
    uint32_t i;
    RUN(draw(g, w, &i));
    VkPresentInfoKHR pi = {VK_STRUCTURE_TYPE_PRESENT_INFO_KHR, 0, 1, &w->done, 1, &w->sc, &i};
    OK(vkQueuePresentKHR(g->q, &pi));
  }
  return 0;
}

static int make_surface(struct ANativeWindow *win, VkSurfaceKHR *s) {
  VkAndroidSurfaceCreateInfoKHR ci = {VK_STRUCTURE_TYPE_ANDROID_SURFACE_CREATE_INFO_KHR, 0, 0, win};
  return vkCreateAndroidSurfaceKHR(g_inst, &ci, 0, s);
}

static int show(int n) {
  RUN(make_instance(0, &g_inst));
  static struct Gpu g;
  static struct Swap a, b;
  RUN(make_device(&g, g_inst, 1));
  struct ANativeWindow *win = andruna_window_create(480, 320, "vk_test");
  CHECK(win);
  VkSurfaceKHR s;
  OK(make_surface(win, &s));
  RUN(make_swap(&g, s, VK_PRESENT_MODE_FIFO_KHR, VK_FORMAT_R8G8B8A8_UNORM, 0, &a));
  RUN(frames(&g, &a, n));
  CHECK(andruna_window_resize(win, 640, 240) == 0);
  // The old size is stretched to the window, as on Android.
  RUN(frames(&g, &a, n));
  RUN(make_swap(&g, s, VK_PRESENT_MODE_FIFO_KHR, VK_FORMAT_R8G8B8A8_SRGB, a.sc, &b));
  end_swap(&g, &a);
  RUN(frames(&g, &b, n));
  end_swap(&g, &b);
  end_device(&g);
  vkDestroySurfaceKHR(g_inst, s, 0);
  vkDestroyInstance(g_inst, 0);
  andruna_window_destroy(win);
  return 0;
}

static int window(void) {
  RUN(make_instance(0, &g_inst));
  static struct Gpu g;
  static struct Swap w[2];
  RUN(make_device(&g, g_inst, 1));
  struct ANativeWindow *win = andruna_window_create(480, 320, "vk_test");
  CHECK(win);
  VkSurfaceKHR s;
  OK(make_surface(win, &s));
  int at = 0;
  RUN(make_swap(&g, s, VK_PRESENT_MODE_FIFO_KHR, VK_FORMAT_R8G8B8A8_UNORM, 0, &w[0]));
  while (andruna_window_is_open(win)) {
    int e = frames(&g, &w[at], 1);
    if (e && !andruna_window_is_open(win)) break;
    RUN(e);
    VkSurfaceCapabilitiesKHR c;
    OK(vkGetPhysicalDeviceSurfaceCapabilitiesKHR(g.pd, s, &c));
    if (c.currentExtent.width == w[at].size.width && c.currentExtent.height == w[at].size.height) continue;
    RUN(make_swap(&g, s, VK_PRESENT_MODE_FIFO_KHR, VK_FORMAT_R8G8B8A8_UNORM, w[at].sc, &w[!at]));
    end_swap(&g, &w[at]);
    at = !at;
  }
  end_swap(&g, &w[at]);
  end_device(&g);
  vkDestroySurfaceKHR(g_inst, s, 0);
  vkDestroyInstance(g_inst, 0);
  andruna_window_destroy(win);
  return 0;
}

static int lost(int poll) {
  RUN(make_instance(0, &g_inst));
  static struct Gpu g;
  static struct Swap w;
  struct ANativeWindow *win = andruna_window_create(320, 200, 0);
  CHECK(win);
  VkSurfaceKHR s;
  OK(make_surface(win, &s));
  RUN(make_device(&g, g_inst, 1));
  RUN(make_swap(&g, s, VK_PRESENT_MODE_FIFO_KHR, VK_FORMAT_R8G8B8A8_UNORM, 0, &w));
  patience = poll ? 10 * MS : UINT64_MAX;
  int n = 0;
  while (n < 40 && frames(&g, &w, 1) == 0) n++;
  CHECK(n >= 5 && n < 40 && acquire == VK_ERROR_DEVICE_LOST);
  end_swap(&g, &w);
  end_device(&g);
  RUN(make_device(&g, g_inst, 1));
  RUN(make_swap(&g, s, VK_PRESENT_MODE_FIFO_KHR, VK_FORMAT_R8G8B8A8_UNORM, 0, &w));
  RUN(frames(&g, &w, 20));
  end_swap(&g, &w);
  end_device(&g);
  vkDestroySurfaceKHR(g_inst, s, 0);
  vkDestroyInstance(g_inst, 0);
  andruna_window_destroy(win);
  return 0;
}

// ---- ETC2 ----
enum { W = 44, H = 28, LAYERS = 3, TEXELS = (W * H + W / 2 * (H / 2)) * LAYERS };
__attribute__((visibility("default"))) uint32_t texels[10 * TEXELS];
__attribute__((visibility("default"))) size_t texel_bytes;

static int image(struct Gpu *g, VkFormat f, uint32_t mips, VkImageUsageFlags u, VkImage *im, VkDeviceMemory *m) {
  VkImageCreateInfo ci = {VK_STRUCTURE_TYPE_IMAGE_CREATE_INFO, 0, 0, VK_IMAGE_TYPE_2D, f, {W, H, 1}, mips, LAYERS,
                          VK_SAMPLE_COUNT_1_BIT, VK_IMAGE_TILING_OPTIMAL, u};
  VkImageFormatProperties p;
  OK(vkGetPhysicalDeviceImageFormatProperties(g->pd, f, ci.imageType, ci.tiling, u, 0, &p));
  CHECK(p.maxExtent.width >= 4096 && p.maxArrayLayers >= 256 && p.sampleCounts & 1);
  OK(vkCreateImage(g->dev, &ci, 0, im));
  VkMemoryRequirements r;
  vkGetImageMemoryRequirements(g->dev, *im, &r);
  uint32_t t = 0;
  while (!(r.memoryTypeBits >> t & 1)) t++;
  VkMemoryAllocateInfo ai = {VK_STRUCTURE_TYPE_MEMORY_ALLOCATE_INFO, 0, r.size, t};
  OK(vkAllocateMemory(g->dev, &ai, 0, m));
  OK(vkBindImageMemory(g->dev, *im, *m, 0));
  return 0;
}

static void change(VkCommandBuffer cb, VkImage im, VkImageLayout from, VkImageLayout to) {
  VkImageMemoryBarrier b = {VK_STRUCTURE_TYPE_IMAGE_MEMORY_BARRIER, 0, VK_ACCESS_TRANSFER_WRITE_BIT,
                            VK_ACCESS_TRANSFER_READ_BIT | VK_ACCESS_TRANSFER_WRITE_BIT, from, to, VK_QUEUE_FAMILY_IGNORED,
                            VK_QUEUE_FAMILY_IGNORED, im, {VK_IMAGE_ASPECT_COLOR_BIT, 0, VK_REMAINING_MIP_LEVELS, 0, LAYERS}};
  vkCmdPipelineBarrier(cb, VK_PIPELINE_STAGE_TRANSFER_BIT, VK_PIPELINE_STAGE_TRANSFER_BIT, 0, 0, 0, 0, 0, 1, &b);
}

static int etc2(void) {
  RUN(make_instance(0, &g_inst));
  static struct Gpu g;
  RUN(make_device(&g, g_inst, 0));
  VkPhysicalDeviceFeatures pf;
  vkGetPhysicalDeviceFeatures(g.pd, &pf);
  CHECK(pf.textureCompressionETC2);
  // A device with the feature turned on, as an app makes it.
  end_device(&g);
  float prio = 1;
  VkDeviceQueueCreateInfo qi = {VK_STRUCTURE_TYPE_DEVICE_QUEUE_CREATE_INFO, 0, 0, g.family, 1, &prio};
  VkPhysicalDeviceFeatures on = {0};
  on.textureCompressionETC2 = 1;
  VkDeviceCreateInfo di = {VK_STRUCTURE_TYPE_DEVICE_CREATE_INFO, 0, 0, 1, &qi, 0, 0, 0, 0, &on};
  OK(vkCreateDevice(g.pd, &di, 0, &g.dev));
  vkGetDeviceQueue(g.dev, g.family, 0, &g.q);
  VkCommandPoolCreateInfo pi = {VK_STRUCTURE_TYPE_COMMAND_POOL_CREATE_INFO, 0, 0, g.family};
  OK(vkCreateCommandPool(g.dev, &pi, 0, &g.pool));

  enum { BLOCKS = 32 << 10 };
  VkBuffer src, dst, out;
  VkDeviceMemory sm, dm, om;
  uint32_t *s, *d, *o;
  RUN(buffer(&g, BLOCKS, VK_BUFFER_USAGE_TRANSFER_SRC_BIT, &src, &sm, (void **)&s));
  RUN(buffer(&g, TEXELS * 4, VK_BUFFER_USAGE_TRANSFER_DST_BIT, &dst, &dm, (void **)&d));
  RUN(buffer(&g, 16, VK_BUFFER_USAGE_STORAGE_BUFFER_BIT, &out, &om, (void **)&o));
  uint32_t x = 2463534242u;
  for (int i = 0; i < BLOCKS / 4; i++) x ^= x << 13, x ^= x >> 17, x ^= x << 5, s[i] = x;

  // The app's own compute state.
  VkShaderModule sh;
  VkShaderModuleCreateInfo mi = {VK_STRUCTURE_TYPE_SHADER_MODULE_CREATE_INFO, 0, 0, sizeof kState, kState};
  OK(vkCreateShaderModule(g.dev, &mi, 0, &sh));
  VkDescriptorSetLayoutBinding lb = {0, VK_DESCRIPTOR_TYPE_STORAGE_BUFFER, 1, VK_SHADER_STAGE_COMPUTE_BIT};
  VkDescriptorSetLayoutCreateInfo sli = {VK_STRUCTURE_TYPE_DESCRIPTOR_SET_LAYOUT_CREATE_INFO, 0, 0, 1, &lb};
  VkDescriptorSetLayout sl;
  OK(vkCreateDescriptorSetLayout(g.dev, &sli, 0, &sl));
  VkPushConstantRange pr = {VK_SHADER_STAGE_COMPUTE_BIT, 0, 4};
  VkPipelineLayoutCreateInfo li = {VK_STRUCTURE_TYPE_PIPELINE_LAYOUT_CREATE_INFO, 0, 0, 1, &sl, 1, &pr};
  VkPipelineLayout layout;
  OK(vkCreatePipelineLayout(g.dev, &li, 0, &layout));
  VkComputePipelineCreateInfo cp = {VK_STRUCTURE_TYPE_COMPUTE_PIPELINE_CREATE_INFO, 0, 0,
      {VK_STRUCTURE_TYPE_PIPELINE_SHADER_STAGE_CREATE_INFO, 0, 0, VK_SHADER_STAGE_COMPUTE_BIT, sh, "main"}, layout};
  VkPipeline pipe;
  OK(vkCreateComputePipelines(g.dev, 0, 1, &cp, 0, &pipe));
  VkDescriptorPoolSize ps = {VK_DESCRIPTOR_TYPE_STORAGE_BUFFER, 1};
  VkDescriptorPoolCreateInfo dpi = {VK_STRUCTURE_TYPE_DESCRIPTOR_POOL_CREATE_INFO, 0, 0, 1, 1, &ps};
  VkDescriptorPool dp;
  OK(vkCreateDescriptorPool(g.dev, &dpi, 0, &dp));
  VkDescriptorSetAllocateInfo dai = {VK_STRUCTURE_TYPE_DESCRIPTOR_SET_ALLOCATE_INFO, 0, dp, 1, &sl};
  VkDescriptorSet set;
  OK(vkAllocateDescriptorSets(g.dev, &dai, &set));
  VkDescriptorBufferInfo dbi = {out, 0, VK_WHOLE_SIZE};
  VkWriteDescriptorSet wds = {VK_STRUCTURE_TYPE_WRITE_DESCRIPTOR_SET, 0, set, 0, 0, 1, VK_DESCRIPTOR_TYPE_STORAGE_BUFFER, 0, &dbi};
  vkUpdateDescriptorSets(g.dev, 1, &wds, 0, 0);

  for (uint32_t k = 0; k < 10; k++) {
    VkFormat f = VK_FORMAT_ETC2_R8G8B8_UNORM_BLOCK + k;
    VkFormat to = k < 6 ? (k & 1 ? VK_FORMAT_R8G8B8A8_SRGB : VK_FORMAT_R8G8B8A8_UNORM)
                        : (k & 1 ? VK_FORMAT_R16G16_SNORM : VK_FORMAT_R16G16_UNORM);
    VkFormatProperties fp;
    vkGetPhysicalDeviceFormatProperties(g.pd, f, &fp);
    VkFormatFeatureFlags must = VK_FORMAT_FEATURE_SAMPLED_IMAGE_BIT | VK_FORMAT_FEATURE_BLIT_SRC_BIT |
                                VK_FORMAT_FEATURE_SAMPLED_IMAGE_FILTER_LINEAR_BIT;
    CHECK((fp.optimalTilingFeatures & must) == must);
    VkImage im, plain;
    VkDeviceMemory imem, pmem;
    RUN(image(&g, f, 2, VK_IMAGE_USAGE_SAMPLED_BIT | VK_IMAGE_USAGE_TRANSFER_DST_BIT | VK_IMAGE_USAGE_TRANSFER_SRC_BIT, &im, &imem));
    RUN(image(&g, to, 2, VK_IMAGE_USAGE_TRANSFER_DST_BIT | VK_IMAGE_USAGE_TRANSFER_SRC_BIT, &plain, &pmem));
    VkImageViewCreateInfo vi = {VK_STRUCTURE_TYPE_IMAGE_VIEW_CREATE_INFO, 0, 0, im, VK_IMAGE_VIEW_TYPE_2D_ARRAY, f,
                                {0}, {VK_IMAGE_ASPECT_COLOR_BIT, 0, 2, 0, LAYERS}};
    VkImageView view;
    OK(vkCreateImageView(g.dev, &vi, 0, &view));

    VkCommandBuffer cb;
    VkCommandBufferAllocateInfo ai = {VK_STRUCTURE_TYPE_COMMAND_BUFFER_ALLOCATE_INFO, 0, g.pool, VK_COMMAND_BUFFER_LEVEL_PRIMARY, 1};
    OK(vkAllocateCommandBuffers(g.dev, &ai, &cb));
    VkCommandBufferBeginInfo bi = {VK_STRUCTURE_TYPE_COMMAND_BUFFER_BEGIN_INFO};
    OK(vkBeginCommandBuffer(cb, &bi));
    vkCmdBindPipeline(cb, VK_PIPELINE_BIND_POINT_COMPUTE, pipe);
    vkCmdBindDescriptorSets(cb, VK_PIPELINE_BIND_POINT_COMPUTE, layout, 0, 1, &set, 0, 0);
    uint32_t value = 1000 + k;
    vkCmdPushConstants(cb, layout, VK_SHADER_STAGE_COMPUTE_BIT, 0, 4, &value);
    change(cb, im, VK_IMAGE_LAYOUT_UNDEFINED, VK_IMAGE_LAYOUT_TRANSFER_DST_OPTIMAL);
    change(cb, plain, VK_IMAGE_LAYOUT_UNDEFINED, VK_IMAGE_LAYOUT_TRANSFER_DST_OPTIMAL);
    // Both levels of all layers, one with rows longer than the image.
    VkBufferImageCopy r[2] = {{0, 48, 32, {VK_IMAGE_ASPECT_COLOR_BIT, 0, 0, LAYERS}, {0}, {W, H, 1}},
                              {8208, 0, 0, {VK_IMAGE_ASPECT_COLOR_BIT, 1, 0, LAYERS}, {0}, {W / 2, H / 2, 1}}};
    vkCmdCopyBufferToImage(cb, src, im, VK_IMAGE_LAYOUT_TRANSFER_DST_OPTIMAL, 2, r);
    // Then a part of one layer, over the first copy.
    VkBufferImageCopy part = {20000, 0, 0, {VK_IMAGE_ASPECT_COLOR_BIT, 0, 1, 1}, {8, 4, 0}, {W - 8, H - 8, 1}};
    change(cb, im, VK_IMAGE_LAYOUT_TRANSFER_DST_OPTIMAL, VK_IMAGE_LAYOUT_TRANSFER_DST_OPTIMAL);
    vkCmdCopyBufferToImage(cb, src, im, VK_IMAGE_LAYOUT_TRANSFER_DST_OPTIMAL, 1, &part);
    vkCmdDispatch(cb, 1, 1, 1);
    change(cb, im, VK_IMAGE_LAYOUT_TRANSFER_DST_OPTIMAL, VK_IMAGE_LAYOUT_TRANSFER_SRC_OPTIMAL);
    VkBufferImageCopy back[2];
    for (uint32_t m = 0; m < 2; m++) {
      VkImageSubresourceLayers l = {VK_IMAGE_ASPECT_COLOR_BIT, m, 0, LAYERS};
      VkOffset3D end = {W >> m, H >> m, 1};
      VkImageBlit b = {l, {{0}, end}, l, {{0}, end}};
      vkCmdBlitImage(cb, im, VK_IMAGE_LAYOUT_TRANSFER_SRC_OPTIMAL, plain, VK_IMAGE_LAYOUT_TRANSFER_DST_OPTIMAL, 1, &b, VK_FILTER_NEAREST);
      back[m] = (VkBufferImageCopy){m * W * H * LAYERS * 4, 0, 0, l, {0}, {W >> m, H >> m, 1}};
    }
    change(cb, plain, VK_IMAGE_LAYOUT_TRANSFER_DST_OPTIMAL, VK_IMAGE_LAYOUT_TRANSFER_SRC_OPTIMAL);
    vkCmdCopyImageToBuffer(cb, plain, VK_IMAGE_LAYOUT_TRANSFER_SRC_OPTIMAL, dst, 2, back);
    VkMemoryBarrier mb = {VK_STRUCTURE_TYPE_MEMORY_BARRIER, 0, VK_ACCESS_MEMORY_WRITE_BIT, VK_ACCESS_HOST_READ_BIT};
    vkCmdPipelineBarrier(cb, VK_PIPELINE_STAGE_ALL_COMMANDS_BIT, VK_PIPELINE_STAGE_HOST_BIT, 0, 1, &mb, 0, 0, 0, 0);
    OK(vkEndCommandBuffer(cb));
    *o = 0;
    VkSubmitInfo si = {VK_STRUCTURE_TYPE_SUBMIT_INFO, 0, 0, 0, 0, 1, &cb};
    OK(vkQueueSubmit(g.q, 1, &si, 0));
    OK(vkQueueWaitIdle(g.q));
    CHECK(*o == value);
    memcpy(texels + k * TEXELS, d, TEXELS * 4);
    vkFreeCommandBuffers(g.dev, g.pool, 1, &cb);
    vkDestroyImageView(g.dev, view, 0);
    vkDestroyImage(g.dev, im, 0);
    vkDestroyImage(g.dev, plain, 0);
    vkFreeMemory(g.dev, imem, 0);
    vkFreeMemory(g.dev, pmem, 0);
  }
  vkDestroyDescriptorPool(g.dev, dp, 0);
  vkDestroyPipeline(g.dev, pipe, 0);
  vkDestroyPipelineLayout(g.dev, layout, 0);
  vkDestroyDescriptorSetLayout(g.dev, sl, 0);
  vkDestroyShaderModule(g.dev, sh, 0);
  vkDestroyBuffer(g.dev, src, 0);
  vkDestroyBuffer(g.dev, dst, 0);
  vkDestroyBuffer(g.dev, out, 0);
  vkFreeMemory(g.dev, sm, 0);
  vkFreeMemory(g.dev, dm, 0);
  vkFreeMemory(g.dev, om, 0);
  vkDestroyCommandPool(g.dev, g.pool, 0);
  vkDestroyDevice(g.dev, 0);
  vkDestroyInstance(g_inst, 0);
  texel_bytes = sizeof texels;
  return 0;
}

int main(int argc, char **argv) {
  if (argc > 1 && same(argv[1], "window")) return window();
  if (argc > 1 && same(argv[1], "etc2")) return etc2();
  if (argc > 1 && same(argv[1], "lost")) return lost(argc > 2);
  if (argc > 2 && same(argv[1], "show")) {
    int n = 0;
    for (const char *p = argv[2]; *p; p++) n = n * 10 + *p - '0';
    return show(n);
  }
  // Callbacks: the driver allocates with ours, and every block comes back.
  VkAllocationCallbacks a = {heap, my_alloc, my_realloc, my_free};
  VkInstance own;
  RUN(make_instance(&a, &own));
  CHECK(allocs > 0);
  RUN(message(own, &a));
  vkDestroyInstance(own, &a);
  CHECK(allocs == frees);

  RUN(make_instance(0, &g_inst));
  static struct Gpu g;
  static struct Swap w[2];
  // No swapchain: a device without the extension, and one with it.
  RUN(make_device(&g, g_inst, 0));
  end_device(&g);
  RUN(make_device(&g, g_inst, 1));

  struct ANativeWindow *win[2] = {andruna_window_create(320, 200, 0), andruna_window_create(64, 48, 0)};
  CHECK(win[0] && win[1]);
  VkSurfaceKHR s[2], none;
  OK(make_surface(win[0], &s[0]));
  CHECK(make_surface(win[0], &none) == VK_ERROR_NATIVE_WINDOW_IN_USE_KHR);
  VkBool32 yes = 0;
  OK(vkGetPhysicalDeviceSurfaceSupportKHR(g.pd, g.family, s[0], &yes));
  CHECK(yes);
  VkSurfaceFormatKHR f[8];
  uint32_t n = 8;
  OK(vkGetPhysicalDeviceSurfaceFormatsKHR(g.pd, s[0], &n, f));
  CHECK(n >= 2 && f[0].format == VK_FORMAT_R8G8B8A8_UNORM && f[1].format == VK_FORMAT_R8G8B8A8_SRGB);
  VkPresentModeKHR m[8];
  n = 8;
  OK(vkGetPhysicalDeviceSurfacePresentModesKHR(g.pd, s[0], &n, m));
  CHECK(n == 2 && m[0] == VK_PRESENT_MODE_MAILBOX_KHR && m[1] == VK_PRESENT_MODE_FIFO_KHR);

  // One swapchain; its images run out.
  RUN(make_swap(&g, s[0], VK_PRESENT_MODE_FIFO_KHR, VK_FORMAT_R8G8B8A8_UNORM, 0, &w[0]));
  CHECK(w[0].size.width == 320 && w[0].size.height == 200);
  RUN(frames(&g, &w[0], 12));
  struct Swap again;
  CHECK(make_swap(&g, s[0], VK_PRESENT_MODE_FIFO_KHR, VK_FORMAT_R8G8B8A8_UNORM, 0, &again) != 0);
  RUN(make_swap(&g, s[0], VK_PRESENT_MODE_FIFO_KHR, VK_FORMAT_R8G8B8A8_UNORM, w[0].sc, &w[1]));
  uint32_t i;
  CHECK(vkAcquireNextImageKHR(g.dev, w[0].sc, 0, w[0].acquired, 0, &i) == VK_ERROR_OUT_OF_DATE_KHR);
  end_swap(&g, &w[0]);
  for (uint32_t k = 0; k < w[1].n; k++) {
    OK(vkAcquireNextImageKHR(g.dev, w[1].sc, 2000 * MS, 0, w[1].got, &i));
    OK(vkWaitForFences(g.dev, 1, &w[1].got, VK_TRUE, 2000 * MS));
    OK(vkResetFences(g.dev, 1, &w[1].got));
  }
  CHECK(vkAcquireNextImageKHR(g.dev, w[1].sc, 0, 0, w[1].got, &i) == VK_NOT_READY);
  CHECK(vkAcquireNextImageKHR(g.dev, w[1].sc, 5 * MS, 0, w[1].got, &i) == VK_TIMEOUT);
  end_swap(&g, &w[1]);

  // Resize: no error, and the new extent is the window's.
  RUN(make_swap(&g, s[0], VK_PRESENT_MODE_MAILBOX_KHR, VK_FORMAT_R8G8B8A8_UNORM, 0, &w[0]));
  RUN(frames(&g, &w[0], 12));
  CHECK(andruna_window_resize(win[0], 200, 320) == 0);
  RUN(frames(&g, &w[0], 4));
  end_swap(&g, &w[0]);

  // Two windows, each present to both; then many swapchains.
  OK(make_surface(win[1], &s[1]));
  for (int k = 0; k < 8; k++) {
    RUN(make_swap(&g, s[0], VK_PRESENT_MODE_FIFO_KHR, VK_FORMAT_R8G8B8A8_UNORM, 0, &w[0]));
    CHECK(w[0].size.width == 200 && w[0].size.height == 320);
    RUN(make_swap(&g, s[1], VK_PRESENT_MODE_MAILBOX_KHR, VK_FORMAT_R8G8B8A8_SRGB, 0, &w[1]));
    for (int j = 0; j < 5; j++) {
      uint32_t at[2];
      RUN(draw(&g, &w[0], &at[0]));
      RUN(draw(&g, &w[1], &at[1]));
      VkSemaphore done[2] = {w[0].done, w[1].done};
      VkSwapchainKHR sc[2] = {w[0].sc, w[1].sc};
      VkResult r[2] = {-1, -1};
      VkPresentInfoKHR pi = {VK_STRUCTURE_TYPE_PRESENT_INFO_KHR, 0, 2, done, 2, sc, at, r};
      OK(vkQueuePresentKHR(g.q, &pi));
      CHECK(r[0] == VK_SUCCESS && r[1] == VK_SUCCESS);
    }
    end_swap(&g, &w[0]);
    end_swap(&g, &w[1]);
  }

  // A new device on the same surfaces.
  for (int k = 0; k < 3; k++) {
    end_device(&g);
    RUN(make_device(&g, g_inst, 1));
    RUN(make_swap(&g, s[0], VK_PRESENT_MODE_FIFO_KHR, VK_FORMAT_R8G8B8A8_UNORM, 0, &w[0]));
    RUN(frames(&g, &w[0], 6));
    end_swap(&g, &w[0]);
  }
  end_device(&g);
  vkDestroySurfaceKHR(g_inst, s[0], 0);
  vkDestroySurfaceKHR(g_inst, s[1], 0);
  // The window is free again.
  OK(make_surface(win[0], &s[0]));
  vkDestroySurfaceKHR(g_inst, s[0], 0);
  vkDestroyInstance(g_inst, 0);
  andruna_window_destroy(win[0]);
  andruna_window_destroy(win[1]);
  return 0;
}
#endif
