//! How many app processes there may be (ADR 0262), in one place.
//!
//! sysd holds to [`ProcessLimits::total`]; the others are the system
//! server's, which ranks the processes: it learns them from the
//! `process-limits` line at its start and ends the processes that are too
//! many or that nobody has used for long, the ones unused for longest first
//! (java/services `ProcessRanking`).

/// The limits of app processes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ProcessLimits {
    /// Host processes sysd runs at once, of all packages. A start beyond it
    /// is refused.
    pub total: usize,
    /// Processes kept that nobody needs, of all packages.
    pub cached: usize,
    /// The same of one package.
    pub cached_per_app: usize,
    /// Private memory (commit) in bytes that the cached processes beside
    /// their package's main one may have together: a package with one
    /// process never counts here.
    pub cached_memory: u64,
}

impl ProcessLimits {
    pub const DEFAULT: Self = Self {
        total: 32,
        cached: 4,
        cached_per_app: 2,
        cached_memory: 512 << 20,
    };
}

impl Default for ProcessLimits {
    fn default() -> Self {
        Self::DEFAULT
    }
}
