#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod app;
mod commands;

use app::Application;
use tauri::Manager;

fn main() {
    let started = std::time::Instant::now();
    tracing_subscriber::fmt().with_target(false).init();
    tauri::Builder::default()
        .plugin(tauri_plugin_dialog::init())
        .setup(move |app| {
            let data = app.path().app_local_data_dir()?;
            let config = app.path().app_config_dir()?.join("settings.toml");
            app.manage(Application::new(data, config, started)?);
            Ok(())
        })
        .on_window_event(commands::window_event)
        .invoke_handler(tauri::generate_handler![commands::studio])
        .build(tauri::generate_context!())
        .expect("Adesh Studio could not initialize")
        .run(|app, event| {
            if matches!(event, tauri::RunEvent::Exit) {
                if let Some(state) = app.try_state::<Application>() { state.cancel_all(); }
            }
        });
}
