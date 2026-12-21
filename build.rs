// Puts the icon and version info into denuo.exe (only when building for Windows).
fn main() {
    println!("cargo:rerun-if-changed=assets/icon.ico");
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
        let mut res = winresource::WindowsResource::new();
        res.set_icon_with_id("assets/icon.ico", "1");
        res.set("FileDescription", "Denuo");
        res.set("ProductName", "Denuo");
        res.compile().expect("couldn't embed the icon");
    }
}
