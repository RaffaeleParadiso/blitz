//! Windows: gives blitz.exe its icon and the name and version shown in the
//! file's properties and in Task Manager. Does nothing on other systems.

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-changed=packaging/windows/blitz.ico");

    #[cfg(windows)]
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
        let mut resource = winresource::WindowsResource::new();
        resource.set_icon("packaging/windows/blitz.ico");
        resource.set("ProductName", "Blitz");
        resource.set("FileDescription", "Blitz");
        // The icon is cosmetic: without the resource compiler the program still builds.
        if let Err(error) = resource.compile() {
            println!("cargo:warning=blitz.exe was built without its icon: {error}");
        }
    }
}
