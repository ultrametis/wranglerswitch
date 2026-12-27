// Embeds assets/icon.ico into the .exe resource section (Explorer/taskbar icon).
fn main() {
    println!("cargo:rerun-if-changed=assets/icon.ico");
    println!("cargo:rerun-if-changed=assets/icon_32.rgba");
    println!("cargo:rerun-if-changed=tools/gen_icon.js");

    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
        if std::path::Path::new("assets/icon.ico").exists() {
            let mut res = winresource::WindowsResource::new();
            res.set_icon("assets/icon.ico");
            res.compile().expect("failed to embed icon.ico (rc.exe missing?)");
        }
    }
}
