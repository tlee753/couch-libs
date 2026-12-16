fn main() {
    // Icon and version info for the Windows exe. Nothing to do elsewhere.
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
        embed_resource::compile("assets/couch-libs.rc", embed_resource::NONE)
            .manifest_optional()
            .unwrap();
    }
    println!("cargo:rerun-if-changed=assets/couch-libs.rc");
    println!("cargo:rerun-if-changed=assets/couch-libs.ico");
    println!("cargo:rerun-if-changed=assets/couch-libs.manifest");
}
