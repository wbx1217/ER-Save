fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-changed=assets/app.ico");
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
        let manifest = std::env::var("CARGO_MANIFEST_DIR").expect("manifest dir");
        // Avoid `canonicalize()` here: it prepends `\\?\`, which breaks Windows `rc.exe`
        // and silently drops the icon resource from `main_res.res`.
        let icon = std::path::Path::new(&manifest).join("assets").join("app.ico");
        let mut res = winresource::WindowsResource::new();
        res.set_icon(icon.to_string_lossy().as_ref());
        res.set("ProductName", "法环存档管理");
        res.set("FileDescription", "ER-Save 法环存档管理");
        res.set("CompanyName", "ER-Save");
        res.set("LegalCopyright", "ER-Save");
        if let Err(err) = res.compile() {
            println!("cargo:warning=icon resource compilation failed: {err}");
        }
    }
}
