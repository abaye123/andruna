//! The documents service (ADR 0074) with sysd's real dialog queue: a
//! thread here takes the picker as the manager does (`WaitDialog`) and
//! answers it with paths in a temporary folder; the grants, URIs, opens,
//! tree listings and persistence are the production code.

use std::fs;
use std::io::{Read, Seek, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

use andruna_ipc::broker::{MIME_DIR, PickAction, doc_flags};
use andruna_ipc::{DialogBody, PickerMode, choice};
use andruna_pkg::testkit::disk::HeldFile;
use andruna_sysd::dialogs::Dialogs;
use andruna_sysd::documents::{DocError, Documents};
use andruna_sysd::file_writer::writer;

const APP: &str = "com.example.notes";
const OTHER: &str = "com.example.other";
const MANAGER: u32 = 4242;

fn temp(name: &str) -> PathBuf {
    let p = std::env::temp_dir().join(format!("andruna-docs-{}-{name}", std::process::id()));
    let _ = fs::remove_dir_all(&p);
    fs::create_dir_all(&p).unwrap();
    p
}

fn service(root: &Path) -> (Arc<Dialogs>, Documents) {
    let d = Arc::new(Dialogs::new(Box::new(|_| true)));
    let docs = Documents::new(root.join("state"), d.clone());
    (d, docs)
}

/// Waits until the grants are in their file.
fn written() {
    assert!(writer().flush_files(Duration::from_secs(60)).is_empty());
}

/// Acts as the manager: takes the next dialog, checks it is a picker of
/// `mode` and answers with `paths` (none: dismissed).
fn answer(d: &Arc<Dialogs>, mode: PickerMode, paths: Vec<PathBuf>) -> thread::JoinHandle<()> {
    let d = d.clone();
    thread::spawn(move || {
        let c = d
            .wait(MANAGER, Duration::from_secs(10))
            .1
            .expect("a picker");
        let DialogBody::FilePicker(p) = &c.body else {
            panic!("{:?}", c.body)
        };
        assert_eq!(p.mode, mode);
        d.shown(MANAGER, c.id).unwrap();
        if paths.is_empty() {
            d.finish(MANAGER, c.id, choice::DISMISSED).unwrap();
        } else {
            let paths = paths.iter().map(|p| p.display().to_string()).collect();
            d.finish_picked(MANAGER, c.id, paths).unwrap();
        }
    })
}

fn read(docs: &Documents, pkg: &str, uri: &str) -> Result<String, DocError> {
    let (mut f, _) = docs.open(pkg, uri, "r")?;
    let mut s = String::new();
    f.read_to_string(&mut s).unwrap();
    Ok(s)
}

#[test]
fn an_opened_document_is_granted_to_the_app_only() {
    let root = temp("open");
    let file = root.join("\u{5e1}\u{5d9}\u{5db}\u{5d5}\u{5dd}.txt");
    fs::write(&file, "\u{5e9}\u{5dc}\u{5d5}\u{5dd}").unwrap();
    let (d, docs) = service(&root);
    let picker = docs.picker_for(APP, PickAction::Open, &["text/plain".into()], false, "", "");
    assert_eq!(picker.patterns.first().map(String::as_str), Some("*.txt"));
    let m = answer(&d, PickerMode::Open, vec![file.clone()]);
    let (got, shown_us) = docs.pick(APP, picker, true).unwrap();
    m.join().unwrap();
    assert!(shown_us > 0);
    assert_eq!(got.len(), 1);
    let doc = &got[0];
    assert!(
        doc.uri
            .starts_with("content://org.andruna.documents/document/"),
        "{}",
        doc.uri
    );
    // The URI names a token, never the Windows path.
    assert!(!doc.uri.contains("txt") && !doc.uri.contains("andruna-docs"));
    assert_eq!(doc.display_name, "\u{5e1}\u{5d9}\u{5db}\u{5d5}\u{5dd}.txt");
    assert_eq!(doc.mime_type, "text/plain");
    assert_eq!(doc.size, 8);
    assert_ne!(doc.flags & doc_flags::SUPPORTS_WRITE, 0);

    assert_eq!(
        read(&docs, APP, &doc.uri).unwrap(),
        "\u{5e9}\u{5dc}\u{5d5}\u{5dd}"
    );
    assert!(matches!(
        read(&docs, OTHER, &doc.uri),
        Err(DocError::Denied)
    ));
    assert_eq!(docs.query(APP, &doc.uri).unwrap(), *doc);

    // Write with truncation, then append.
    {
        let (mut f, size) = docs.open(APP, &doc.uri, "wt").unwrap();
        assert_eq!(size, 0);
        f.write_all(b"one").unwrap();
    }
    {
        let (mut f, _) = docs.open(APP, &doc.uri, "wa").unwrap();
        f.write_all(b" two").unwrap();
    }
    assert_eq!(fs::read_to_string(&file).unwrap(), "one two");
    {
        let (mut f, size) = docs.open(APP, &doc.uri, "rw").unwrap();
        assert_eq!(size, 7);
        f.seek(std::io::SeekFrom::Start(4)).unwrap();
        f.write_all(b"TWO").unwrap();
    }
    assert_eq!(fs::read_to_string(&file).unwrap(), "one TWO");
    assert!(matches!(
        docs.open(APP, &doc.uri, "x"),
        Err(DocError::Invalid(_))
    ));
    // A single document has no children and cannot be deleted.
    assert!(matches!(
        docs.children(APP, &doc.uri),
        Err(DocError::Unsupported(_))
    ));
    assert!(matches!(
        docs.delete(APP, &doc.uri),
        Err(DocError::Unsupported(_))
    ));
    // The file is still in use elsewhere while the app holds it open.
    let (_held, _) = docs.open(APP, &doc.uri, "r").unwrap();
    fs::write(&file, "changed").unwrap();
}

#[test]
fn persisted_grants_survive_and_go_with_the_package() {
    let root = temp("persist");
    let file = root.join("a.pdf");
    fs::write(&file, b"%PDF").unwrap();
    let (d, docs) = service(&root);
    let picker = docs.picker_for(APP, PickAction::Open, &[], false, "", "");
    let m = answer(&d, PickerMode::Open, vec![file.clone()]);
    let uri = docs.pick(APP, picker, true).unwrap().0.remove(0).uri;
    m.join().unwrap();
    assert!(docs.persisted(APP).is_empty());
    // Only the holder may persist it.
    assert!(matches!(
        docs.persist(OTHER, &uri, true),
        Err(DocError::Denied)
    ));
    docs.persist(APP, &uri, true).unwrap();
    let p = docs.persisted(APP);
    assert_eq!(p.len(), 1);
    assert_eq!(p[0].uri, uri);
    assert!(p[0].read && p[0].write && p[0].persisted_ms > 0);

    // A new sysd keeps the persisted grant, and only it.
    written();
    let (_, again) = service(&root);
    assert_eq!(again.persisted(APP), p);
    assert_eq!(read(&again, APP, &uri).unwrap(), "%PDF");
    let file = root.join("state").join("grants.tsv");
    let state = fs::read_to_string(&file).unwrap();
    assert!(state.contains(APP));

    again.persist(APP, &uri, false).unwrap();
    assert!(again.persisted(APP).is_empty());
    again.persist(APP, &uri, true).unwrap();
    again.forget_package(APP);
    assert!(matches!(read(&again, APP, &uri), Err(DocError::Denied)));
    written();
    let (_, third) = service(&root);
    assert!(third.persisted(APP).is_empty());

    // While the disk does not answer, apps persist, release and read grants.
    let held = HeldFile::hold(&file).unwrap();
    docs.persist(APP, &uri, false).unwrap();
    assert!(held.wait_asked(Duration::from_secs(60)));
    let t = Instant::now();
    docs.persist(APP, &uri, true).unwrap();
    assert_eq!(docs.persisted(APP).len(), 1);
    assert_eq!(read(&docs, APP, &uri).unwrap(), "%PDF");
    assert!(t.elapsed() < Duration::from_secs(5));
    // The last change outlives an end of sysd before the disk answers.
    assert!(writer().flush(Duration::from_secs(60)).is_empty());
    let (_, next) = service(&root);
    assert_eq!(next.persisted(APP), docs.persisted(APP));
    drop(held);
    // The last change is the one that is kept.
    written();
    let (_, fourth) = service(&root);
    assert_eq!(fourth.persisted(APP), docs.persisted(APP));
}

#[test]
fn a_tree_grant_reaches_its_folder_and_nothing_outside() {
    let root = temp("tree");
    let tree = root.join("\u{5e4}\u{5e8}\u{5d5}\u{5d9}\u{5e7}\u{5d8}");
    let outside = root.join("outside");
    fs::create_dir_all(tree.join("sub")).unwrap();
    fs::create_dir_all(&outside).unwrap();
    fs::write(tree.join("b.txt"), "b").unwrap();
    fs::write(tree.join("sub").join("c.png"), [0x89, b'P']).unwrap();
    fs::write(outside.join("secret.txt"), "secret").unwrap();
    // A junction inside the tree that points outside it.
    let st = std::process::Command::new("cmd")
        .args(["/c", "mklink", "/J"])
        .arg(tree.join("link"))
        .arg(&outside)
        .output()
        .unwrap();
    assert!(st.status.success(), "{st:?}");

    let (d, docs) = service(&root);
    let picker = docs.picker_for(APP, PickAction::OpenTree, &[], false, "", "");
    assert!(picker.patterns.is_empty());
    let m = answer(&d, PickerMode::OpenTree, vec![tree.clone()]);
    let got = docs.pick(APP, picker, true).unwrap().0;
    m.join().unwrap();
    let tree_uri = &got[0].uri;
    assert!(
        tree_uri.starts_with("content://org.andruna.documents/tree/"),
        "{tree_uri}"
    );
    assert_eq!(got[0].mime_type, MIME_DIR);
    let token = tree_uri.rsplit('/').next().unwrap().to_string();

    // DocumentsContract.buildDocumentUriUsingTree(tree, getTreeDocumentId(tree)).
    let root_doc = format!("{tree_uri}/document/{token}");
    let info = docs.query(APP, &root_doc).unwrap();
    assert_eq!(info.document_id, token);
    assert_ne!(info.flags & doc_flags::DIR_SUPPORTS_CREATE, 0);
    assert_eq!(info.flags & doc_flags::SUPPORTS_DELETE, 0);

    let kids = docs.children(APP, &root_doc).unwrap();
    let names: Vec<&str> = kids.iter().map(|k| k.display_name.as_str()).collect();
    assert_eq!(names, ["b.txt", "link", "sub"]);
    let b = &kids[0];
    assert_eq!(b.document_id, format!("{token}/b.txt"));
    assert!(b.uri.ends_with(&format!("{token}%2Fb.txt")), "{}", b.uri);
    assert_eq!(read(&docs, APP, &b.uri).unwrap(), "b");
    assert!(matches!(read(&docs, OTHER, &b.uri), Err(DocError::Denied)));
    let sub = docs.children(APP, &kids[2].uri).unwrap();
    assert_eq!(sub[0].mime_type, "image/png");
    assert_eq!(sub[0].document_id, format!("{token}/sub/c.png"));

    // The junction leads outside: listing it and opening through it fail.
    let through = format!("{tree_uri}/document/{token}%2Flink%2Fsecret.txt");
    assert!(matches!(read(&docs, APP, &through), Err(DocError::Denied)));
    assert!(matches!(
        docs.children(APP, &kids[1].uri),
        Err(DocError::Denied)
    ));
    // Names that climb out are not document ids.
    let up = format!("{tree_uri}/document/{token}%2F..%2Foutside%2Fsecret.txt");
    assert!(matches!(read(&docs, APP, &up), Err(DocError::Invalid(_))));

    // Create with a name that exists: Android's " (1)".
    let made = docs.create(APP, &root_doc, "text/plain", "b").unwrap();
    assert_eq!(made.display_name, "b (1).txt");
    assert!(tree.join("b (1).txt").is_file());
    let dir = docs.create(APP, &root_doc, MIME_DIR, "new folder").unwrap();
    assert_eq!(dir.mime_type, MIME_DIR);
    assert!(matches!(
        docs.create(APP, &root_doc, "text/plain", "x:y"),
        Err(DocError::Invalid(_))
    ));
    docs.delete(APP, &made.uri).unwrap();
    assert!(!tree.join("b (1).txt").exists());
    docs.delete(APP, &dir.uri).unwrap();
    assert!(matches!(
        docs.delete(APP, &root_doc),
        Err(DocError::Unsupported(_))
    ));
    // The tree's own document is persisted through the tree URI.
    docs.persist(APP, tree_uri, true).unwrap();
    assert!(matches!(
        docs.persist(APP, &b.uri, true),
        Err(DocError::Denied)
    ));
    assert_eq!(docs.persisted(APP)[0].uri, *tree_uri);
    let _ = fs::remove_dir(tree.join("link"));
}

#[test]
fn a_created_document_is_made_and_filters_hold() {
    let root = temp("create");
    let (d, docs) = service(&root);
    let picker = docs.picker_for(
        APP,
        PickAction::Create,
        &["application/pdf".into()],
        false,
        "\u{5d3}\u{5d5}\u{5d7}",
        "",
    );
    assert_eq!(picker.suggested_name, "\u{5d3}\u{5d5}\u{5d7}.pdf");
    assert_eq!(picker.patterns, ["*.pdf"]);
    assert!(!picker.multiple);
    let target = root.join("\u{5d3}\u{5d5}\u{5d7}.pdf");
    let m = answer(&d, PickerMode::Create, vec![target.clone()]);
    let got = docs.pick(APP, picker, true).unwrap().0;
    m.join().unwrap();
    assert!(target.is_file());
    assert_eq!(got[0].size, 0);
    {
        let (mut f, _) = docs.open(APP, &got[0].uri, "w").unwrap();
        f.write_all(b"%PDF-1.7").unwrap();
    }
    assert_eq!(fs::read(&target).unwrap(), b"%PDF-1.7");

    // An image picker: a text file the user typed in is left out.
    let png = root.join("p.png");
    let txt = root.join("t.txt");
    fs::write(&png, [1]).unwrap();
    fs::write(&txt, [2]).unwrap();
    let picker = docs.picker_for(APP, PickAction::Open, &["image/*".into()], true, "", "");
    assert!(picker.multiple);
    let m = answer(&d, PickerMode::Open, vec![png.clone(), txt.clone()]);
    let got = docs.pick(APP, picker, true).unwrap().0;
    m.join().unwrap();
    assert_eq!(got.len(), 1);
    assert_eq!(got[0].display_name, "p.png");

    // The photo picker: the picture can be read, not changed.
    let picker = docs.picker_for(
        APP,
        PickAction::Media,
        &["image/*".into(), "video/*".into()],
        true,
        "",
        "",
    );
    assert_eq!(picker.mode, PickerMode::Open);
    assert!(picker.multiple);
    let m = answer(&d, PickerMode::Open, vec![png.clone(), txt.clone()]);
    let seen = docs.pick(APP, picker, false).unwrap().0;
    m.join().unwrap();
    assert_eq!(seen.len(), 1);
    assert_eq!(seen[0].flags & doc_flags::SUPPORTS_WRITE, 0);
    assert!(docs.open(APP, &seen[0].uri, "r").is_ok());
    for mode in ["w", "rw", "wt"] {
        assert!(docs.open(APP, &seen[0].uri, mode).is_err(), "{mode}");
    }
    assert_eq!(fs::read(&png).unwrap(), [1]);

    // Dismissed: nothing granted.
    let picker = docs.picker_for(APP, PickAction::Open, &[], false, "", "");
    let m = answer(&d, PickerMode::Open, vec![]);
    assert!(docs.pick(APP, picker, true).unwrap().0.is_empty());
    m.join().unwrap();

    // The folder of an initial URI the app holds is where the next
    // picker starts; someone else's URI is ignored.
    let picker = docs.picker_for(APP, PickAction::Open, &[], false, "", &got[0].uri);
    assert_eq!(Path::new(&picker.initial_dir), root.as_path());
    let picker = docs.picker_for(
        OTHER,
        PickAction::Open,
        &["image/png".into()],
        false,
        "",
        &got[0].uri,
    );
    assert_ne!(Path::new(&picker.initial_dir), root.as_path());
}
