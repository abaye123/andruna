//! The Wi-Fi wire's golden messages (`tests/golden/v1-wifi.txt`, one
//! `name hex` line each). The system server's Java codec (`WifiWire.java`)
//! is tested against the same file (`python java/services/build.py
//! --test`). `ANDRUNA_BLESS=1 cargo test -p andruna-wifi --test golden`
//! rewrites it after an intended change.

const PATH: &str = "tests/golden/v1-wifi.txt";

#[test]
fn golden_messages() {
    let text: String = andruna_wifi::wire::golden()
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
