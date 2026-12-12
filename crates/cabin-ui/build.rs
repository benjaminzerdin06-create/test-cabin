//! Embeds the app icon in test-cabin.exe so Explorer, shortcuts and the
//! taskbar show it. The window icon itself is set at runtime in main.rs.

fn main() {
    println!("cargo:rerun-if-changed=assets/icon.ico");
    #[cfg(windows)]
    {
        let mut res = winresource::WindowsResource::new();
        res.set_icon("assets/icon.ico");
        if let Err(e) = res.compile() {
            // A missing Windows SDK resource compiler should not break the build;
            // the app still gets its window icon from main.rs.
            println!("cargo:warning=could not embed the .exe icon: {e}");
        }
    }
}
