fn main() {
    println!("cargo:rerun-if-changed=assets/icon.ico");

    #[cfg(target_os = "windows")]
    {
        let mut res = winresource::WindowsResource::new();
        // Resource ID 1 matches GPUI's LoadImageW(..., PCWSTR(1 as _), IMAGE_ICON, ...)
        // and serves as the default Explorer / taskbar / Start Menu icon.
        res.set_icon_with_id("assets/icon.ico", "1");
        res.set("ProductName", "QueryDeck");
        res.set("FileDescription", "QueryDeck — Native SQL Desktop Client");
        res.set("OriginalFilename", "QueryDeck.exe");
        res.compile().expect("failed to compile Windows icon resource");
    }
}
