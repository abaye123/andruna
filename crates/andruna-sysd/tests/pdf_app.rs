//! android.graphics.pdf.PdfRenderer in an app process (ADR 0168):
//! `tests/pdf-app` opens assets/pages.pdf (two pages of filled rectangles
//! written by its build.py), reports the page count and sizes, renders page
//! 1 for display without clip or matrix, with a clip and with a matrix, and
//! page 2 for print with a matrix, and reports the pixels at known points;
//! then what the renderer does for a page out of range, after close and for
//! a file that is not a PDF. The test compares every pixel with the color
//! the page has there. Then the app writes a PDF of its own and prints (ADR
//! 0242) on a printer of the test's.
//!
//! Needs what crates/andruna-sysd/tests/headless.rs needs, with this
//! branch's libpdfclient.so in the framework (cargo xtask guest-dev
//! framework, or the farm); skipped without it unless
//! `ANDRUNA_REQUIRE_GUEST=1` / `ANDRUNA_REQUIRE_FRAMEWORK=1`.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use andruna_sysd::apps::store::{DatabaseStore, RecordStore};
use andruna_sysd::binder::{Binder, ServiceManagerConfig};
use andruna_sysd::input::{InputConfig, InputServices, InputSetup};
use andruna_sysd::supervisor::FrameworkRuntime;
use andruna_sysd::{Activity, Layout, Supervisor};

mod common;
use common::printer::{H, TestPrinter, W};

const PACKAGE: &str = "org.andruna.pdf";

fn framework_missing(what: &str) {
    if std::env::var_os("ANDRUNA_REQUIRE_FRAMEWORK").is_some() {
        panic!("{what}");
    }
    eprintln!("skipped: {what}");
}

fn system_root() -> PathBuf {
    std::env::var_os("ANDRUNA_SYSTEM_ROOT")
        .map(PathBuf::from)
        .unwrap_or_else(|| common::repo().join(r"out\guest\x64\system-root"))
}

struct KillOnDrop(std::process::Child);

