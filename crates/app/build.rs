fn main() {
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
        println!("cargo:rerun-if-changed=app.rc");
        println!("cargo:rerun-if-changed=app.ico");
        println!("cargo:rerun-if-changed=app.manifest");
        println!("cargo:rerun-if-changed=../../assets/fonts/Inter-OFL.txt");
        println!("cargo:rerun-if-changed=../../assets/fonts/JetBrainsMono-OFL.txt");
        let version = concat!(
            "SSH_DASH_VERSION=",
            env!("CARGO_PKG_VERSION_MAJOR"),
            ",",
            env!("CARGO_PKG_VERSION_MINOR"),
            ",",
            env!("CARGO_PKG_VERSION_PATCH"),
            ",0",
        );
        let version_string = concat!(
            "SSH_DASH_VERSION_STRING=\"",
            env!("CARGO_PKG_VERSION"),
            "\""
        );
        embed_resource::compile("app.rc", [version, version_string])
            .manifest_required()
            .expect("impossibile incorporare le risorse Windows");
    }
}
