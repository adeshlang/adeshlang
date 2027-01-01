//! Type-Aware Auto-Completion Provider
//!
//! Provides intelligent code completion based on the semantic engine.
//! Completion is context-sensitive and type-aware:
//! - `user.` → resolves `user`'s type and shows its members
//! - `Math.` → shows Math namespace members
//! - After `let x: ` → shows type completions
//! - In expression position → shows visible symbols + builtins

use crate::analysis::{SymbolInfo, SymbolKind};
use crate::catalog::catalog;
use crate::type_utils::{builtin_functions, find_namespace_members};
use adeshlang::semantics::{CompletionCandidate, SemanticIndex, SemanticSymbolKind};
use adeshlang::typesystem::checker::Ty;
use lsp_types::{
    CompletionItem, CompletionItemKind, Documentation, InsertTextFormat, MarkupContent, MarkupKind,
};
use once_cell::sync::Lazy;
use std::collections::BTreeMap;

/// Workspace-aware completion entry point used by the LSP server.
pub fn get_completions_with_config(
    index: &SemanticIndex,
    workspace: &crate::workspace::WorkspaceIndex,
    doc: &crate::Document,
    line: u32,
    col: u32,
    trigger: Option<&str>,
    config: &crate::AlsConfig,
) -> Vec<CompletionItem> {
    use crate::type_utils::*;
    use lsp_types::{CompletionTextEdit, Position, Range, TextEdit};
    if !config.completion.enabled {
        return Vec::new();
    }
    let text = doc.get_line(line as usize).unwrap_or("");
    let end = crate::Document::utf16_col_to_byte_offset(text, col);
    let prefix = &text[..end];
    let word_start = prefix
        .rfind(|c: char| !c.is_alphanumeric() && c != '_')
        .map_or(0, |i| i + 1);
    let word = &prefix[word_start..];
    let mut items = Vec::new();

    // Import strings and named imports use module exports rather than expression symbols.
    if prefix.trim_start().starts_with("import ") {
        if let Some(quote) = prefix.rfind(['"', '\'']) {
            if prefix[quote + 1..].chars().all(|c| c != '"' && c != '\'')
                && prefix.chars().filter(|c| *c == '"' || *c == '\'').count() % 2 == 1
            {
                let typed = &prefix[quote + 1..];
                for module in stdlib_modules() {
                    if module.name.starts_with(typed) {
                        items.push(namespace_completion(module.name, module.description));
                    }
                }
                for uri in workspace.documents() {
                    if let Some(path) = workspace.relative_import_path(&doc.uri, uri) {
                        if path.starts_with(typed) {
                            items.push(namespace_completion(&path, "Workspace module"));
                        }
                    }
                }
                return items;
            }
        }
        if prefix.contains('{') && !prefix.contains('}') {
            if let Some(from) = text.find("from") {
                let path = text[from + 4..]
                    .trim()
                    .trim_end_matches(';')
                    .trim()
                    .trim_matches(['"', '\'']);
                if catalog().is_whole_import_only(path) {
                    return items;
                }
                if let Some(module) = stdlib_modules().iter().find(|m| m.name == path) {
                    items.extend(module.exports.iter().map(spec_completion));
                } else if let Some(uri) = workspace.resolve_module(&doc.uri, path) {
                    if let Some(module) = workspace.get_index(&uri) {
                        items.extend(
                            module
                                .symbols
                                .iter()
                                .filter(|s| s.exported || module.exports.contains(&s.name))
                                .map(|s| CompletionItem {
                                    label: s.name.clone(),
                                    detail: s.signature.clone(),
                                    ..Default::default()
                                }),
                        );
                    }
                }
                items.retain(|i| i.label.starts_with(word));
                return items;
            }
        }
    }

    if is_in_text(prefix) {
        return items;
    }
    let before_word = prefix[..word_start].trim_end();
    if before_word.ends_with('@') {
        items = get_decorator_completions();
        items.retain(|i| i.label.starts_with(word));
        return items;
    }
    if expects_type(before_word) {
        items = get_type_completions_semantic(index);
        items.retain(|i| i.label.to_lowercase().starts_with(&word.to_lowercase()));
        items.sort_by(|a, b| a.label.cmp(&b.label));
        items.dedup_by(|a, b| a.label == b.label);
        return items;
    }

    let dot = before_word.strip_suffix('.');
    if let Some(before_dot) = dot {
        let receiver = extract_trailing_receiver(before_dot);
        if let Some(specs) = find_namespace_members(&receiver) {
            items.extend(specs.iter().map(spec_completion));
        } else if let Some(ty) =
            resolve_expression_chain_type(index, workspace, &receiver, line as usize + 1)
        {
            items.extend(
                index
                    .completions_for_type(&ty)
                    .into_iter()
                    .map(candidate_to_completion_item),
            );
            if let Some(name) = extract_nominal_type_name(&ty) {
                items.extend(
                    get_type_members_workspace(index, workspace, &name)
                        .into_iter()
                        .map(|m| CompletionItem {
                            label: m.name,
                            detail: m.signature.or(m.type_annotation),
                            kind: Some(CompletionItemKind::FIELD),
                            ..Default::default()
                        }),
                );
            }
            let specs = match &ty {
                Ty::Str => STRING_METHODS.as_slice(),
                Ty::Array(_) => ARRAY_METHODS.as_slice(),
                _ => &[],
            };
            items.extend(specs.iter().map(spec_completion));
        }
        if config.completion.postfix && !receiver.is_empty() {
            let start_byte = before_dot.len().saturating_sub(receiver.len());
            let start_col = text[..start_byte].encode_utf16().count() as u32;
            for (name, body) in [
                ("if", format!("if ({receiver}) {{\n    $0\n}}")),
                ("for", format!("for (item in {receiver}) {{\n    $0\n}}")),
                ("let", format!("let ${{1:value}} = {receiver};$0")),
                ("return", format!("return {receiver};$0")),
                ("match", format!("match {receiver} {{\n    _ => $0,\n}}")),
                ("not", format!("!({receiver})$0")),
                ("print", format!("print({receiver});$0")),
            ] {
                items.push(CompletionItem {
                    label: name.to_string(),
                    kind: Some(CompletionItemKind::SNIPPET),
                    detail: Some("Postfix template".to_string()),
                    insert_text_format: Some(InsertTextFormat::SNIPPET),
                    text_edit: Some(CompletionTextEdit::Edit(TextEdit {
                        range: Range::new(Position::new(line, start_col), Position::new(line, col)),
                        new_text: body,
                    })),
                    sort_text: Some(format!("3_{name}")),
                    ..Default::default()
                });
            }
        }
    } else {
        items = get_completions_semantic(index, trigger, None, prefix, line, col);
        items.retain(|i| {
            (config.completion.include_keywords || i.kind != Some(CompletionItemKind::KEYWORD))
                && (config.completion.include_builtins || find_builtin_fn(&i.label).is_none())
        });
        if config.completion.snippets {
            items.extend(get_snippet_completions());
        }
        if config.completion.include_builtins {
            for module in stdlib_modules() {
                items.push(module_completion(index, module));
            }
        }
        if config.completion.auto_import && !word.is_empty() {
            for (uri, sym) in workspace.find_auto_import_symbols(&doc.uri, word) {
                if index.find_declaration(&sym.name).is_some() {
                    continue;
                }
                if let Some(path) = workspace.relative_import_path(&doc.uri, uri) {
                    items.push(CompletionItem {
                        label: sym.name.clone(),
                        detail: Some(format!("Import from {path}")),
                        additional_text_edits: Some(vec![TextEdit {
                            range: Range::new(Position::new(0, 0), Position::new(0, 0)),
                            new_text: format!("import {{ {} }} from \"{}\";\n", sym.name, path),
                        }]),
                        sort_text: Some(format!("2_{}_{}", sym.name, path)),
                        ..Default::default()
                    });
                }
            }
        }
    }
    items.retain(|i| i.label.to_lowercase().starts_with(&word.to_lowercase()));
    for item in &mut items {
        if item.sort_text.is_none() {
            item.sort_text = Some(format!(
                "{}_{}",
                if index.find_declaration(&item.label).is_some() {
                    0
                } else {
                    1
                },
                item.label
            ));
        }
    }
    items.sort_by(|a, b| (&a.sort_text, &a.label).cmp(&(&b.sort_text, &b.label)));
    items.dedup_by(|a, b| a.label == b.label && a.detail == b.detail);
    items
}

