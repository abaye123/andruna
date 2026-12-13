// The C interface of andruna-xlate's JIT: one dynarmic A64 Jit per guest
// thread, with the guest's memory being this process's address space
// (fastmem with base 0). Everything that is not a plain memory access is
// handed to the Rust side through the halt reasons and the callback table.
//
// This file is part of Andruna (AGPL-3.0-only).

#include <array>
#include <cstdint>
#include <cstring>
#include <cstdlib>
#include <memory>
#include <new>
#include <optional>

#include <dynarmic/interface/A64/a64.h>
#include <dynarmic/interface/A64/config.h>
#include <dynarmic/interface/exclusive_monitor.h>


using Dynarmic::HaltReason;
using Dynarmic::A64::Vector;

namespace {

// Halt reasons used by andruna-xlate (the Rust side reads them as bits).
constexpr HaltReason kHaltSvc = HaltReason::UserDefined1;
constexpr HaltReason kHaltFault = HaltReason::MemoryAbort;
constexpr HaltReason kHaltException = HaltReason::UserDefined3;
constexpr HaltReason kHaltRequest = HaltReason::UserDefined4;

}  // namespace

namespace {

void (*g_no_memory)(uint64_t size) = nullptr;

}  // namespace

// The C++ code of the host allocates through these. A failure is reported
// with its size before it becomes std::bad_alloc, which nothing catches on
// the way out of translated code.
void* operator new(std::size_t size) {
    void* p = std::malloc(size ? size : 1);
    if (!p) {
        if (g_no_memory) {
            g_no_memory(size);
        }
        throw std::bad_alloc();
    }
    return p;
}

void operator delete(void* p) noexcept {
    std::free(p);
}

void operator delete(void* p, std::size_t) noexcept {
    std::free(p);
}

extern "C" {

void xl_set_no_memory_hook(void (*hook)(uint64_t size)) {
    g_no_memory = hook;
}

/// Callbacks into Rust. `ctx` is the Rust thread state of the Jit.
struct XlCallbacks {
    void* ctx;
    /// True when `vaddr` lies in guest arm64 code.
    bool (*is_code)(void* ctx, uint64_t vaddr);
    /// Reads `size` bytes at `vaddr` into `out`; false when the access faults.
    bool (*read)(void* ctx, uint64_t vaddr, void* out, uint32_t size);
    /// Writes `size` bytes from `in` to `vaddr`; false when the access faults.
    bool (*write)(void* ctx, uint64_t vaddr, const void* in, uint32_t size);
    /// Compare-and-swap of `size` bytes; returns 1 on success, 0 on mismatch, -1 on fault.
    int (*cmpxchg)(void* ctx, uint64_t vaddr, const void* expected, const void* desired, uint32_t size);
    /// An instruction cache line was invalidated by guest code.
    void (*icache_invalidate)(void* ctx, uint64_t vaddr);
    /// The guest's counter (CNTPCT_EL0).
    uint64_t (*counter)(void* ctx);
    /// A block starting at `pc` was translated.
    void (*block_translated)(void* ctx, uint64_t pc);
    /// A call of a host function (the `svc` the JIT sees at a non-guest
    /// address; `pc` is after it), made right away from the JIT's callback;
    /// false when it needs the run loop (the JIT then stops).
    bool (*host_call)(void* ctx, uint64_t pc);
    /// An instruction at `pc` the JIT has no implementation of. Returns 1
    /// when the Rust side emulated it (registers and PC set), 0 when it is
    /// undefined (SIGILL), and for a fault -1 (read), -2 (write) or -3
    /// (misaligned) with the address in `*fault_addr`.
    int (*interpret)(void* ctx, uint64_t pc, uint32_t insn, uint64_t* fault_addr);
};

struct XlConfig {
    uint64_t processor_id;
    uint32_t cntfrq;
    uint32_t code_cache_mb;
    uint64_t* tpidr_el0;
    const uint64_t* tpidrro_el0;
    /// Faults stop at the faulting instruction with exact registers
    /// (slower: guest registers are not kept in host registers across
    /// instructions).
    uint32_t precise_faults;
    /// NaN results need not be the architecture's exact NaNs (faster
    /// floating point; dynarmic's Unsafe_InaccurateNaN).
    uint32_t inexact_nans;
};

/// What a halt left behind for the Rust side.
struct XlEvent {
    uint64_t fault_addr;
    /// 0: none, 1: write, 2: read, 3: misaligned atomic access.
    uint32_t fault_write;
    uint32_t svc;
    uint64_t exception_pc;
    uint32_t exception;
    uint32_t pad;
};

}  // extern "C"

