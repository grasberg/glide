fn main() {
    #[cfg(windows)]
    {
        let mut res = winresource::WindowsResource::new();
        res.set_icon("../../assets/icon.ico");
        res.set("ProductName", "Glide");
        res.set("CompanyName", "Neonex AB");
        res.set("FileDescription", "Glide — Pure-Rust Desktop Assistant");
        res.set("LegalCopyright", "Copyright © Neonex AB");
        res.compile().expect("failed to compile Windows resource icon/metadata");
    }
}
