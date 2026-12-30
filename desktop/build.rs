fn main() -> std::io::Result<()> {
    println!("cargo:rerun-if-changed=PrintDock.ico");
    winresource::WindowsResource::new()
        .set_icon_with_id("PrintDock.ico", "1")
        .set("ProductName", "PrintDock")
        .set("FileDescription", "PrintDock 打印管理")
        .compile()
}
