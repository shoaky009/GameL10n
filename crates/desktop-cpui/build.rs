fn main() {
    println!("cargo:rerun-if-changed=../desktop/assets/GameL10n.ico");
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
        println!("cargo:rerun-if-changed=../desktop/assets/GameL10n.manifest");
        winresource::WindowsResource::new()
            .set_icon("../desktop/assets/GameL10n.ico")
            .set_manifest_file("../desktop/assets/GameL10n.manifest")
            .set("ProductName", "GameL10n")
            .set("FileDescription", "GameL10n")
            .compile()
            .expect("Windows application resource compilation failed");
    }
}
