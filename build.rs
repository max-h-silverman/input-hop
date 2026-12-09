fn main() {
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("macos") {
        println!("cargo:rerun-if-changed=native/mac.m");
        cc::Build::new()
            .file("native/mac.m")
            .flag("-fobjc-arc")
            .compile("hop_mac");
        for framework in ["AppKit", "ApplicationServices", "Security", "Carbon"] {
            println!("cargo:rustc-link-lib=framework={framework}");
        }
    }
}
