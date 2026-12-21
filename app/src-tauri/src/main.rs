// Prevents additional console window on Windows in release (Tauri default).
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

//! Thin desktop entry point. All shell logic lives in `getrix_lib`
//! (`src/lib.rs`) so the same crate builds as the Android/iOS
//! library (`staticlib`/`cdylib`) with `tauri::mobile_entry_point`.

fn main() {
    getrix_lib::run();
}