namespace {

std::unique_ptr<Dynarmic::ExclusiveMonitor> g_monitor;

class Callbacks final : public Dynarmic::A64::UserCallbacks {
public:
    explicit Callbacks(const XlCallbacks& cb)
            : cb(cb) {}

    Dynarmic::A64::Jit* jit = nullptr;
    XlEvent event{};

    std::optional<std::uint32_t> MemoryReadCode(std::uint64_t vaddr) override {
        if (cb.is_code(cb.ctx, vaddr)) {
            std::uint32_t insn = 0;
            if (cb.read(cb.ctx, vaddr, &insn, 4)) {
                return insn;
            }
        }
        // Outside guest code: a host function. `svc #0xa64e` marks the
        // call; the Rust side calls the host function at PC - 4.
        return 0xD4000001u | (0xA64Eu << 5);
    }

    template<typename T>
    T Read(std::uint64_t vaddr) {
        T v{};
        if (!cb.read(cb.ctx, vaddr, &v, sizeof(T))) {
            Fault(vaddr, false);
        }
        return v;
    }
    template<typename T>
    void Write(std::uint64_t vaddr, T v) {
        if (!cb.write(cb.ctx, vaddr, &v, sizeof(T))) {
            Fault(vaddr, true);
        }
    }
    template<typename T>
    bool Exclusive(std::uint64_t vaddr, T value, T expected) {
        const int r = cb.cmpxchg(cb.ctx, vaddr, &expected, &value, sizeof(T));
        if (r < 0) {
            Fault(vaddr, true);
            return false;
        }
        return r == 1;
    }

    std::uint8_t MemoryRead8(std::uint64_t a) override { return Read<std::uint8_t>(a); }
    std::uint16_t MemoryRead16(std::uint64_t a) override { return Read<std::uint16_t>(a); }
    std::uint32_t MemoryRead32(std::uint64_t a) override { return Read<std::uint32_t>(a); }
    std::uint64_t MemoryRead64(std::uint64_t a) override { return Read<std::uint64_t>(a); }
    Vector MemoryRead128(std::uint64_t a) override { return Read<Vector>(a); }
    void MemoryWrite8(std::uint64_t a, std::uint8_t v) override { Write(a, v); }
    void MemoryWrite16(std::uint64_t a, std::uint16_t v) override { Write(a, v); }
    void MemoryWrite32(std::uint64_t a, std::uint32_t v) override { Write(a, v); }
    void MemoryWrite64(std::uint64_t a, std::uint64_t v) override { Write(a, v); }
    void MemoryWrite128(std::uint64_t a, Vector v) override { Write(a, v); }
    bool MemoryWriteExclusive8(std::uint64_t a, std::uint8_t v, std::uint8_t e) override { return Exclusive(a, v, e); }
    bool MemoryWriteExclusive16(std::uint64_t a, std::uint16_t v, std::uint16_t e) override { return Exclusive(a, v, e); }
    bool MemoryWriteExclusive32(std::uint64_t a, std::uint32_t v, std::uint32_t e) override { return Exclusive(a, v, e); }
    bool MemoryWriteExclusive64(std::uint64_t a, std::uint64_t v, std::uint64_t e) override { return Exclusive(a, v, e); }
    bool MemoryWriteExclusive128(std::uint64_t a, Vector v, Vector e) override { return Exclusive(a, v, e); }

    void InterpreterFallback(std::uint64_t pc, size_t) override {
        // dynarmic has no implementation of the instruction. Its guest
        // registers and PC are stored (the block ends before it), so the
        // Rust side may emulate it right here; execution then goes on at
        // the PC it set.
        std::uint32_t insn = 0;
        if (cb.read(cb.ctx, pc, &insn, 4)) {
            std::uint64_t addr = 0;
            const int r = cb.interpret(cb.ctx, pc, insn, &addr);
            if (r == 1) {
                return;
            }
            if (r < 0) {
                event.fault_addr = addr;
                event.fault_write = r == -2 ? 1 : r == -1 ? 2 : 3;
                jit->HaltExecution(kHaltFault);
                return;
            }
        }
        // Undefined: SIGILL.
        event.exception_pc = pc;
        event.exception = static_cast<std::uint32_t>(Dynarmic::A64::Exception::UnallocatedEncoding);
        jit->HaltExecution(kHaltException);
    }

    void CallSVC(std::uint32_t swi) override {
        // Guest registers and the PC are stored before the call (it ends
        // the block), so the host call can run here, without leaving the
        // JIT, when the Rust side can do it.
        if (swi == 0xA64E && cb.host_call(cb.ctx, jit->GetPC())) {
            return;
        }
        event.svc = swi;
        jit->HaltExecution(kHaltSvc);
    }

