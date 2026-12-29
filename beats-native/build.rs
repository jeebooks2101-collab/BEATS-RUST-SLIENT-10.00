fn main() {
    slint_build::compile("ui/main.slint").expect("Failed to compile Slint UI");

    println!("cargo:rerun-if-changed=assets/icons/beats.ico");
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows")
        && std::path::Path::new("assets/icons/beats.ico").is_file()
    {
        let mut res = winresource::WindowsResource::new();
        res.set_icon("assets/icons/beats.ico");
        res.compile().expect("Failed to embed Windows exe icon");
    }
}
