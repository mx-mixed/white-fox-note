fn main() {
    assert!(
        std::env::var("TARGET")
            .unwrap()
            .starts_with("x86_64-pc-windows-"),
        "White Fox Note requires a Windows x64 target"
    );
    println!("cargo:rerun-if-changed=assets/white-fox-note.ico");
    winresource::WindowsResource::new()
        .set_icon("assets/white-fox-note.ico")
        .set("ProductName", "白狐标签")
        .set("FileDescription", "白狐标签")
        .compile()
        .expect("failed to embed the application icon");
    slint_build::compile_with_config(
        "ui/main.slint",
        slint_build::CompilerConfiguration::new().with_style("fluent-light".into()),
    )
    .unwrap();
}
