//! Embeds Hitch's icon and file details in the Windows helper, so the UAC prompt shows
//! the brand icon instead of a blank program.

fn main() {
    println!("cargo:rerun-if-changed=../../assets/brand/icon/hitch.ico");
    #[cfg(windows)]
    {
        let mut res = winresource::WindowsResource::new();
        res.set_icon("../../assets/brand/icon/hitch.ico")
            .set("FileDescription", "Hitch drive helper")
            .set("ProductName", "Hitch")
            .set("CompanyName", "The Hitch Authors")
            .set("LegalCopyright", "Copyright The Hitch Authors. Apache-2.0.");
        res.compile().expect("embedding the Windows icon");
    }
}
