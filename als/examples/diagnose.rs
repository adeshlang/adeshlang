//! Prints what the language server reports for files, one JSON object a line.
//!
//! `cargo run -p als --example diagnose -- file.adesh…`

use als::AdeshLanguageServer;
use lsp_server::Notification;
use serde_json::json;

fn main() {
    for file in std::env::args().skip(1) {
        let Ok(text) = std::fs::read_to_string(&file) else {
            continue;
        };
        let Ok(path) = std::path::absolute(&file) else {
            continue;
        };
        let Some(uri) = als::uri_compat::from_file_path(&path) else {
            continue;
        };
        let sent = AdeshLanguageServer::new().handle_notification(Notification {
            method: "textDocument/didOpen".into(),
            params: json!({"textDocument":{"uri":uri,"languageId":"adesh","version":1,"text":text}}),
        });
        for notification in sent {
            for diagnostic in notification.params["diagnostics"]
                .as_array()
                .into_iter()
                .flatten()
            {
                println!(
                    "{}",
                    json!({"file": file, "line": diagnostic["range"]["start"]["line"],
                    "severity": diagnostic["severity"], "code": diagnostic["code"], "message": diagnostic["message"]})
                );
            }
        }
    }
}
