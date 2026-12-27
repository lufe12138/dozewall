fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-changed=assets/dozewall.ico");

    #[cfg(windows)]
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
        let mut res = winresource::WindowsResource::new();
        res.set_icon_with_id("assets/dozewall.ico", "1");
        res.set("FileDescription", "DozeWall 壁纸管理中心");
        res.set("ProductName", "DozeWall");
        res.compile().expect("嵌入 dozewall-ui Windows 图标资源失败");
    }
}
