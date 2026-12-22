// Prevents additional console window on Windows in release, DO NOT REMOVE!!
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

fn main() {
    // The uninstaller's call (installer/hooks.nsh). Only on its own, so
    // nothing in an attune:// link can ask for it.
    let args: Vec<_> = std::env::args_os().skip(1).collect();
    if args == ["--remove-data"] {
        let left = attune_core::cleanup::remove_data();
        std::process::exit(i32::from(!left.is_empty()));
    }
    attune_lib::run()
}
