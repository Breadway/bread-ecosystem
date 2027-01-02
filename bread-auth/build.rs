fn main() {
    let ui = std::env::var("DEP_BREAD_UI_UI_PATH").expect("bread-ui build metadata");
    let config = slint_build::CompilerConfiguration::new()
        .with_style("fluent".into())
        .with_library_paths([("bread-ui".into(), ui.into())].into_iter().collect());
    slint_build::compile_with_config("ui/app.slint", config).expect("the window's design");
}
