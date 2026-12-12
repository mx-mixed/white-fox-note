fn main() {
    assert!(
        std::env::var("TARGET")
            .unwrap()
            .starts_with("x86_64-pc-windows-"),
        "White Fox Note requires a Windows x64 target"
    );
    slint_build::compile_with_config(
        "ui/main.slint",
        slint_build::CompilerConfiguration::new().with_style("fluent-light".into()),
    )
    .unwrap();
}