/// Whether the end of `prefix` is inside a string or a line comment.
fn is_in_text(prefix: &str) -> bool {
    let mut quote = None;
    let mut chars = prefix.chars().peekable();
    while let Some(c) = chars.next() {
        match quote {
            Some(_) if c == '\\' => {
                chars.next();
            }
            // `${` starts code inside a template.
            Some('`') if c == '$' && chars.peek() == Some(&'{') => quote = None,
            Some(open) if c == open => quote = None,
            Some(_) => {}
            None if matches!(c, '"' | '`') => quote = Some(c),
            None if c == '#' && chars.peek() != Some(&'[') => return true,
            None if c == '/' && chars.peek() == Some(&'/') => return true,
            None => {}
        }
    }
    quote.is_some()
}

/// Whether a type comes next: after the colon of a variable or parameter, or
/// where a return type goes. A colon elsewhere belongs to an object or `?:`.
fn expects_type(before: &str) -> bool {
    if before.ends_with("->") {
        return true;
    }
    let Some(head) = before.strip_suffix(':') else {
        return false;
    };
    let head = head.trim_end().trim_end_matches('?');
    let words: Vec<&str> = head.split_whitespace().collect();
    if matches!(words[..], [.., "let" | "const", name] if !name.contains(['(', '{', '='])) {
        return true;
    }
    match head
        .rfind(" fn ")
        .or_else(|| head.starts_with("fn ").then_some(0))
    {
        Some(function) => !head[function..].contains('{'),
        None => false,
    }
}

