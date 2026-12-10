fn main() {
    // Windows: declare Common Controls v6 (the tray menu uses TaskDialogIndirect, which only
    // exists there) and per-monitor DPI awareness. Without this the exe fails to start once
    // the menu library is built with Tauri's features in the same workspace build.
    if std::env::var_os("CARGO_CFG_WINDOWS").is_some() {
        embed_manifest::embed_manifest(embed_manifest::new_manifest("HADesktopPOC.Engine")).expect("embedding the Windows manifest");
    }
    println!("cargo:rerun-if-changed=build.rs");
}