impl Drop for KillOnDrop {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// The "pdf: " reports of `package` in sysd's log (its app output).
fn reports(log: &Path, package: &str) -> Vec<String> {
    let text = std::fs::read_to_string(log).unwrap_or_default();
    let pkg = format!("package={package} ");
    text.lines()
        .filter(|l| l.contains("event=app_output") && l.contains(&pkg))
        .filter_map(|l| {
            let i = l.find("): pdf: ")? + "): pdf: ".len();
            let v = &l[i..];
            Some(v.strip_suffix('"').unwrap_or(v).to_string())
        })
        .collect()
}

/// Starts `package` and waits until it reports "done"; its reports of this
/// run.
fn run(supervisor: &Arc<Supervisor>, log: &Path, package: &str) -> Vec<String> {
    let before = reports(log, package).len();
    if supervisor.host_pid(package).is_some() {
        supervisor.stop(package).unwrap();
        let t = Instant::now();
        while supervisor.host_pid(package).is_some() {
            assert!(
                t.elapsed() < Duration::from_secs(10),
                "{package} did not stop"
            );
            std::thread::sleep(Duration::from_millis(20));
        }
    }
    supervisor.start(package).expect("start");
    let end = Instant::now() + Duration::from_secs(120);
    loop {
        let r: Vec<String> = reports(log, package).into_iter().skip(before).collect();
        if let Some(f) = r.iter().find(|l| l.starts_with("failed")) {
            panic!("{package}: {f} (reports: {r:?})");
        }
        if r.iter().any(|l| l == "done") {
            return r;
        }
        assert!(Instant::now() < end, "{package} did not finish: {r:?}");
        std::thread::sleep(Duration::from_millis(50));
    }
}

#[test]
fn an_app_renders_pdf_pages() {
    let Some((art, _)) = common::guest() else {
        return;
    };
    let system = system_root();
    if let Err(e) = andruna_sysd::framework_files(&art) {
        framework_missing(&format!("the framework is not staged: {e}"));
        return;
    }
    let Some(app) = common::app_exe_quiet() else {
        common::missing("andruna-app.exe");
        return;
    };
    let sm_cfg = match std::env::var_os("ANDRUNA_SERVICEMANAGER") {
        Some(_) => ServiceManagerConfig::locate(app.parent().unwrap()),
        None => ServiceManagerConfig::in_system_root(
            std::env::var_os("ANDRUNA_ELF")
                .map(PathBuf::from)
                .unwrap_or_else(|| app.with_file_name("andruna-elf.exe")),
            &system,
        ),
    };
    let Some(sm_cfg) = sm_cfg.filter(|c| c.elf_runner.is_file()) else {
        framework_missing("servicemanager or andruna-elf is not built");
        return;
    };
    let root = Path::new(env!("CARGO_TARGET_TMPDIR"))
        .join(format!("andruna-sysd-pdf-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).unwrap();
    let _ = andruna_sysd::log::init(&root, "sysd");
    let log = root.join("sysd.log");
    eprintln!("log: {}", log.display());
    let layout = Layout::new(root.clone());
    let Some(config) = common::host_config(&root, &art, true) else {
        return;
    };
    common::stage_graphics(&system, &config.exe);

    let binder = Binder::start(&format!(
        r"\\.\pipe\Andruna.binder.pdf.{}",
        std::process::id()
    ))
    .unwrap();
    let sm = KillOnDrop(
        binder
            .start_servicemanager(&sm_cfg, &root.join("servicemanager-root"))
            .expect("servicemanager starts"),
    );
    let _inputd = InputConfig::beside(&sm_cfg).map(|cfg| {
        InputServices::start(
            &binder,
            &cfg,
            &root.join("inputd-root"),
            &InputSetup::current(),
        )
        .expect("andruna_inputd starts")
    });
    let store = Arc::new(andruna_sysd::open_store(&layout, false).unwrap());
    let supervisor = Arc::new(
        Supervisor::with(
            config,
            layout.clone(),
            Box::new(DatabaseStore::new(
                store.clone(),
                RecordStore::new(layout.clone()),
            )),
            Arc::new(Activity::new(Duration::from_secs(3600))),
        )
        .unwrap(),
    );
    supervisor.enable_framework(FrameworkRuntime::new(
        binder.server().clone(),
        system
            .join("lib64")
            .is_dir()
            .then(|| std::path::absolute(&system).unwrap()),
        vec!["servicemanager.ready=true".into()],
    ));
    let apk = Path::new(env!("CARGO_MANIFEST_DIR")).join(r"..\..\tests\pdf-app\pdf.apk");
    let report = store.install(&[apk]).expect("install");
    assert_eq!(report.record.package, PACKAGE);

    let printer = TestPrinter::default();
    supervisor.print().set_printer(Box::new(printer.clone()));

    let t = Instant::now();
    let r = run(&supervisor, &log, PACKAGE);
    println!("pdf: {:.1} s: {r:#?}", t.elapsed().as_secs_f64());
    let find = |prefix: &str| {
        r.iter()
            .find(|l| l.starts_with(prefix))
            .unwrap_or_else(|| panic!("{prefix:?} missing in {r:?}"))
            .clone()
    };
    const RED: &str = "ffff0000";
    const BLUE: &str = "ff0000ff";
    const GREEN: &str = "ff00ff00";
    // The bitmap's own color where the page paints nothing.
    const GRAY: &str = "ff808080";

    // Sizes in points, as PdfRenderer.Page reports them.
    assert_eq!(find("pages "), "pages 2 0:200x100 1:300x400");
    // No clip, no matrix: the page stretched over the bitmap.
    assert_eq!(
        find("display "),
        format!("display 50,50={RED} 150,25={BLUE} 150,75={GRAY}")
    );
    // A clip without a matrix: the page stretched into the clip, nothing
    // drawn outside it.
    assert_eq!(
        find("clip "),
        format!("clip 50,50={GRAY} 125,50={RED} 175,25={BLUE} 175,75={GRAY}")
    );
    // A matrix that scales by 2: the edge between red and blue at x 200.
    assert_eq!(
        find("matrix "),
        format!("matrix 100,100={RED} 199,10={RED} 201,10={BLUE} 300,50={BLUE} 300,150={GRAY}")
    );
    // For print, scaled by 0.5 and moved 10 pixels: the green square at
    // x 60..110, y 75..125.
    assert_eq!(
        find("print "),
        format!("print 85,100={GREEN} 5,100={GRAY} 30,100={GRAY} 85,60={GRAY}")
    );
    // As Android's PdfRenderer at the pinned tag.
    assert_eq!(find("page 2 "), "page 2 IllegalArgumentException");
    assert_eq!(find("after close "), "after close IllegalStateException");
    assert_eq!(find("junk "), "junk IOException");

    // A PDF the app wrote with PdfDocument: three pages.
    assert_eq!(
        find("written "),
        format!(
            "written 200x100:50,50={RED} 150,50={GRAY} 200x100:50,50={GREEN} 150,50={GRAY} \
             200x100:50,50={BLUE} 150,50={GRAY}"
        )
    );

    // Printing (ADR 0242): the dialog first, then the document for the
    // paper chosen there; pages 1 and 3 were chosen.
    let p = printer.0.lock().unwrap();
    assert_eq!(
        p.asked
            .iter()
            .map(|r| (r.title.as_str(), r.width, r.height, r.mono))
            .collect::<Vec<_>>(),
        ["printed", "closed", "broken", "missing", "silent"].map(|t| (t, 11_690, 8270, false)),
    );
    assert_eq!(
        find("printed c"),
        "printed completed=true canceled=false failed=false jobs=1"
    );
    let layout = "layout ISO_A4 true 50 200 2";
    assert_eq!(
        find("printed asked"),
        format!("printed asked start {layout} write 0-0 2-2 finish")
    );
    assert_eq!(find("printed activity"), "printed activity paused resumed");
    // Blue, green, red: the left half painted, the right one paper.
    assert_eq!(p.pages.len(), 2);
    for (page, color) in p.pages.iter().zip([[0, 0, 255], [255, 0, 0]]) {
        for (x, y, want) in [
            (100, 300, color),
            (5, 5, color),
            (5, H - 5, color),
            (W / 2 - 5, 300, color),
            (W / 2 + 5, 300, [255; 3]),
            (W - 5, H - 5, [255; 3]),
        ] {
            let i = ((y * W + x) * 4) as usize;
            assert_eq!(page[i..i + 3], want, "at {x},{y}");
        }
    }
    // The user closed the dialog: nothing is laid out.
    assert_eq!(
        find("closed c"),
        "closed completed=false canceled=true failed=false jobs=2"
    );
    assert_eq!(find("closed asked"), "closed asked start finish");
    assert_eq!(find("closed activity"), "closed activity paused resumed");
    // The app cannot lay its document out: nothing reaches the printer.
    assert_eq!(
        find("broken c"),
        "broken completed=false canceled=false failed=true jobs=3"
    );
    assert_eq!(
        find("broken asked"),
        format!("broken asked start {layout} finish")
    );
    // It writes one of the two pages chosen: not the document asked for.
    assert_eq!(
        find("missing c"),
        "missing completed=false canceled=false failed=true jobs=4"
    );
    // It never answers: its activity goes on without the document.
    assert_eq!(
        find("silent c"),
        "silent completed=false canceled=false failed=false jobs=5"
    );
    assert_eq!(
        find("silent asked"),
        format!("silent asked start {layout} write 0-0 2-2")
    );
    assert_eq!(find("silent activity"), "silent activity paused resumed");
    assert_eq!(p.ended, [true, false, false]);
    drop(p);

    supervisor.shutdown();
    drop(_inputd);
    drop(sm);
}
