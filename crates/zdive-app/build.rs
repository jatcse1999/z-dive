use std::path::PathBuf;

fn main() {
    println!("cargo:rerun-if-env-changed=ZDIVE_UPDATE_REPO");
    let source = "../../assets/logo.png";
    println!("cargo:rerun-if-changed={source}");
    let out = PathBuf::from(std::env::var_os("OUT_DIR").unwrap());
    let logo = image::open(source).unwrap().thumbnail(256, 256).into_rgba8();
    std::fs::write(out.join("logo.rgba"), logo.as_raw()).unwrap();
    let ico = out.join("zdive.ico");
    logo.save(&ico).unwrap();
    winresource::WindowsResource::new()
        .set_icon(ico.to_str().unwrap())
        .set("ProductName", "Zdive")
        .set("FileDescription", "Zdive")
        .compile().unwrap();
}
