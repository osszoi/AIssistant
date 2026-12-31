#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

fn main() {
    if std::env::args().nth(1).as_deref() == Some("sync") {
        aiss_app_lib::run_sync_cli();
        return;
    }
    aiss_app_lib::run()
}