fn spec_completion(spec: &crate::type_utils::NamespaceMemberSpec) -> CompletionItem {
    CompletionItem {
        label: spec.name.to_string(),
        kind: Some(if spec.is_const {
            CompletionItemKind::CONSTANT
        } else {
            CompletionItemKind::METHOD
        }),
        detail: Some(spec.signature.to_string()),
        documentation: Some(Documentation::String(spec.doc.to_string())),
        insert_text: Some(if spec.is_const {
            spec.name.to_string()
        } else {
            format!("{}($0)", spec.name)
        }),
        insert_text_format: Some(InsertTextFormat::SNIPPET),
        ..Default::default()
    }
}

/// Generate type-aware, context-sensitive completions using the semantic engine.
pub fn get_completions_semantic(
    index: &SemanticIndex,
    trigger: Option<&str>,
    word: Option<&str>,
    line_text: &str,
    line: u32,
    col: u32,
) -> Vec<CompletionItem> {
    let mut items = Vec::new();

    match trigger {
        Some(".") => {
            // Member access completion — resolve the type of the object before the dot
            items.extend(get_member_completions(index, word, line_text, line, col));
        }
        Some(":") => {
            // Type annotation position (e.g., `let x: int`, `fn foo(n: i32): string`)
            // AdeshLang uses `:` for type annotations, not `::` for namespaces
            items.extend(get_type_completions_semantic(index));
        }
        Some("(") => {
            // Function call — could trigger signature help, but also provide completions
            // for partial identifier before '('
            if let Some(w) = word {
                items.extend(get_filtered_symbol_completions(index, w));
            }
        }
        Some("@") => {
            // Decorator position — show available decorators
            items.extend(get_decorator_completions());
        }
        _ => {
            // General expression context — triggered on every keystroke by the client
            items.extend(get_keyword_completions());
            items.extend(get_builtin_completions());
            items.extend(get_symbol_completions_semantic(index));

            // Add type names for constructor context
            items.extend(get_type_name_completions(index));

            // Filter by word prefix if provided
            if let Some(w) = word {
                if !w.is_empty() {
                    items.retain(|item| item.label.to_lowercase().starts_with(&w.to_lowercase()));
                }
            }
        }
    }

    // Sort items by label for consistent ordering
    items.sort_by(|a, b| a.label.cmp(&b.label));

    // Deduplicate by label (keep first occurrence which has more detail)
    items.dedup_by(|a, b| a.label == b.label);

    items
}

