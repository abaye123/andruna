//! `andruna-app --child <handle>`: a program a guest started with
//! `execve` after `vfork` (ADR 0225).
//!
//! The parent's andruna-lx created this process from its own executable,
//! so it runs in the parent's AppContainer and job, and passed a start
//! record over the inherited pipe `<handle>`: the program, its arguments
//! and environment, the parent's mounts and properties and the child's
//! descriptors ([`andruna_lx::child::adopt`]). The process sets lx up from
//! it and runs the program on andruna-linker, as `--exec` does. If the
//! program cannot be started, the process ends with status 127, as a
//! shell reports a command it could not run: the parent's `execve` has
//! already returned.

/// Runs the child; returns the exit status when the program could not
/// start (a program that runs ends the process itself).
pub fn run(handle: &str) -> i32 {
    match start(handle) {
        Ok(never) => match never {},
        Err(e) => {
            eprintln!("andruna-app: child: {e}");
            127
        }
    }
}

fn start(handle: &str) -> Result<std::convert::Infallible, String> {
    use andruna_linker::process::{Program, run};
    let a = andruna_lx::child::adopt(handle)?;
    if !a.exe.is_file() {
        return Err(format!("{} not found", a.exe.display()));
    }
    andruna_lx::child::set_loader_search(&a.search);
    // Name resolution through netd's proxy socket (ADR 0065), as the parent
    // has it.
    if let Err(e) = andruna_lx::inet::dns::register() {
        eprintln!("andruna-app: child: dnsproxyd: errno {}", e.0);
    }
    crate::register_host_functions();
    let config = andruna_linker::Config {
        search: a.search,
        ..Default::default()
    };
    run(Program {
        config,
        exe: a.exe.display().to_string(),
        args: a.argv,
        env: a.envp,
    })
    .map_err(|e| e.to_string())
}
