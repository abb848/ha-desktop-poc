fn main() {
    slint_build::compile_with_config(
        "ui/popup.slint",
        slint_build::CompilerConfiguration::new().with_style("fluent".into()),
    )
    .expect("compiling the popup UI");
}
