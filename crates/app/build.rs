fn main() {
    slint_build::compile("ui/main.slint").expect("the UI should compile");
    if std::env::var_os("CARGO_CFG_WINDOWS").is_some() {
        println!("cargo::rerun-if-changed=icon.ico");
        let mut details = winresource::WindowsResource::new();
        details
            .set_icon("icon.ico")
            .set("ProductName", "WhatsRust")
            .set("FileDescription", "WhatsRust")
            .set("LegalCopyright", "MIT License");
        details.compile().expect("the app icon should compile");
    }
}