/// Get member completions for a type (the core of type-aware completion).
fn get_member_completions(
    index: &SemanticIndex,
    receiver_name: Option<&str>,
    line_text: &str,
    _line: u32,
    _col: u32,
) -> Vec<CompletionItem> {
    // Determine the receiver expression before the dot
    let receiver = receiver_name.map(|s| s.to_string()).unwrap_or_else(|| {
        // Extract the expression before the last dot on the line
        let before_dot = line_text.rfind('.').map(|i| &line_text[..i]).unwrap_or("");
        before_dot.trim().to_string()
    });

    if receiver.is_empty() {
        return vec![];
    }

    // Check for built-in namespaces first
    if find_namespace_members(&receiver).is_some() && index.find_declaration(&receiver).is_none() {
        return get_namespace_completions(&receiver);
    }

    // Resolve the receiver's type using the semantic engine
    let receiver_type = resolve_receiver_type(index, &receiver);

    match receiver_type {
        Some(ty) => {
            // Get completions for the resolved type
            let candidates = index.completions_for_type(&ty);
            candidates
                .into_iter()
                .map(candidate_to_completion_item)
                .collect()
        }
        None => {
            // Fallback: if we can't resolve the type, try to find it as a known type name
            // (e.g., for static access like `Color.Red`)
            if let Some(_td) = index.get_type(&receiver) {
                let candidates = index.completions_for_type(&Ty::GenericInstance {
                    name: receiver.clone(),
                    args: vec![],
                });
                return candidates
                    .into_iter()
                    .map(candidate_to_completion_item)
                    .collect();
            }
            vec![]
        }
    }
}

/// Resolve the type of a receiver expression (e.g., "user", "get_user()", "users[0]")
fn resolve_receiver_type(index: &SemanticIndex, receiver: &str) -> Option<Ty> {
    // Simple variable reference. The semantic engine resolves the declared type
    // annotation (`let user: User`) and, when there is none, infers the type of
    // the initializer (`let user = User(1, "Ajay")`, `let p = Point(1, 2)`).
    if let Some(ty) = index.resolve_symbol_type(receiver) {
        return Some(ty);
    }

    // Function call: "func_name()" — resolve return type
    if let Some(func_name) = receiver.strip_suffix("()") {
        if let Some(sym) = index.find_declaration(func_name) {
            if let Some(ret) = &sym.return_type {
                return index.resolve_type(ret);
            }
            if let Some(ty) = &sym.ty {
                return Some(ty.clone());
            }
        }
    }

    // Indexed access: "arr[0]" — resolve element type
    if receiver.ends_with(']') {
        if let Some(bracket_start) = receiver.rfind('[') {
            let base = &receiver[..bracket_start];
            if let Some(sym) = index.find_declaration(base) {
                if let Some(ty) = &sym.ty {
                    if let Ty::Array(elem) = ty {
                        return Some((**elem).clone());
                    }
                    if let Ty::GenericInstance { name, args } = ty {
                        if name == "Array" && !args.is_empty() {
                            return Some(args[0].clone());
                        }
                    }
                }
                // `let arr: [T] = ...` — the annotation resolves to Ty::Array.
                if let Some(Ty::Array(elem)) = index.resolve_symbol_type(base) {
                    return Some((*elem).clone());
                }
            }
        }
    }

    None
}

