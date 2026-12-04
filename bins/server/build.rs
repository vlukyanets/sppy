//! Puts the icon and the version information into `sppy-server.exe`, so Explorer and
//! shortcuts show them.

fn main() {
    println!("cargo::rerun-if-changed=../../assets/sppy-server.ico");
    #[cfg(windows)]
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
        let mut res = winresource::WindowsResource::new();
        // The project's name, not the crate's: code signing checks it (SignPath), and
        // Windows shows the description as the program's name.
        res.set("ProductName", "sppy");
        res.set("FileDescription", "sppy server");
        res.set("OriginalFilename", "sppy-server.exe");
        res.set_icon("../../assets/sppy-server.ico");
        if let Err(e) = res.compile() {
            panic!("could not put the icon and version information into sppy-server.exe: {e}");
        }
    }
}
