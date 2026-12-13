// Embeds the icon and version info into the Windows .exe.

#[allow(dead_code)]
mod icon {
    include!("src/icon.rs");
}

fn main() {
    println!("cargo:rerun-if-changed=src/icon.rs");
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return;
    }
    let out = std::path::PathBuf::from(std::env::var("OUT_DIR").unwrap());
    let ico = out.join("graball.ico");
    std::fs::write(&ico, icon::ico_bytes()).unwrap();

    let mut res = winresource::WindowsResource::new();
    if std::env::var("HOST").map(|h| !h.contains("windows")).unwrap_or(false) {
        // cross-compiling from Linux with mingw-w64
        res.set_toolkit_path("/usr/bin");
        res.set_windres_path("x86_64-w64-mingw32-windres");
        res.set_ar_path("x86_64-w64-mingw32-ar");
    }
    res.set_icon(ico.to_str().unwrap());
    res.set("FileDescription", "GrabAll Downloader");
    res.set("ProductName", "GrabAll");
    res.set("OriginalFilename", "graball.exe");
    res.compile().expect("windows resources");
}
