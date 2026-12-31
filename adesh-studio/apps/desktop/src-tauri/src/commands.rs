use crate::app::Application;
use studio_core::contracts::*;
use tauri::{Manager, ipc::Channel};

#[tauri::command]
pub async fn studio(window: tauri::WebviewWindow, state: tauri::State<'_, Application>, request: Request, events: Channel<StudioEvent>) -> Result<Reply, StudioError> {
    let request_id = request.request_id.clone();
    let result = if window.label() != "main" {
        Err(StudioError::new("unauthorized", "This window has no Studio capability."))
    } else {
        state.handle(window, request, Some(events)).await
    };
    Ok(Reply {
        protocol_version:PROTOCOL_VERSION, request_id,
        result:match result { Ok(value) => ReplyResult::Ok { value }, Err(error) => ReplyResult::Error { error } },
    })
}

pub fn window_event(window: &tauri::Window, event: &tauri::WindowEvent) {
    if window.label() != "main" { return; }
    if let tauri::WindowEvent::CloseRequested { api, .. } = event {
        api.prevent_close();
        let Some(close_id) = window.state::<Application>().request_close() else { return; };
        let Some(window) = window.app_handle().get_webview_window("main") else { return; };
        tauri::async_runtime::spawn(async move {
            tokio::time::sleep(std::time::Duration::from_secs(15)).await;
            window.state::<Application>().force_close_dialog(window.clone(), close_id).await;
        });
    }
}
