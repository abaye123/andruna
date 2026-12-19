//! The NFC wire's golden messages (`tests/golden/v1-nfc.txt`, one
//! `name hex` line each). The system server's Java codec (`NfcWire.java`)
//! is tested against the same file (`python java/services/build.py
//! --test`). `ANDRUNA_BLESS=1 cargo test -p andruna-nfc --test golden`
//! rewrites it after an intended change.

const PATH: &str = "tests/golden/v1-nfc.txt";

#[test]
fn golden_messages() {
    let text: String = andruna_nfc::wire::golden()
        .into_iter()
        .map(|(n, b)| {
            let hex: String = b.iter().map(|x| format!("{x:02x}")).collect();
            format!("{n} {hex}\n")
        })
        .collect();
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join(PATH);
    if std::env::var_os("ANDRUNA_BLESS").is_some() {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, &text).unwrap();
    }
    let want = std::fs::read_to_string(&path).expect("the golden file (ANDRUNA_BLESS=1 writes it)");
    assert_eq!(want.replace("\r\n", "\n"), text);
}
