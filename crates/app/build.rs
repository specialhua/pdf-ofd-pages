fn main() {
    let config = slint_build::CompilerConfiguration::new().with_style("fluent".into());
    slint_build::compile_with_config("ui/main.slint", config).expect("编译界面失败");

    #[cfg(target_os = "windows")]
    {
        println!("cargo:rerun-if-changed=../../icons/pdf-ofd-pages.ico");
        let mut res = winresource::WindowsResource::new();
        res.set_icon("../../icons/pdf-ofd-pages.ico")
            .set("ProductName", "PDF 与 OFD 页面整理")
            .set("FileDescription", "PDF 与 OFD 页面预览与提取工具")
            .set("OriginalFilename", "pdf-ofd-pages.exe");
        res.compile().expect("嵌入 Windows 资源失败");
    }
}