/// Convert a semantic CompletionCandidate to an LSP CompletionItem.
fn candidate_to_completion_item(candidate: CompletionCandidate) -> CompletionItem {
    let kind = match candidate.kind {
        SemanticSymbolKind::Variable => CompletionItemKind::VARIABLE,
        SemanticSymbolKind::Constant => CompletionItemKind::CONSTANT,
        SemanticSymbolKind::Parameter => CompletionItemKind::VARIABLE,
        SemanticSymbolKind::Function => CompletionItemKind::FUNCTION,
        SemanticSymbolKind::Method => CompletionItemKind::METHOD,
        SemanticSymbolKind::StaticMethod => CompletionItemKind::METHOD,
        SemanticSymbolKind::Field => CompletionItemKind::FIELD,
        SemanticSymbolKind::Property => CompletionItemKind::PROPERTY,
        SemanticSymbolKind::Class => CompletionItemKind::CLASS,
        SemanticSymbolKind::Struct => CompletionItemKind::STRUCT,
        SemanticSymbolKind::Enum => CompletionItemKind::ENUM,
        SemanticSymbolKind::EnumVariant => CompletionItemKind::ENUM_MEMBER,
        SemanticSymbolKind::Interface => CompletionItemKind::INTERFACE,
        SemanticSymbolKind::TypeAlias => CompletionItemKind::TYPE_PARAMETER,
        SemanticSymbolKind::Module => CompletionItemKind::MODULE,
        SemanticSymbolKind::Import => CompletionItemKind::MODULE,
    };

    let insert_text_format = if candidate
        .insert_text
        .as_ref()
        .is_some_and(|t| t.contains("$0"))
    {
        Some(InsertTextFormat::SNIPPET)
    } else {
        Some(InsertTextFormat::PLAIN_TEXT)
    };

    CompletionItem {
        label: candidate.label,
        kind: Some(kind),
        detail: candidate.detail,
        documentation: candidate.documentation.map(|d| {
            Documentation::MarkupContent(MarkupContent {
                kind: MarkupKind::Markdown,
                value: d,
            })
        }),
        insert_text: candidate.insert_text,
        insert_text_format,
        ..Default::default()
    }
}

fn get_keyword_completions() -> Vec<CompletionItem> {
    use crate::reference::{KEYWORDS, RESERVED, TYPES};
    KEYWORDS
        .iter()
        .filter(|(name, _)| !RESERVED.contains(name) && !TYPES.iter().any(|(ty, _)| ty == name))
        .map(|(name, doc)| CompletionItem {
            label: (*name).to_string(),
            kind: Some(CompletionItemKind::KEYWORD),
            detail: Some("keyword".to_string()),
            documentation: Some(markdown(doc.to_string())),
            ..Default::default()
        })
        .collect()
}

fn markdown(value: String) -> Documentation {
    Documentation::MarkupContent(MarkupContent {
        kind: MarkupKind::Markdown,
        value,
    })
}

/// Every function the runtime provides without an import.
fn get_builtin_completions() -> Vec<CompletionItem> {
    builtin_functions()
        .iter()
        .filter(|spec| !catalog().decorators.contains_key(spec.name))
        .map(|spec| {
            let (signature, doc) = crate::reference::FUNCTIONS
                .iter()
                .find(|(name, ..)| *name == spec.name)
                .map_or((spec.signature, spec.doc), |(_, signature, doc)| {
                    (*signature, *doc)
                });
            CompletionItem {
                label: spec.name.to_string(),
                kind: Some(CompletionItemKind::FUNCTION),
                detail: Some(signature.to_string()),
                documentation: Some(markdown(format!("```adesh\n{signature}\n```\n\n{doc}"))),
                insert_text: Some(format!("{}($0)", spec.name)),
                insert_text_format: Some(InsertTextFormat::SNIPPET),
                ..Default::default()
            }
        })
        .collect()
}

/// Whole constructs, shared with the VS Code extension.
fn get_snippet_completions() -> Vec<CompletionItem> {
    #[derive(serde::Deserialize)]
    struct Snippet {
        prefix: String,
        body: Vec<String>,
        description: String,
    }
    static SNIPPETS: Lazy<Vec<CompletionItem>> = Lazy::new(|| {
        let all: BTreeMap<String, Snippet> =
            serde_json::from_str(include_str!("../data/snippets.json"))
                .expect("the checked-in snippets are valid");
        all.into_iter()
            .map(|(name, snippet)| CompletionItem {
                label: snippet.prefix,
                kind: Some(CompletionItemKind::SNIPPET),
                detail: Some(name),
                documentation: Some(Documentation::String(snippet.description)),
                insert_text: Some(snippet.body.join("\n")),
                insert_text_format: Some(InsertTextFormat::SNIPPET),
                ..Default::default()
            })
            .collect()
    });
    SNIPPETS.clone()
}

