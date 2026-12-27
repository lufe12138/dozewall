use std::env;
use std::path::PathBuf;

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-changed=dozewalld.exe.manifest");
    println!("cargo:rerun-if-changed=../dozewall-ui/assets/dozewall.ico");

    let target_os = env::var("CARGO_CFG_TARGET_OS").unwrap_or_default();
    let target_env = env::var("CARGO_CFG_TARGET_ENV").unwrap_or_default();

    if target_os == "windows" && target_env == "msvc" {
        let manifest_dir = env::var("CARGO_MANIFEST_DIR").expect("CARGO_MANIFEST_DIR missing");
        let manifest_path = PathBuf::from(manifest_dir).join("dozewalld.exe.manifest");

        println!("cargo:rustc-link-arg-bins=/MANIFEST:EMBED");
        println!(
            "cargo:rustc-link-arg-bins=/MANIFESTINPUT:{}",
            manifest_path.display()
        );
    }

    #[cfg(windows)]
    if target_os == "windows" {
        let mut res = winresource::WindowsResource::new();
        res.set_icon_with_id("../dozewall-ui/assets/dozewall.ico", "1");
        res.set("FileDescription", "DozeWall 轻量壁纸后台守护");
        res.set("ProductName", "DozeWall");
        res.compile().expect("嵌入 dozewalld Windows 图标资源失败");
    }
}
