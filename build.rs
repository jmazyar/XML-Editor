fn main() {
    println!("cargo:rerun-if-changed=assets/app_icon.ico");
    println!("cargo:rerun-if-changed=assets/app.manifest");
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return;
    }
    // Give the Windows executable its icon, version details and manifest.
    let mut resource = winresource::WindowsResource::new();
    resource
        .set_icon("assets/app_icon.ico")
        .set_manifest_file("assets/app.manifest")
        .set("ProductName", "XML Editor")
        .set("FileDescription", "XML Editor")
        .set("OriginalFilename", "xml-editor.exe");
    if let Err(error) = resource.compile() {
        // Checking for Windows on another system still works without them.
        if cfg!(windows) {
            panic!("could not embed Windows resources: {error}");
        }
        println!("cargo:warning=Windows resources were not embedded: {error}");
    }
}
