//! Embeds the application icon and version info into the Windows executable.
fn main() {
    println!("cargo:rerun-if-changed=../../assets/icon/sdrmodem.ico");
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
        let mut res = winresource::WindowsResource::new();
        res.set_icon("../../assets/icon/sdrmodem.ico");
        res.set("ProductName", "sdrmodem");
        res.set("FileDescription", "sdrmodem SDR packet modem");
        if let Err(e) = res.compile() {
            // A missing resource compiler only loses the icon; don't fail the build.
            println!("cargo:warning=Windows icon not embedded: {e}");
        }
    }
}