fn get_namespace_completions(namespace: &str) -> Vec<CompletionItem> {
    find_namespace_members(namespace)
        .unwrap_or_default()
        .iter()
        .map(spec_completion)
        .collect()
}

fn get_type_completions_semantic(index: &SemanticIndex) -> Vec<CompletionItem> {
    let candidates = index.type_completions();
    candidates
        .into_iter()
        .map(candidate_to_completion_item)
        .collect()
}

fn get_symbol_completions_semantic(index: &SemanticIndex) -> Vec<CompletionItem> {
    let candidates = index.visible_symbols_at(usize::MAX, 0);
    candidates
        .into_iter()
        .map(candidate_to_completion_item)
        .collect()
}

fn get_filtered_symbol_completions(index: &SemanticIndex, prefix: &str) -> Vec<CompletionItem> {
    let mut candidates = index.visible_symbols_at(usize::MAX, 0);
    candidates.retain(|c| c.label.to_lowercase().starts_with(&prefix.to_lowercase()));
    candidates
        .into_iter()
        .map(candidate_to_completion_item)
        .collect()
}

fn namespace_completion(name: &str, doc: &str) -> CompletionItem {
    CompletionItem {
        label: name.to_string(),
        kind: Some(CompletionItemKind::MODULE),
        detail: Some(doc.to_string()),
        documentation: Some(Documentation::String(doc.to_string())),
        ..Default::default()
    }
}

/// A standard module in an expression. Accepting one that is not imported yet
/// imports it.
fn module_completion(
    index: &SemanticIndex,
    module: &crate::type_utils::StdlibModuleSpec,
) -> CompletionItem {
    let mut item = namespace_completion(module.name, module.description);
    // `std:net` is a path, not a name that code can use.
    let is_name = crate::type_utils::is_valid_identifier(module.name);
    let is_known = catalog().globals.contains_key(module.name)
        || index
            .imports
            .iter()
            .any(|import| import.path == module.name);
    if is_name && !is_known {
        item.additional_text_edits = Some(vec![lsp_types::TextEdit {
            range: lsp_types::Range::default(),
            new_text: format!("import \"{}\";\n", module.name),
        }]);
        item.detail = Some(format!("{} (adds the import)", module.description));
    }
    item
}

/// Get decorator completions (after `@`).
fn get_decorator_completions() -> Vec<CompletionItem> {
    catalog()
        .decorators
        .iter()
        .map(|(name, doc)| CompletionItem {
            label: name.clone(),
            kind: Some(CompletionItemKind::FUNCTION),
            detail: Some("decorator".to_string()),
            documentation: Some(Documentation::String(doc.clone())),
            ..Default::default()
        })
        .collect()
}

/// Get type name completions for constructor context (e.g., `new User`).
fn get_type_name_completions(index: &SemanticIndex) -> Vec<CompletionItem> {
    let mut items = Vec::new();

    for (name, td) in &index.types {
        let detail = match td.kind {
            SemanticSymbolKind::Class => format!("class {}", name),
            SemanticSymbolKind::Struct => format!("struct {}", name),
            SemanticSymbolKind::Enum => format!("enum {}", name),
            SemanticSymbolKind::Interface => format!("interface {}", name),
            _ => continue,
        };

        let kind = match td.kind {
            SemanticSymbolKind::Class => CompletionItemKind::CLASS,
            SemanticSymbolKind::Struct => CompletionItemKind::STRUCT,
            SemanticSymbolKind::Enum => CompletionItemKind::ENUM,
            SemanticSymbolKind::Interface => CompletionItemKind::INTERFACE,
            _ => CompletionItemKind::CLASS,
        };

        items.push(CompletionItem {
            label: name.clone(),
            kind: Some(kind),
            detail: Some(detail),
            ..Default::default()
        });
    }

    items
}

// ===== Legacy API (for backward compatibility) =====

