// Spike: Vulkan inside an AppContainer, and a frame through a Direct3D 11
// texture imported into Vulkan (ADR 0265). Opens no window.
//
//   probe.exe run            the checks, in this process
//   probe.exe contain        the same in an AppContainer
//   probe.exe contain lpac   the same in a less privileged AppContainer
//   probe.exe run|contain export   also exports an opaque semaphore
//
// Every check is one line: `ok|FAIL|info <name> <evidence>`.
#define VK_USE_PLATFORM_WIN32_KHR
#define VK_NO_PROTOTYPES
#define NOMINMAX
#include <windows.h>
#include <d3d11_4.h>
#include <dxgi1_6.h>
#include <userenv.h>
#include <sddl.h>
#include <aclapi.h>
#include <vulkan/vulkan.h>
#include <cstdio>
#include <cstring>
#include <string>
#include <vector>

static int failures;
static bool check(bool ok, const char *name, long long v) {
    printf("%s %s %lld (%#llx)\n", ok ? "ok" : "FAIL", name, v, v);
    if (!ok) failures++;
    return ok;
}
#define VK(x) do { VkResult r_ = (x); if (!check(r_ == VK_SUCCESS, #x, r_)) return 1; } while (0)
#define HR(x) do { HRESULT r_ = (x); if (!check(SUCCEEDED(r_), #x, r_)) return 1; } while (0)
#define F(n) auto n = (PFN_##n)gipa(inst, #n); if (!check(n != nullptr, "proc " #n, 0)) return 1

// Says where a crash is: the module and offset of the fault and of the
// return addresses on the stack.
static LONG CALLBACK crash(EXCEPTION_POINTERS *e) {
    if (e->ExceptionRecord->ExceptionCode != EXCEPTION_ACCESS_VIOLATION) return EXCEPTION_CONTINUE_SEARCH;
    auto say = [](const char *what, void *a) {
        HMODULE m; char n[MAX_PATH] = "?";
        if (!GetModuleHandleExA(GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS | GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT, (char *)a, &m)) return;
        GetModuleFileNameA(m, n, sizeof n);
        printf("info %s %s+%#llx\n", what, n, (unsigned long long)((char *)a - (char *)m));
    };
    printf("FAIL access violation %llu at address %#llx\n", e->ExceptionRecord->ExceptionInformation[0], e->ExceptionRecord->ExceptionInformation[1]);
    say("fault", e->ExceptionRecord->ExceptionAddress);
    void *st[24]; int n = CaptureStackBackTrace(0, 24, st, nullptr);
    for (int i = 0; i < n; i++) say("frame", st[i]);
    return EXCEPTION_CONTINUE_SEARCH;
}