    void ExceptionRaised(std::uint64_t pc, Dynarmic::A64::Exception exception) override {
        using Dynarmic::A64::Exception;
        switch (exception) {
        case Exception::WaitForInterrupt:
        case Exception::WaitForEvent:
        case Exception::SendEvent:
        case Exception::SendEventLocal:
        case Exception::Yield:
            // Hints: nothing to do in a user process.
            return;
        default:
            event.exception_pc = pc;
            event.exception = static_cast<std::uint32_t>(exception);
            jit->HaltExecution(kHaltException);
        }
    }

    void InstructionCacheOperationRaised(Dynarmic::A64::InstructionCacheOperation op, std::uint64_t vaddr) override {
        if (op == Dynarmic::A64::InstructionCacheOperation::InvalidateByVAToPoU) {
            cb.icache_invalidate(cb.ctx, vaddr);
        } else {
            cb.icache_invalidate(cb.ctx, ~0ull);
        }
    }

    void BlockTranslated(std::uint64_t pc) override { cb.block_translated(cb.ctx, pc); }

    void AddTicks(std::uint64_t) override {}
    std::uint64_t GetTicksRemaining() override { return ~0ull; }
    std::uint64_t GetCNTPCT() override { return cb.counter(cb.ctx); }

private:
    void Fault(std::uint64_t vaddr, bool write) {
        if (!(event.fault_addr || event.fault_write)) {
            event.fault_addr = vaddr;
            event.fault_write = write ? 1 : 2;
        }
        jit->HaltExecution(kHaltFault);
    }

    XlCallbacks cb;
};

struct XlJit {
    std::unique_ptr<Callbacks> callbacks;
    std::unique_ptr<Dynarmic::A64::Jit> jit;
};

}  // namespace

