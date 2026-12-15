//! Windows: the app's icon goes in its .exe, for the taskbar, the tray and
//! the file's own icon. GPUI and the tray look for it as resource 1.

fn main() {
    println!("cargo:rerun-if-changed=../../packaging/icon/fastwarden.ico");
    #[cfg(windows)]
    if std::env::var_os("CARGO_CFG_WINDOWS").is_some() {
        winresource::WindowsResource::new()
            .set_icon("../../packaging/icon/fastwarden.ico")
            .compile()
            .expect("the app's icon");
    }
}