static int run(bool exports) {
    setvbuf(stdout, nullptr, _IONBF, 0);
    AddVectoredExceptionHandler(1, crash);
    BOOL ac = FALSE; DWORD n; HANDLE tok;
    OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &tok);
    GetTokenInformation(tok, TokenIsAppContainer, &ac, sizeof ac, &n);
    printf("info app_container %d\n", ac);
    LARGE_INTEGER f, t0, t1; QueryPerformanceFrequency(&f); QueryPerformanceCounter(&t0);
    HMODULE m = LoadLibraryExW(L"vulkan-1.dll", nullptr, LOAD_LIBRARY_SEARCH_SYSTEM32);
    if (!check(m != nullptr, "load vulkan-1.dll", GetLastError())) return 1;
    auto gipa = (PFN_vkGetInstanceProcAddr)(void *)GetProcAddress(m, "vkGetInstanceProcAddr");
    auto vkCreateInstance = (PFN_vkCreateInstance)gipa(nullptr, "vkCreateInstance");
    VkApplicationInfo app{VK_STRUCTURE_TYPE_APPLICATION_INFO}; app.apiVersion = VK_API_VERSION_1_2;
    VkInstanceCreateInfo ici{VK_STRUCTURE_TYPE_INSTANCE_CREATE_INFO}; ici.pApplicationInfo = &app;
    VkInstance inst;
    VK(vkCreateInstance(&ici, nullptr, &inst));
    F(vkEnumeratePhysicalDevices); F(vkGetPhysicalDeviceProperties2); F(vkCreateDevice); F(vkGetDeviceQueue);
    F(vkGetPhysicalDeviceMemoryProperties); F(vkGetPhysicalDeviceExternalSemaphoreProperties);
    F(vkGetPhysicalDeviceImageFormatProperties2); F(vkCreateImage); F(vkGetImageMemoryRequirements);
    F(vkAllocateMemory); F(vkBindImageMemory); F(vkCreateSemaphore); F(vkCreateFence); F(vkCreateCommandPool);
    F(vkAllocateCommandBuffers); F(vkBeginCommandBuffer); F(vkEndCommandBuffer); F(vkCmdPipelineBarrier);
    F(vkCmdClearColorImage); F(vkQueueSubmit); F(vkWaitForFences); F(vkGetMemoryWin32HandlePropertiesKHR);
    F(vkImportSemaphoreWin32HandleKHR); F(vkGetSemaphoreWin32HandleKHR);
    F(vkResetFences); F(vkGetFenceStatus); F(vkQueueWaitIdle);
    F(vkDestroyDevice); F(vkDestroyInstance); F(vkGetPhysicalDeviceQueueFamilyProperties);
    uint32_t c = 0;
    VK(vkEnumeratePhysicalDevices(inst, &c, nullptr));
    if (!check(c > 0, "physical devices", c)) return 1;
    std::vector<VkPhysicalDevice> pds(c);
    VK(vkEnumeratePhysicalDevices(inst, &c, pds.data()));
    VkPhysicalDevice pd = pds[0];
    VkPhysicalDeviceIDProperties id{VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_ID_PROPERTIES};
    VkPhysicalDeviceProperties2 p2{VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_PROPERTIES_2, &id};
    vkGetPhysicalDeviceProperties2(pd, &p2);
    printf("info device %s api %u.%u.%u\n", p2.properties.deviceName, VK_API_VERSION_MAJOR(p2.properties.apiVersion),
           VK_API_VERSION_MINOR(p2.properties.apiVersion), VK_API_VERSION_PATCH(p2.properties.apiVersion));
    if (!check(id.deviceLUIDValid, "device LUID", 0)) return 1;
    uint32_t qn = 0; vkGetPhysicalDeviceQueueFamilyProperties(pd, &qn, nullptr);
    std::vector<VkQueueFamilyProperties> qf(qn); vkGetPhysicalDeviceQueueFamilyProperties(pd, &qn, qf.data());
    for (auto &q : qf) printf("info queue family flags %#x count %u\n", q.queueFlags, q.queueCount);

    LUID luid; memcpy(&luid, id.deviceLUID, sizeof luid);
    IDXGIFactory4 *fac; IDXGIAdapter1 *ad; ID3D11Device *d; ID3D11DeviceContext *ctx0;
    HR(CreateDXGIFactory1(__uuidof(IDXGIFactory4), (void **)&fac));
    HR(fac->EnumAdapterByLuid(luid, __uuidof(IDXGIAdapter1), (void **)&ad));
    HR(D3D11CreateDevice(ad, D3D_DRIVER_TYPE_UNKNOWN, nullptr, D3D11_CREATE_DEVICE_BGRA_SUPPORT, nullptr, 0,
                         D3D11_SDK_VERSION, &d, nullptr, &ctx0));
    ID3D11Device5 *d5; ID3D11DeviceContext4 *ctx;
    HR(d->QueryInterface(__uuidof(ID3D11Device5), (void **)&d5));
    HR(ctx0->QueryInterface(__uuidof(ID3D11DeviceContext4), (void **)&ctx));

    for (auto type : {VK_SEMAPHORE_TYPE_BINARY, VK_SEMAPHORE_TYPE_TIMELINE})
        for (auto h : {VK_EXTERNAL_SEMAPHORE_HANDLE_TYPE_OPAQUE_WIN32_BIT, VK_EXTERNAL_SEMAPHORE_HANDLE_TYPE_D3D12_FENCE_BIT}) {
            VkSemaphoreTypeCreateInfo st{VK_STRUCTURE_TYPE_SEMAPHORE_TYPE_CREATE_INFO, nullptr, type, 0};
            VkPhysicalDeviceExternalSemaphoreInfo si{VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_EXTERNAL_SEMAPHORE_INFO, &st, h};
            VkExternalSemaphoreProperties sp{VK_STRUCTURE_TYPE_EXTERNAL_SEMAPHORE_PROPERTIES};
            vkGetPhysicalDeviceExternalSemaphoreProperties(pd, &si, &sp);
            printf("info external semaphore type %d handle %#x features %#x\n", type, h, sp.externalSemaphoreFeatures);
        }

    const char *ext[] = {"VK_KHR_external_memory_win32", "VK_KHR_external_semaphore_win32"};
    float prio = 1;
    VkDeviceQueueCreateInfo qi{VK_STRUCTURE_TYPE_DEVICE_QUEUE_CREATE_INFO}; qi.queueCount = 1; qi.pQueuePriorities = &prio;
    // Our own queue, in the last family that has one left.
    uint32_t own = 0; for (uint32_t i = 1; i < qn; i++) if (qf[i].queueFlags & (VK_QUEUE_COMPUTE_BIT | VK_QUEUE_TRANSFER_BIT)) { own = i; break; }
    if (!check(own != 0, "a family for our own queue", own)) return 1;
    VkDeviceQueueCreateInfo qis[2] = {qi, qi}; qis[1].queueFamilyIndex = own;
    VkPhysicalDeviceTimelineSemaphoreFeatures tl{VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_TIMELINE_SEMAPHORE_FEATURES, nullptr, VK_TRUE};
    VkDeviceCreateInfo di{VK_STRUCTURE_TYPE_DEVICE_CREATE_INFO, &tl}; di.queueCreateInfoCount = 2; di.pQueueCreateInfos = qis;
    di.enabledExtensionCount = 2; di.ppEnabledExtensionNames = ext;
    VkDevice dev; VK(vkCreateDevice(pd, &di, nullptr, &dev));
    VkQueue q, oq; vkGetDeviceQueue(dev, 0, 0, &q); vkGetDeviceQueue(dev, own, 0, &oq);

    // The shared fence: Direct3D's, imported as a timeline semaphore.
    ID3D11Fence *fence; HANDLE fh;
    HR(d5->CreateFence(0, D3D11_FENCE_FLAG_SHARED, __uuidof(ID3D11Fence), (void **)&fence));
    HR(fence->CreateSharedHandle(nullptr, GENERIC_ALL, nullptr, &fh));
    VkSemaphoreTypeCreateInfo st{VK_STRUCTURE_TYPE_SEMAPHORE_TYPE_CREATE_INFO, nullptr, VK_SEMAPHORE_TYPE_TIMELINE, 0};
    VkSemaphoreCreateInfo sc{VK_STRUCTURE_TYPE_SEMAPHORE_CREATE_INFO, &st};
    VkSemaphore tsem; VK(vkCreateSemaphore(dev, &sc, nullptr, &tsem));
    VkImportSemaphoreWin32HandleInfoKHR is{VK_STRUCTURE_TYPE_IMPORT_SEMAPHORE_WIN32_HANDLE_INFO_KHR, nullptr, tsem, 0,
        VK_EXTERNAL_SEMAPHORE_HANDLE_TYPE_D3D12_FENCE_BIT, fh, nullptr};
    VK(vkImportSemaphoreWin32HandleKHR(dev, &is));

    // A plain (app) semaphore and fence, which our own queue signals at
    // "acquire", so nothing has to be exported from Vulkan. The other way,
    // exporting an opaque payload and importing it into the app's
    // semaphore, is tried with `export`; see README.md for a driver crash
    // seen there whose cause is not known.
    VkSemaphoreCreateInfo plain{VK_STRUCTURE_TYPE_SEMAPHORE_CREATE_INFO};
    VkSemaphore apps; VK(vkCreateSemaphore(dev, &plain, nullptr, &apps));
    if (exports) {
        VkExportSemaphoreCreateInfo es{VK_STRUCTURE_TYPE_EXPORT_SEMAPHORE_CREATE_INFO, nullptr, VK_EXTERNAL_SEMAPHORE_HANDLE_TYPE_OPAQUE_WIN32_BIT};
        VkSemaphoreCreateInfo sb{VK_STRUCTURE_TYPE_SEMAPHORE_CREATE_INFO, &es};
        VkSemaphore ours; VK(vkCreateSemaphore(dev, &sb, nullptr, &ours));
        VkSemaphoreGetWin32HandleInfoKHR gs{VK_STRUCTURE_TYPE_SEMAPHORE_GET_WIN32_HANDLE_INFO_KHR, nullptr, ours, VK_EXTERNAL_SEMAPHORE_HANDLE_TYPE_OPAQUE_WIN32_BIT};
        HANDLE sh; VK(vkGetSemaphoreWin32HandleKHR(dev, &gs, &sh));
    }
    VkFenceCreateInfo fp{VK_STRUCTURE_TYPE_FENCE_CREATE_INFO};
    VkFence af, wf; VK(vkCreateFence(dev, &fp, nullptr, &af)); VK(vkCreateFence(dev, &fp, nullptr, &wf));

    VkCommandPoolCreateInfo pc{VK_STRUCTURE_TYPE_COMMAND_POOL_CREATE_INFO}; VkCommandPool pool; VK(vkCreateCommandPool(dev, &pc, nullptr, &pool));
    uint64_t value = 0;
    struct Fmt { VkFormat vk; DXGI_FORMAT dx; int bpp; const char *name; } fmts[] = {
        {VK_FORMAT_R8G8B8A8_UNORM, DXGI_FORMAT_R8G8B8A8_UNORM, 4, "rgba8"},
        {VK_FORMAT_R8G8B8A8_SRGB, DXGI_FORMAT_R8G8B8A8_UNORM_SRGB, 4, "rgba8_srgb"},
        {VK_FORMAT_R16G16B16A16_SFLOAT, DXGI_FORMAT_R16G16B16A16_FLOAT, 8, "rgba16f"},
        {VK_FORMAT_A2B10G10R10_UNORM_PACK32, DXGI_FORMAT_R10G10B10A2_UNORM, 4, "rgb10a2"}};
    for (auto &fm : fmts) {
        const VkImageUsageFlags usage = VK_IMAGE_USAGE_TRANSFER_SRC_BIT | VK_IMAGE_USAGE_TRANSFER_DST_BIT | VK_IMAGE_USAGE_SAMPLED_BIT | VK_IMAGE_USAGE_COLOR_ATTACHMENT_BIT | VK_IMAGE_USAGE_INPUT_ATTACHMENT_BIT;
        for (VkImageUsageFlags extra : {VkImageUsageFlags(0), VkImageUsageFlags(VK_IMAGE_USAGE_STORAGE_BIT)}) {
            VkPhysicalDeviceExternalImageFormatInfo ei{VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_EXTERNAL_IMAGE_FORMAT_INFO, nullptr, VK_EXTERNAL_MEMORY_HANDLE_TYPE_D3D11_TEXTURE_BIT};
            VkPhysicalDeviceImageFormatInfo2 ii{VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_IMAGE_FORMAT_INFO_2, &ei, fm.vk, VK_IMAGE_TYPE_2D, VK_IMAGE_TILING_OPTIMAL, usage | extra, 0};
            VkExternalImageFormatProperties ep{VK_STRUCTURE_TYPE_EXTERNAL_IMAGE_FORMAT_PROPERTIES};
            VkImageFormatProperties2 ip{VK_STRUCTURE_TYPE_IMAGE_FORMAT_PROPERTIES_2, &ep};
            VkResult r = vkGetPhysicalDeviceImageFormatProperties2(pd, &ii, &ip);
            printf("info %s storage %d: result %d external features %#x\n", fm.name, extra != 0, r, ep.externalMemoryProperties.externalMemoryFeatures);
        }
        D3D11_TEXTURE2D_DESC td{256, 128, 1, 1, fm.dx, {1, 0}, D3D11_USAGE_DEFAULT, D3D11_BIND_RENDER_TARGET | D3D11_BIND_SHADER_RESOURCE, 0,
            D3D11_RESOURCE_MISC_SHARED | D3D11_RESOURCE_MISC_SHARED_NTHANDLE};
        ID3D11Texture2D *tex, *rb; HR(d->CreateTexture2D(&td, nullptr, &tex));
        IDXGIResource1 *r1; HANDLE th; HR(tex->QueryInterface(__uuidof(IDXGIResource1), (void **)&r1));
        HR(r1->CreateSharedHandle(nullptr, DXGI_SHARED_RESOURCE_READ | DXGI_SHARED_RESOURCE_WRITE, nullptr, &th));
        VkExternalMemoryImageCreateInfo em{VK_STRUCTURE_TYPE_EXTERNAL_MEMORY_IMAGE_CREATE_INFO, nullptr, VK_EXTERNAL_MEMORY_HANDLE_TYPE_D3D11_TEXTURE_BIT};
        VkImageCreateInfo ic{VK_STRUCTURE_TYPE_IMAGE_CREATE_INFO, &em, 0, VK_IMAGE_TYPE_2D, fm.vk, {256, 128, 1}, 1, 1, VK_SAMPLE_COUNT_1_BIT, VK_IMAGE_TILING_OPTIMAL, usage};
        VkImage img; VK(vkCreateImage(dev, &ic, nullptr, &img));
        VkMemoryRequirements mr; vkGetImageMemoryRequirements(dev, img, &mr);
        VkMemoryWin32HandlePropertiesKHR hp{VK_STRUCTURE_TYPE_MEMORY_WIN32_HANDLE_PROPERTIES_KHR};
        VK(vkGetMemoryWin32HandlePropertiesKHR(dev, VK_EXTERNAL_MEMORY_HANDLE_TYPE_D3D11_TEXTURE_BIT, th, &hp));
        uint32_t bits = hp.memoryTypeBits & mr.memoryTypeBits;
        if (!check(bits != 0, "memory types", bits)) return 1;
        VkMemoryDedicatedAllocateInfo da{VK_STRUCTURE_TYPE_MEMORY_DEDICATED_ALLOCATE_INFO, nullptr, img};
        VkImportMemoryWin32HandleInfoKHR im{VK_STRUCTURE_TYPE_IMPORT_MEMORY_WIN32_HANDLE_INFO_KHR, &da, VK_EXTERNAL_MEMORY_HANDLE_TYPE_D3D11_TEXTURE_BIT, th, nullptr};
        VkMemoryAllocateInfo ma{VK_STRUCTURE_TYPE_MEMORY_ALLOCATE_INFO, &im, mr.size, (uint32_t)__builtin_ctz(bits)};
        VkDeviceMemory mem; VK(vkAllocateMemory(dev, &ma, nullptr, &mem)); VK(vkBindImageMemory(dev, img, mem, 0));
        D3D11_TEXTURE2D_DESC rd = td; rd.BindFlags = 0; rd.MiscFlags = 0; rd.Usage = D3D11_USAGE_STAGING; rd.CPUAccessFlags = D3D11_CPU_ACCESS_READ;
        HR(d->CreateTexture2D(&rd, nullptr, &rb));
        for (int frame = 0; frame < 3; frame++) {
            VkCommandBufferAllocateInfo ca{VK_STRUCTURE_TYPE_COMMAND_BUFFER_ALLOCATE_INFO, nullptr, pool, VK_COMMAND_BUFFER_LEVEL_PRIMARY, 1};
            VkCommandBuffer cb; vkAllocateCommandBuffers(dev, &ca, &cb);
            VkCommandBufferBeginInfo bi{VK_STRUCTURE_TYPE_COMMAND_BUFFER_BEGIN_INFO}; vkBeginCommandBuffer(cb, &bi);
            VkImageMemoryBarrier b{VK_STRUCTURE_TYPE_IMAGE_MEMORY_BARRIER, nullptr, 0, VK_ACCESS_TRANSFER_WRITE_BIT, VK_IMAGE_LAYOUT_UNDEFINED, VK_IMAGE_LAYOUT_TRANSFER_DST_OPTIMAL, VK_QUEUE_FAMILY_IGNORED, VK_QUEUE_FAMILY_IGNORED, img, {VK_IMAGE_ASPECT_COLOR_BIT, 0, 1, 0, 1}};
            vkCmdPipelineBarrier(cb, VK_PIPELINE_STAGE_TOP_OF_PIPE_BIT, VK_PIPELINE_STAGE_TRANSFER_BIT, 0, 0, nullptr, 0, nullptr, 1, &b);
            VkClearColorValue col{{frame == 0 ? 1.f : 0.f, frame == 1 ? 1.f : 0.f, frame == 2 ? 1.f : 0.f, 1.f}};
            vkCmdClearColorImage(cb, img, VK_IMAGE_LAYOUT_TRANSFER_DST_OPTIMAL, &col, 1, &b.subresourceRange);
            b.oldLayout = VK_IMAGE_LAYOUT_TRANSFER_DST_OPTIMAL; b.newLayout = VK_IMAGE_LAYOUT_GENERAL; b.srcAccessMask = VK_ACCESS_TRANSFER_WRITE_BIT; b.dstAccessMask = 0;
            b.srcQueueFamilyIndex = 0; b.dstQueueFamilyIndex = VK_QUEUE_FAMILY_EXTERNAL;
            vkCmdPipelineBarrier(cb, VK_PIPELINE_STAGE_TRANSFER_BIT, VK_PIPELINE_STAGE_BOTTOM_OF_PIPE_BIT, 0, 0, nullptr, 0, nullptr, 1, &b);
            vkEndCommandBuffer(cb);
            // "Present": signals the shared fence.
            ++value;
            VkTimelineSemaphoreSubmitInfo ts{VK_STRUCTURE_TYPE_TIMELINE_SEMAPHORE_SUBMIT_INFO, nullptr, 0, nullptr, 1, &value};
            VkSubmitInfo su{VK_STRUCTURE_TYPE_SUBMIT_INFO, &ts, 0, nullptr, nullptr, 1, &cb, 1, &tsem};
            VK(vkQueueSubmit(q, 1, &su, VK_NULL_HANDLE));
            // Direct3D waits on the GPU, copies, reads back.
            HR(ctx->Wait(fence, value)); ctx->CopyResource(rb, tex); HR(ctx->Signal(fence, ++value)); ctx->Flush();
            D3D11_MAPPED_SUBRESOURCE map; HR(ctx->Map(rb, 0, D3D11_MAP_READ, 0, &map));
            unsigned char *px = (unsigned char *)map.pData + 100 * map.RowPitch + 200 * fm.bpp;
            uint64_t v = 0; memcpy(&v, px, fm.bpp); ctx->Unmap(rb, 0);
            uint64_t want = fm.bpp == 8 ? (0x3C00ull << (16 * frame) | 0x3C00ull << 48) : fm.dx == DXGI_FORMAT_R10G10B10A2_UNORM ? (0x3FFull << (10 * frame) | 3ull << 30) : (0xFFull << (8 * frame) | 0xFFull << 24);
            std::string nm = std::string("pixel ") + fm.name; check(v == want, nm.c_str(), v);
            // "Acquire": the CPU waits for the copy, then our queue signals
            // the app's semaphore and fence; the app's queue waits on it.
            HANDLE ev = CreateEventW(nullptr, FALSE, FALSE, nullptr); HR(fence->SetEventOnCompletion(value, ev)); check(WaitForSingleObject(ev, 2000) == 0, "copy done", value); CloseHandle(ev);
            VkSubmitInfo sg{VK_STRUCTURE_TYPE_SUBMIT_INFO, nullptr, 0, nullptr, nullptr, 0, nullptr, 1, &apps};
            VK(vkQueueSubmit(oq, 1, &sg, af)); VK(vkWaitForFences(dev, 1, &af, VK_TRUE, 2000000000ull)); VK(vkResetFences(dev, 1, &af));
            VkPipelineStageFlags ws = VK_PIPELINE_STAGE_ALL_COMMANDS_BIT;
            VkSubmitInfo w{VK_STRUCTURE_TYPE_SUBMIT_INFO, nullptr, 1, &apps, &ws};
            VK(vkQueueSubmit(q, 1, &w, wf)); VK(vkWaitForFences(dev, 1, &wf, VK_TRUE, 2000000000ull)); VK(vkResetFences(dev, 1, &wf));
        }
    }
    QueryPerformanceCounter(&t1);
    printf("info total ms %.1f\n", (t1.QuadPart - t0.QuadPart) * 1000.0 / f.QuadPart);
    vkQueueWaitIdle(q);
    printf("info failures %d\ndone\n", failures);
    fflush(stdout);
    return failures != 0;
}

