fn main() {
    println!("cargo:rerun-if-changed=assets/stressr.ico");
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
        let mut res = winresource::WindowsResource::new();
        res.set_icon("assets/stressr.ico");
        res.set("ProductName", "stressr");
        res.set("FileDescription", "stressr load testing");
        res.set("LegalCopyright", "Apache-2.0 licensed");
        res.set("OriginalFilename", "stressr-ui.exe");
        if let Err(e) = res.compile() {
            // A missing resource compiler should not stop the app from building.
            println!("cargo:warning=could not embed the Windows icon: {e}");
        }
    }
}
