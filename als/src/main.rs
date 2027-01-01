//! ALS Main Entry Point
//!
//! Starts the Adesh Language Server and listens for LSP messages over stdio.

use log::info;
use lsp_server::{Connection, Message};
use lsp_types::{
    CodeActionOptions, CodeActionProviderCapability, CompletionOptions, DocumentFormattingOptions,
    DocumentLinkOptions, DocumentSymbolOptions, FoldingRangeProviderCapability,
    HoverProviderCapability, InitializeParams, OneOf, RenameOptions,
    SelectionRangeProviderCapability, SemanticTokensFullOptions, SemanticTokensLegend,
    SemanticTokensOptions, SemanticTokensServerCapabilities, ServerCapabilities,
    SignatureHelpOptions, TextDocumentSyncCapability, TextDocumentSyncKind,
    WorkDoneProgressOptions,
};
use std::error::Error;

// Import from the lib crate
use als::{semantic_tokens, AdeshLanguageServer};

fn main() -> Result<(), Box<dyn Error + Send + Sync>> {
    // Initialize logging
    env_logger::Builder::from_env(env_logger::Env::default().default_filter_or("info"))
        .format_timestamp(None)
        .init();

    info!(
        "Starting Adesh Language Server (ALS) v{}",
        env!("CARGO_PKG_VERSION")
    );

    // Create LSP connection over stdio
    let (connection, io_threads) = Connection::stdio();

    // Initialize server capabilities
    let server_capabilities = serde_json::to_value(ServerCapabilities {
        // Text document sync - full sync for simplicity, can be incremental later
        text_document_sync: Some(TextDocumentSyncCapability::Options(
            lsp_types::TextDocumentSyncOptions {
                open_close: Some(true),
                change: Some(TextDocumentSyncKind::FULL),
                save: Some(lsp_types::TextDocumentSyncSaveOptions::SaveOptions(
                    lsp_types::SaveOptions {
                        include_text: Some(false),
                    },
                )),
                ..Default::default()
            },
        )),

        // Completion support — triggers on member access, type annotations,
        // function calls, and decorators for TypeScript-like IntelliSense.
        // VSCode's editor.quickSuggestions setting triggers completions on every keystroke.
        completion_provider: Some(CompletionOptions {
            resolve_provider: Some(true),
            trigger_characters: Some(vec![
                ".".to_string(), // member access: user.
                ":".to_string(), // type annotation: let x: int, fn foo(n: i32): string
                "(".to_string(), // function call: foo(
                "@".to_string(), // decorator: @decorator
            ]),
            work_done_progress_options: WorkDoneProgressOptions::default(),
            all_commit_characters: Some(vec![
                ".".to_string(),
                ",".to_string(),
                ";".to_string(),
                "(".to_string(),
                ")".to_string(),
                "[".to_string(),
                "]".to_string(),
                "{".to_string(),
                "}".to_string(),
                ":".to_string(),
            ]),
            completion_item: None,
        }),

        // Hover support
        hover_provider: Some(HoverProviderCapability::Simple(true)),

        // Signature help
        signature_help_provider: Some(SignatureHelpOptions {
            trigger_characters: Some(vec!["(".to_string(), ",".to_string()]),
            retrigger_characters: None,
            work_done_progress_options: WorkDoneProgressOptions::default(),
        }),

        // Go-to-definition
        definition_provider: Some(OneOf::Left(true)),

        declaration_provider: Some(lsp_types::DeclarationCapability::Simple(true)),
        type_definition_provider: Some(lsp_types::TypeDefinitionProviderCapability::Simple(true)),
        implementation_provider: Some(lsp_types::ImplementationProviderCapability::Simple(true)),
        document_highlight_provider: Some(OneOf::Left(true)),
        code_lens_provider: Some(lsp_types::CodeLensOptions {
            resolve_provider: Some(false),
        }),
        call_hierarchy_provider: Some(lsp_types::CallHierarchyServerCapability::Simple(true)),
        linked_editing_range_provider: Some(
            lsp_types::LinkedEditingRangeServerCapabilities::Simple(true),
        ),
        workspace: Some(lsp_types::WorkspaceServerCapabilities {
            workspace_folders: Some(lsp_types::WorkspaceFoldersServerCapabilities {
                supported: Some(true),
                change_notifications: Some(OneOf::Left(true)),
            }),
            ..Default::default()
        }),

        // Find references
        references_provider: Some(OneOf::Left(true)),

        // Document symbols (outline)
        document_symbol_provider: Some(OneOf::Right(DocumentSymbolOptions {
            label: Some("Adesh".to_string()),
            work_done_progress_options: WorkDoneProgressOptions::default(),
        })),

        // Workspace symbols
        workspace_symbol_provider: Some(OneOf::Left(true)),

        // Code formatting
        document_formatting_provider: Some(OneOf::Right(DocumentFormattingOptions {
            work_done_progress_options: WorkDoneProgressOptions::default(),
        })),

        // Code actions (quick fixes)
        code_action_provider: Some(CodeActionProviderCapability::Options(CodeActionOptions {
            code_action_kinds: Some(vec![
                lsp_types::CodeActionKind::QUICKFIX,
                lsp_types::CodeActionKind::REFACTOR,
                lsp_types::CodeActionKind::SOURCE_ORGANIZE_IMPORTS,
            ]),
            work_done_progress_options: WorkDoneProgressOptions::default(),
            resolve_provider: Some(false),
        })),

        // Rename support
        rename_provider: Some(OneOf::Right(RenameOptions {
            prepare_provider: Some(true),
            work_done_progress_options: WorkDoneProgressOptions::default(),
        })),

        // Semantic tokens support
        semantic_tokens_provider: Some(SemanticTokensServerCapabilities::SemanticTokensOptions(
            SemanticTokensOptions {
                legend: SemanticTokensLegend {
                    token_types: semantic_tokens::SEMANTIC_TOKEN_TYPES.to_vec(),
                    token_modifiers: semantic_tokens::SEMANTIC_TOKEN_MODIFIERS.to_vec(),
                },
                range: Some(true),
                full: Some(SemanticTokensFullOptions::Bool(true)),
                work_done_progress_options: WorkDoneProgressOptions::default(),
            },
        )),

        // Inlay hints support
        inlay_hint_provider: Some(OneOf::Left(true)),

        // Document link support (clickable paths/URLs in ADL files)
        document_link_provider: Some(DocumentLinkOptions {
            work_done_progress_options: WorkDoneProgressOptions::default(),
            resolve_provider: Some(false),
        }),

        // Selection range support (smart selection expansion)
        selection_range_provider: Some(SelectionRangeProviderCapability::Simple(true)),

        // Folding range support
        folding_range_provider: Some(FoldingRangeProviderCapability::Simple(true)),

        ..Default::default()
    })?;

    // Handle initialize handshake
    let (initialize_id, _initialize_params) = match connection.initialize_start() {
        Ok(v) => v,
        Err(e) => {
            eprintln!(
                "ALS: No LSP client connected on stdio ({}). Launch from an editor or pipe JSON-RPC messages.",
                e
            );
            return Ok(());
        }
    };
    let initialize_params: InitializeParams = serde_json::from_value(_initialize_params)?;

    info!("Client: {:?}", initialize_params.client_info);

    let initialize_result = lsp_types::InitializeResult {
        capabilities: serde_json::from_value(server_capabilities)?,
        server_info: Some(lsp_types::ServerInfo {
            name: "Adesh Language Server".to_string(),
            version: Some(env!("CARGO_PKG_VERSION").to_string()),
        }),
    };

    // lsp-types does not yet expose the standard typeHierarchyProvider field.
    let mut initialize_result = serde_json::to_value(initialize_result)?;
    initialize_result["capabilities"]["typeHierarchyProvider"] = serde_json::json!(true);
    connection.initialize_finish(initialize_id, initialize_result)?;
    info!("ALS initialized successfully");

    // Create and run the language server
    let mut server = AdeshLanguageServer::new();
    server.initialize(&initialize_params);

    // Main message loop
    for msg in &connection.receiver {
        match msg {
            Message::Request(req) => {
                if connection.handle_shutdown(&req)? {
                    info!("Shutdown request received");
                    break;
                }

                // Handle request
                if let Some(response) = server.handle_request(req) {
                    connection.sender.send(Message::Response(response))?;
                }
            }
            Message::Notification(notif) => {
                let outgoing_notifs = server.handle_notification(notif);
                for outgoing in outgoing_notifs {
                    connection.sender.send(Message::Notification(outgoing))?;
                }
            }
            Message::Response(_) => {
                // We don't send requests, so no responses expected
            }
        }
    }

    // Close the writer channel before joining the transport threads.
    // Keeping the connection alive here deadlocks on a normal shutdown.
    drop(connection);
    io_threads.join()?;
    info!("ALS shutdown complete");
    Ok(())
}