static int contain(const char *self, bool lpac, bool exports) {
    PSID sid; HRESULT hr = CreateAppContainerProfile(L"andruna.spike.vulkan", L"andruna.spike.vulkan", L"spike", nullptr, 0, &sid);
    if (hr == HRESULT_FROM_WIN32(ERROR_ALREADY_EXISTS)) hr = DeriveAppContainerSidFromAppContainerName(L"andruna.spike.vulkan", &sid);
    if (FAILED(hr)) return printf("FAIL profile %#lx\n", hr), 1;
    // The probe's own file only.
    PACL old, acl; PSECURITY_DESCRIPTOR sd; EXPLICIT_ACCESSA ea{};
    GetNamedSecurityInfoA(self, SE_FILE_OBJECT, DACL_SECURITY_INFORMATION, nullptr, nullptr, &old, nullptr, &sd);
    ea.grfAccessPermissions = GENERIC_READ | GENERIC_EXECUTE; ea.grfAccessMode = GRANT_ACCESS; ea.Trustee.TrusteeForm = TRUSTEE_IS_SID; ea.Trustee.ptstrName = (char *)sid;
    SetEntriesInAclA(1, &ea, old, &acl);
    SetNamedSecurityInfoA((char *)self, SE_FILE_OBJECT, DACL_SECURITY_INFORMATION, nullptr, nullptr, acl, nullptr);
    SECURITY_CAPABILITIES sc{sid, nullptr, 0, 0};
    SIZE_T n = 0; InitializeProcThreadAttributeList(nullptr, 2, 0, &n); std::vector<char> buf(n);
    auto al = (LPPROC_THREAD_ATTRIBUTE_LIST)buf.data(); InitializeProcThreadAttributeList(al, 2, 0, &n);
    UpdateProcThreadAttribute(al, 0, PROC_THREAD_ATTRIBUTE_SECURITY_CAPABILITIES, &sc, sizeof sc, nullptr, nullptr);
    DWORD out = 1; if (lpac) UpdateProcThreadAttribute(al, 0, PROC_THREAD_ATTRIBUTE_ALL_APPLICATION_PACKAGES_POLICY, &out, sizeof out, nullptr, nullptr);
    STARTUPINFOEXA si{}; si.StartupInfo.cb = sizeof si; si.lpAttributeList = al; si.StartupInfo.dwFlags = STARTF_USESTDHANDLES;
    for (auto h : {STD_OUTPUT_HANDLE, STD_ERROR_HANDLE}) SetHandleInformation(GetStdHandle(h), HANDLE_FLAG_INHERIT, HANDLE_FLAG_INHERIT);
    si.StartupInfo.hStdOutput = GetStdHandle(STD_OUTPUT_HANDLE); si.StartupInfo.hStdError = GetStdHandle(STD_ERROR_HANDLE);
    std::string cmd = std::string("\"") + self + (exports ? "\" run export" : "\" run"); PROCESS_INFORMATION pi;
    fflush(stdout);
    if (!CreateProcessA(self, cmd.data(), nullptr, nullptr, TRUE, EXTENDED_STARTUPINFO_PRESENT | CREATE_NO_WINDOW, nullptr, nullptr, &si.StartupInfo, &pi)) return printf("FAIL start %lu\n", GetLastError()), 1;
    DWORD code = WaitForSingleObject(pi.hProcess, 60000); if (code != 0) TerminateProcess(pi.hProcess, 99);
    GetExitCodeProcess(pi.hProcess, &code); printf("info exit %#lx\n", code);
    DeleteAppContainerProfile(L"andruna.spike.vulkan");
    return code != 0;
}

int main(int c, char **v) {
    if (c > 1 && !strcmp(v[1], "contain")) { char p[MAX_PATH]; GetModuleFileNameA(nullptr, p, sizeof p); return contain(p, c > 2 && !strcmp(v[2], "lpac"), c > 2 && !strcmp(v[2], "export")); }
    return run(c > 2 && !strcmp(v[2], "export"));
}
