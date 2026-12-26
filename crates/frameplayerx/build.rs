//! On Linux, lets the installed binary find the bundled FFmpeg libraries in
//! `lib/` next to it, also when started without `frameplayerx.sh`. All five
//! FFmpeg libraries are direct dependencies, so this also covers their
//! references to each other even where the linker emits RUNPATH instead of
//! RPATH. On Windows, gives the program its icon and version.

fn main() {
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("linux") {
        println!("cargo:rustc-link-arg-bins=-Wl,-rpath,$ORIGIN/lib");
        println!("cargo:rustc-link-arg-bins=-Wl,--disable-new-dtags");
    }
    #[cfg(windows)]
    windows_resources();
}

#[cfg(windows)]
fn windows_resources() {
    const ICON: &str = "../../assets/windows/frameplayerx.ico";
    println!("cargo:rerun-if-changed={ICON}");
    let mut resources = winresource::WindowsResource::new();
    resources
        .set_icon_with_id(ICON, "1")
        .set("ProductName", "FramePlayerX")
        .set("FileDescription", "FramePlayerX");
    if let Err(e) = resources.compile() {
        println!("cargo:warning=no icon: {e}");
    }
}