extern "C" {

/// Creates the process-wide exclusive monitor; called once before any Jit.
void xl_monitor_init(uint64_t processors) {
    if (!g_monitor) {
        g_monitor = std::make_unique<Dynarmic::ExclusiveMonitor>(processors);
    }
}

void* xl_jit_new(const XlConfig* cfg, const XlCallbacks* cb) {
    auto j = new XlJit;
    j->callbacks = std::make_unique<Callbacks>(*cb);
    Dynarmic::A64::UserConfig conf;
    conf.callbacks = j->callbacks.get();
    conf.processor_id = cfg->processor_id;
    conf.global_monitor = g_monitor.get();
    conf.tpidr_el0 = cfg->tpidr_el0;
    conf.tpidrro_el0 = cfg->tpidrro_el0;
    conf.cntfrq_el0 = cfg->cntfrq;
    // DC ZVA prohibited (DZP), so guest code zeroes memory with stores.
    conf.dczid_el0 = 0x14;
    // The guest's memory is this process's: fastmem at base 0 over the
    // whole user address space; a faulting access is retried through the
    // callbacks, which report the fault.
    conf.fastmem_pointer = 0;
    conf.fastmem_address_space_bits = 64;
    conf.silently_mirror_fastmem = false;
    conf.recompile_on_fastmem_failure = true;
    conf.fastmem_exclusive_access = true;
    conf.recompile_on_exclusive_fastmem_failure = true;
    conf.page_table = nullptr;
    conf.enable_cycle_counting = false;
    conf.code_cache_size = static_cast<size_t>(cfg->code_cache_mb) * 1024 * 1024;
    conf.hook_data_cache_operations = false;
    conf.hook_hint_instructions = false;
    conf.define_unpredictable_behaviour = true;
    conf.check_halt_on_memory_access = cfg->precise_faults != 0;
    if (cfg->inexact_nans) {
        conf.unsafe_optimizations = true;
        conf.optimizations = conf.optimizations | Dynarmic::OptimizationFlag::Unsafe_InaccurateNaN;
    }
    j->jit = std::make_unique<Dynarmic::A64::Jit>(conf);
    j->callbacks->jit = j->jit.get();
    return j;
}

void xl_jit_free(void* p) {
    delete static_cast<XlJit*>(p);
}

uint32_t xl_jit_run(void* p, XlEvent* event) {
    auto j = static_cast<XlJit*>(p);
    j->callbacks->event = {};
    const auto r = j->jit->Run();
    *event = j->callbacks->event;
    return static_cast<uint32_t>(r);
}

/// Requests a halt (any thread).
void xl_jit_halt(void* p) {
    static_cast<XlJit*>(p)->jit->HaltExecution(kHaltRequest);
}

void xl_jit_clear_halt(void* p, uint32_t reasons) {
    static_cast<XlJit*>(p)->jit->ClearHalt(static_cast<HaltReason>(reasons));
}

void xl_jit_invalidate(void* p, uint64_t start, uint64_t len) {
    static_cast<XlJit*>(p)->jit->InvalidateCacheRange(start, len);
}

void xl_jit_clear_cache(void* p) {
    static_cast<XlJit*>(p)->jit->ClearCache();
}

/// The guest's register file, as the Rust side exchanges it.
struct XlState {
    uint64_t x[31];
    uint64_t sp;
    uint64_t pc;
    uint32_t pstate;
    uint32_t fpcr;
    uint32_t fpsr;
    uint32_t pad;
    uint64_t v[64];
};

void xl_jit_get_state(void* p, XlState* s) {
    auto& jit = *static_cast<XlJit*>(p)->jit;
    const auto x = jit.GetRegisters();
    std::memcpy(s->x, x.data(), sizeof(s->x));
    s->sp = jit.GetSP();
    s->pc = jit.GetPC();
    s->pstate = jit.GetPstate();
    s->fpcr = jit.GetFpcr();
    s->fpsr = jit.GetFpsr();
    const auto v = jit.GetVectors();
    std::memcpy(s->v, v.data(), sizeof(s->v));
}

void xl_jit_set_state(void* p, const XlState* s) {
    auto& jit = *static_cast<XlJit*>(p)->jit;
    std::array<std::uint64_t, 31> x;
    std::memcpy(x.data(), s->x, sizeof(s->x));
    jit.SetRegisters(x);
    jit.SetSP(s->sp);
    jit.SetPC(s->pc);
    jit.SetPstate(s->pstate);
    jit.SetFpcr(s->fpcr);
    jit.SetFpsr(s->fpsr);
    std::array<Vector, 32> v;
    std::memcpy(v.data(), s->v, sizeof(s->v));
    jit.SetVectors(v);
    jit.ClearExclusiveState();
}

/// The registers of a call: x0-x7, sp, x30 and v0-v7 (low 128 bits).
struct XlCallRegs {
    uint64_t x[8];
    uint64_t sp;
    uint64_t lr;
    uint64_t x8;
    uint64_t pad;
    uint64_t v[16];
};

void xl_jit_get_call(void* p, XlCallRegs* c) {
    auto& jit = *static_cast<XlJit*>(p)->jit;
    for (size_t i = 0; i < 8; i++) {
        c->x[i] = jit.GetRegister(i);
    }
    c->x8 = jit.GetRegister(8);
    c->lr = jit.GetRegister(30);
    c->sp = jit.GetSP();
    for (size_t i = 0; i < 8; i++) {
        const auto v = jit.GetVector(i);
        c->v[2 * i] = v[0];
        c->v[2 * i + 1] = v[1];
    }
}

/// Sets x0, x1, v0, v1 and the PC after a host call.
void xl_jit_set_return(void* p, uint64_t x0, uint64_t x1, const uint64_t* v0, const uint64_t* v1, uint64_t pc) {
    auto& jit = *static_cast<XlJit*>(p)->jit;
    jit.SetRegister(0, x0);
    jit.SetRegister(1, x1);
    jit.SetVector(0, Vector{v0[0], v0[1]});
    jit.SetVector(1, Vector{v1[0], v1[1]});
    jit.SetPC(pc);
}

uint64_t xl_jit_get_reg(void* p, uint32_t i) {
    auto& jit = *static_cast<XlJit*>(p)->jit;
    return i == 31 ? jit.GetSP() : jit.GetRegister(i);
}

void xl_jit_set_reg(void* p, uint32_t i, uint64_t v) {
    auto& jit = *static_cast<XlJit*>(p)->jit;
    if (i == 31) {
        jit.SetSP(v);
    } else {
        jit.SetRegister(i, v);
    }
}

/// Prints the JIT's translated blocks to stdout (profiling).
void xl_jit_dump_all(void* p) {
    static_cast<XlJit*>(p)->jit->DumpDisassembly();
}

/// Translates the block at `pc` without running it.
void xl_jit_precompile(void* p, uint64_t pc) {
    static_cast<XlJit*>(p)->jit->Precompile(pc);
}

/// The JIT's host code region.
void xl_jit_code_range(void* p, uint64_t* start, uint64_t* size) {
    std::uintptr_t s = 0;
    std::size_t n = 0;
    static_cast<XlJit*>(p)->jit->GetCodeRange(s, n);
    *start = s;
    *size = n;
}

uint64_t xl_jit_get_pc(void* p) {
    return static_cast<XlJit*>(p)->jit->GetPC();
}

void xl_jit_set_pc(void* p, uint64_t pc) {
    static_cast<XlJit*>(p)->jit->SetPC(pc);
}

}  // extern "C"
