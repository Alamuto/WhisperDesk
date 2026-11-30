#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

pub mod cli;
pub mod config;
pub mod app_core;
pub mod gpu_pack;
pub mod gui;
pub mod logging;
pub mod paths;
pub mod pipeline;
pub mod runtime;
pub mod utils;

fn arg_value(argv: &[String], name: &str) -> Option<String> {
    argv.iter().position(|a| a == name).and_then(|i| argv.get(i + 1).cloned())
}

fn main() {
    let argv: Vec<String> = std::env::args().collect();
    if let Some(job) = arg_value(&argv, "--worker") {
        std::process::exit(pipeline::worker::main_worker(&job));
    }
    if argv.iter().any(|a| a == "--transcribe") {
        std::process::exit(cli::main(&argv[1..]));
    }
    if let Some(job) = arg_value(&argv, "--live") {
        std::process::exit(pipeline::live_worker::main_live(&job));
    }
    logging::init_app();
    logging::install_panic_hook();
    let file_arg = argv
        .iter()
        .skip(1)
        .find(|a| !a.starts_with("--") && std::path::Path::new(a).is_file())
        .map(|a| std::path::absolute(a).map(|p| p.to_string_lossy().into_owned()).unwrap_or_else(|_| a.clone()))
        .unwrap_or_default();
    use app_core::single_instance as si;
    if si::forward(&file_arg) {
        return;
    }
    if let Some(rx) = si::listen() {
        let _ = si::EXTERNAL.set(rx);
    }
    if !file_arg.is_empty() {
        let _ = si::INITIAL_FILE.set(file_arg);
    }
    utils::i18n::init_i18n();
    gui::run();
}
