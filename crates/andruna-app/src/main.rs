//! `andruna-app`: starts ART on andruna-linker (see the library
//! documentation and the crate README).

use andruna_app::{
    Action, ArtRoot, Layout, USAGE, connect_compositor, exe_dir, execute, mounted_entries, parse,
    plan,
};

/// The system allocator, with allocation sites recorded when
/// `ANDRUNA_MEMORY_SITES` is set (docs/plan/memory-baseline.md).
#[global_allocator]
static ALLOCATOR: andruna_app::alloc_sites::Tracking = andruna_app::alloc_sites::Tracking;

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.len() == 1 && args[0] == "--host" {
        std::process::exit(andruna_app::host::run());
    }
    // A program a guest started with execve (ADR 0225).
    if args.len() == 2 && args[0] == "--child" {
        std::process::exit(andruna_app::child::run(&args[1]));
    }
    if args.len() == 1 && args[0] == "--vulkan-probe" {
        andruna_app::vulkan_probe();
        return;
    }
    if args.first().is_some_and(|a| a == "--window-host") {
        let check = match &args[1..] {
            [] => false,
            [a] if a == "--check-display-events" => true,
            _ => {
                eprintln!("andruna-app: --window-host [--check-display-events]");
                std::process::exit(2);
            }
        };
        std::process::exit(andruna_app::host::run_window_only(check));
    }
    if args.iter().any(|a| a == "--help" || a == "-h") {
        println!("{USAGE}");
        return;
    }
    if let Err(e) = start(&args) {
        eprintln!("andruna-app: {e}");
        std::process::exit(2);
    }
}

fn start(args: &[String]) -> Result<(), String> {
    andruna_linker::profile::mark("andruna-app main");
    let opts = parse(args).map_err(|e| format!("{e}\n{USAGE}"))?;
    let art = match ArtRoot::locate(opts.art_root.as_deref(), exe_dir().as_deref()) {
        Ok(a) => a,
        // A native program needs no ART; its tree gets an empty ART
        // directory (bionic then comes from the library search path).
        Err(_) if matches!(opts.action, Action::Exec { .. }) && opts.art_root.is_none() => {
            ArtRoot::empty_in(opts.data.as_deref())?
        }
        Err(e) => return Err(e),
    };
    let layout = Layout::new(art, opts.data.as_deref());
    let entries = mounted_entries(&opts.action);
    let p = plan(&opts, &layout)?;
    layout.install(&entries)?;
    andruna_linker::profile::mark("guest tree mounted");
    if opts.adopt_handles {
        andruna_lx::handles::enable();
    }
    if let Some(h) = &opts.compositor {
        connect_compositor(h)?;
        andruna_linker::profile::mark("compositor connected");
    }
    if std::env::var_os("ANDRUNA_APP_TRACE").is_some() {
        eprintln!("andruna-app: {} {}", p.exe.display(), p.argv.join(" "));
    }
    match execute(p)? {}
}
