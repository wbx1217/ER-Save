fn main() {
    println!("cargo:rerun-if-changed=assets/app.ico");
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
        let manifest = std::env::var("CARGO_MANIFEST_DIR").expect("manifest dir");
        let icon = std::path::Path::new(&manifest).join("assets/app.ico");
        let icon = icon.canonicalize().unwrap_or(icon);
        let mut res = winresource::WindowsResource::new();
        res.set_icon(icon.to_string_lossy().as_ref());
        res.set("ProductName", "法环存档助手");
        res.set("FileDescription", "GraceVault 法环存档助手");
        res.set("CompanyName", "GraceVault");
        res.set("LegalCopyright", "GraceVault");
        if let Err(err) = res.compile() {
            println!("cargo:warning=icon resource compilation failed: {err}");
        }
    }
}
