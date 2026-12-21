fn main() {
    #[cfg(target_os = "macos")]
    {
        let manifest_dir = std::path::PathBuf::from(std::env::var("CARGO_MANIFEST_DIR").unwrap());
        let objc_dir = manifest_dir.join("../../macos");
        let bridge_m = objc_dir.join("DriftframeMac.m");
        let bridge_h = objc_dir.join("DriftframeMac.h");

        println!("cargo:rerun-if-changed={}", bridge_m.display());
        println!("cargo:rerun-if-changed={}", bridge_h.display());

        cc::Build::new()
            .file(&bridge_m)
            .include(&objc_dir)
            .flag("-fobjc-arc")
            .flag("-O2")
            .flag("-mmacosx-version-min=13.0")
            .compile("driftframe_mac_bridge");

        for fw in [
            "AppKit",
            "Foundation",
            "AVFoundation",
            "CoreGraphics",
            "CoreMedia",
            "CoreVideo",
            "QuartzCore",
            "ServiceManagement",
            "UniformTypeIdentifiers",
        ] {
            println!("cargo:rustc-link-lib=framework={fw}");
        }
    }
}
