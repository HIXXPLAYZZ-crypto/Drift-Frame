use std::path::PathBuf;

fn main() {
    let manifest_dir = PathBuf::from(std::env::var("CARGO_MANIFEST_DIR").unwrap());
    let ff_dir = manifest_dir.join("third_party").join("ffmpeg");
    let ff_inc = ff_dir.join("include");
    let ff_lib = ff_dir.join("lib");

    println!("cargo:rerun-if-changed=src/ffshim.c");
    println!("cargo:rerun-if-changed=src/ffshim.h");

    cc::Build::new()
        .file("src/ffshim.c")
        .include(&ff_inc)
        .include(manifest_dir.join("src"))
        .flag_if_supported("-O2")
        .flag_if_supported("-std=c11")
        .compile("ffshim");

    println!("cargo:rustc-link-search=native={}", ff_lib.display());
    println!("cargo:rustc-link-lib=dylib=avcodec");
    println!("cargo:rustc-link-lib=dylib=avformat");
    println!("cargo:rustc-link-lib=dylib=avutil");
    println!("cargo:rustc-link-lib=dylib=swscale");
    println!("cargo:rustc-link-lib=dylib=d3d11");
    println!("cargo:rustc-link-lib=dylib=dxgi");

    println!("cargo:rerun-if-changed=assets/Driftframe.ico");

    // Embed Driftframe icon + Windows manifest (Per-Monitor V2 DPI awareness + Win11 compatibility).
    let mut res = winresource::WindowsResource::new();
    let ico_path = manifest_dir.join("assets").join("Driftframe.ico");
    if ico_path.is_file() {
        res.set_icon(&ico_path.to_string_lossy());
    }
    res.set_manifest(
        r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<assembly xmlns="urn:schemas-microsoft-com:asm.v1" manifestVersion="1.0">
  <assemblyIdentity version="0.1.0.0" processorArchitecture="amd64" name="LiveWallpaper" type="win32"/>
  <description>Driftframe - Native GPU-accelerated live video wallpaper</description>
  <compatibility xmlns="urn:schemas-microsoft-com:compatibility.v1">
    <application>
      <supportedOS Id="{8e0f7a12-bfb3-4fe8-b9a5-48fd50a15a9a}"/>
    </application>
  </compatibility>
  <application xmlns="urn:schemas-microsoft-com:asm.v3">
    <windowsSettings>
      <dpiAware xmlns="http://schemas.microsoft.com/SMI/2005/WindowsSettings">true/pm</dpiAware>
      <dpiAwareness xmlns="http://schemas.microsoft.com/SMI/2016/WindowsSettings">PerMonitorV2</dpiAwareness>
    </windowsSettings>
  </application>
</assembly>"#,
    );
    res.compile().expect("Failed to compile Windows resources and Driftframe icon");
}