/// Generate completions for a given context (legacy API, used by server.rs)
#[allow(dead_code)]
pub fn get_completions(
    trigger: Option<&str>,
    word: Option<&str>,
    symbols: &[SymbolInfo],
) -> Vec<CompletionItem> {
    let mut items = Vec::new();

    match trigger {
        Some(".") => {
            if let Some(w) = word {
                items.extend(get_namespace_completions(w));
            }
        }
        _ => {
            items.extend(get_keyword_completions());
            items.extend(get_builtin_completions());
            items.extend(get_symbol_completions(symbols));
        }
    }

    items
}

fn get_symbol_completions(symbols: &[SymbolInfo]) -> Vec<CompletionItem> {
    symbols
        .iter()
        .map(|sym| {
            let kind = match sym.kind {
                SymbolKind::Function => CompletionItemKind::FUNCTION,
                SymbolKind::Class => CompletionItemKind::CLASS,
                SymbolKind::Variable => CompletionItemKind::VARIABLE,
                SymbolKind::Constant => CompletionItemKind::CONSTANT,
                SymbolKind::Parameter => CompletionItemKind::VARIABLE,
                SymbolKind::Method => CompletionItemKind::METHOD,
                SymbolKind::Property => CompletionItemKind::PROPERTY,
                SymbolKind::Enum => CompletionItemKind::ENUM,
                SymbolKind::Interface => CompletionItemKind::INTERFACE,
                SymbolKind::Module => CompletionItemKind::MODULE,
            };

            CompletionItem {
                label: sym.name.clone(),
                kind: Some(kind),
                detail: sym.signature.clone(),
                documentation: sym.documentation.clone().map(Documentation::String),
                ..Default::default()
            }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Run member completions for `receiver.` in a source file.
    fn member_completions(source: &str, receiver: &str, line: u32, col: u32) -> Vec<String> {
        let index = adeshlang::semantics::index_source(source);
        let line_text = format!("{}.", receiver);
        get_completions_semantic(&index, Some("."), Some(receiver), &line_text, line, col)
            .into_iter()
            .map(|i| i.label.clone())
            .collect()
    }

    /// Assert a list of labels contains a name.
    fn has(labels: &[String], name: &str) -> bool {
        labels.iter().any(|l| l == name)
    }

    #[test]
    fn test_member_completion_for_annotated_variable() {
        let source = "class User {\n    id: i32;\n    name: string;\n    fn save(): bool { return true; }\n}\n\nlet user: User = User(1, \"Ajay\");\nuser.\n";
        let labels = member_completions(source, "user", 7, 5);
        assert!(has(&labels, "id"), "Labels: {:?}", labels);
        assert!(has(&labels, "name"), "Labels: {:?}", labels);
        assert!(has(&labels, "save"), "Labels: {:?}", labels);
    }

    #[test]
    fn test_member_completion_for_constructor_inferred() {
        // No type annotation — the type is inferred from `User(1, "Ajay")`.
        let source = "class User {\n    id: i32;\n    name: string;\n}\n\nlet user = User(1, \"Ajay\");\nuser.\n";
        let labels = member_completions(source, "user", 6, 5);
        assert!(has(&labels, "id"), "Labels: {:?}", labels);
        assert!(has(&labels, "name"), "Labels: {:?}", labels);
    }

    #[test]
    fn test_member_completion_for_struct() {
        let source =
            "struct Point {\n    x: f64,\n    y: f64,\n}\n\nlet p: Point = Point(1.0, 2.0);\np.\n";
        let labels = member_completions(source, "p", 6, 2);
        assert!(has(&labels, "x"), "Labels: {:?}", labels);
        assert!(has(&labels, "y"), "Labels: {:?}", labels);
    }

    #[test]
    fn test_print_builtin_completion_documentation() {
        let index = adeshlang::semantics::index_source("print(x);\n");
        let items = get_completions_semantic(&index, None, None, "", 0, 6);
        let print_item = items
            .into_iter()
            .find(|i| i.label == "print")
            .expect("print completion");
        let doc = match print_item.documentation {
            Some(Documentation::MarkupContent(m)) => m.value,
            _ => String::new(),
        };
        assert!(doc.contains("sep"), "doc: {}", doc);
        assert!(doc.contains("pretty"), "doc: {}", doc);
        assert!(doc.contains("color"), "doc: {}", doc);
    }
}
