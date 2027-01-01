//! Hover Information Provider
//!
//! Provides type information, ownership status, and documentation on hover.
//! Uses the semantic engine to resolve types from the symbol table and
//! type inference, rather than text matching.

use crate::document::Document;
use crate::workspace::WorkspaceIndex;
use adeshlang::semantics::{
    SemanticIndex, SemanticSymbolKind, SymbolEntry, TypeDefinition, VisibilityKind,
};
use lsp_types::{Hover, HoverContents, MarkupContent, MarkupKind};

/// Attach the hovered token range and resolve member access before global names.
pub fn get_hover_semantic(
    index: &SemanticIndex,
    workspace: &WorkspaceIndex,
    doc: &Document,
    line: u32,
    col: u32,
) -> Option<Hover> {
    use crate::type_utils::*;
    use adeshlang::typesystem::checker::Ty;
    let text = doc.get_line(line as usize)?;
    let byte = Document::utf16_col_to_byte_offset(text, col);
    let start = text[..byte]
        .rfind(|c: char| !c.is_alphanumeric() && c != '_')
        .map_or(0, |i| i + 1);
    let end = text[byte..]
        .find(|c: char| !c.is_alphanumeric() && c != '_')
        .map_or(text.len(), |i| byte + i);
    let range = lsp_types::Range::new(
        lsp_types::Position::new(line, text[..start].encode_utf16().count() as u32),
        lsp_types::Position::new(line, text[..end].encode_utf16().count() as u32),
    );
    let mut hover = if let Some((receiver, member)) = extract_member_access_at(doc, line, col) {
        if let Some(spec) =
            find_namespace_members(&receiver).and_then(|ms| ms.iter().find(|m| m.name == member))
        {
            Some(create_markdown_hover(&format!(
                "```adesh\n{}\n```\n\n{}",
                spec.signature, spec.doc
            )))
        } else if let Some(ty) =
            resolve_expression_chain_type(index, workspace, &receiver, line as usize + 1)
        {
            let specs = match &ty {
                Ty::Str => STRING_METHODS.as_slice(),
                Ty::Array(_) => ARRAY_METHODS.as_slice(),
                _ => &[],
            };
            if let Some(spec) = specs.iter().find(|m| m.name == member) {
                Some(create_markdown_hover(&format!(
                    "```adesh\n{}\n```\n\n{}",
                    spec.signature, spec.doc
                )))
            } else if let Some(name) = extract_nominal_type_name(&ty) {
                get_type_members_workspace(index, workspace, &name)
                    .into_iter()
                    .find(|m| m.name == member)
                    .map(|m| {
                        let signature = m.signature.unwrap_or_else(|| {
                            format!(
                                "{}: {}",
                                m.name,
                                m.type_annotation.unwrap_or_else(|| m
                                    .ty
                                    .as_ref()
                                    .map(format_ty)
                                    .unwrap_or_else(|| "unknown".to_string()))
                            )
                        });
                        create_markdown_hover(&format!(
                            "```adesh\n{signature}\n```\n\nMember of `{name}`"
                        ))
                    })
            } else {
                None
            }
        } else {
            None
        }
    } else {
        get_hover_inner(index, workspace, doc, line, col)
    }?;
    hover.range = Some(range);
    Some(hover)
}
/// Get hover information using the semantic engine.
fn get_hover_inner(
    index: &SemanticIndex,
    workspace: &WorkspaceIndex,
    _doc: &Document,
    line: u32,
    col: u32,
) -> Option<Hover> {
    // Convert LSP position (0-based) to internal position (1-based)
    let internal_line = (line + 1) as usize;
    let internal_col = (col + 1) as usize;

    // Keywords are tokenized as their own token kinds, so accept them here too.
    let lexeme = index.identifier_or_keyword_at(internal_line, internal_col)?;

    // Keywords and type names cannot be redeclared, so they come first.
    if let Some(hover) = get_builtin_hover(lexeme) {
        return Some(hover);
    }

    // Find the symbol declaration in the index
    if let Some(sym) =
        crate::type_utils::find_best_declaration_for_line(index, lexeme, internal_line)
    {
        // Type declarations get a richer type-definition hover with
        // fields, methods, and variants.
        if sym.kind.is_type() {
            if let Some(td) = index.get_type(lexeme) {
                return Some(type_definition_hover(td));
            }
            if let Some(td) = workspace.find_type_definition(lexeme) {
                return Some(type_definition_hover(td));
            }
        }
        return Some(symbol_to_hover(sym, index, workspace));
    }

    // Search workspace for cross-file definitions
    if let Some((_uri, sym)) = workspace.find_declaration_workspace(lexeme) {
        return Some(symbol_to_hover(sym, index, workspace));
    }

    // Try to find the symbol at the exact position (could be a usage, not declaration)
    if let Some(sym) = index.find_symbol_at(internal_line, internal_col) {
        return Some(symbol_to_hover(sym, index, workspace));
    }

    // Fallback: check if it's a type name
    if let Some(td) = index.get_type(lexeme) {
        return Some(type_definition_hover(td));
    }
    if let Some(td) = workspace.find_type_definition(lexeme) {
        return Some(type_definition_hover(td));
    }

    get_runtime_hover(lexeme)
}

/// Convert a SymbolEntry to a Hover display.
fn symbol_to_hover(sym: &SymbolEntry, index: &SemanticIndex, workspace: &WorkspaceIndex) -> Hover {
    let mut content = String::new();

    // Type annotation or signature
    if let Some(sig) = &sym.signature {
        content.push_str(&format!("```adesh\n{}\n```", sig));
    } else if let Some(type_ann) = &sym.type_annotation {
        content.push_str(&format!("```adesh\n{}: {}\n```", sym.name, type_ann));
    } else if let Some(ty) = crate::type_utils::symbol_resolved_type(index, workspace, sym) {
        content.push_str(&format!(
            "```adesh\n{}: {}\n```",
            sym.name,
            crate::type_utils::format_ty(&ty)
        ));
    } else {
        content.push_str(&format!("```adesh\n{}\n```", sym.name));
    }

    // Kind label
    content.push_str(&format!("\n\n**{}**", format_symbol_kind(sym.kind)));

    // Parameters for functions/methods
    if !sym.params.is_empty() {
        content.push_str("\n\n**Parameters:**\n");
        for (pname, ptype) in &sym.params {
            if let Some(t) = ptype {
                content.push_str(&format!("- `{}: {}`\n", pname, t));
            } else {
                content.push_str(&format!("- `{}`\n", pname));
            }
        }
    }

    // Return type
    if let Some(ret) = &sym.return_type {
        content.push_str(&format!("\n**Returns:** `{}`\n", ret));
    }

    // Visibility
    match sym.visibility {
        VisibilityKind::Public => content.push_str("\n`public`"),
        VisibilityKind::Private => content.push_str("\n`private`"),
        VisibilityKind::Protected => content.push_str("\n`protected`"),
        VisibilityKind::Default => {}
    }

    // Mutability
    if matches!(
        sym.kind,
        SemanticSymbolKind::Variable | SemanticSymbolKind::Field
    ) && !sym.mutable
    {
        content.push_str("\nCannot be reassigned.");
    }

    // Async
    if sym.is_async {
        content.push_str("\n`async`");
    }

    // Documentation
    if let Some(doc) = &sym.documentation {
        content.push_str(&format!("\n\n{}", doc));
    }

    if sym.documentation.is_none() {
        if let Some(doc) = crate::type_utils::extract_doc_comment(&index.source, sym.line) {
            content.push_str(&format!("\n\n{doc}"));
        }
    }

    // Members of the symbol's type. For a typed variable/parameter this shows
    // every field/method of its type; for a type symbol it shows its own
    // members (works even when the declaration lives in another file).
    if let Some(type_name) = symbol_member_type_name(sym) {
        append_type_members(&mut content, index, workspace, &type_name);
    }

    create_markdown_hover(&content)
}

/// The name of the type whose members should be listed for this symbol, if any.
fn symbol_member_type_name(sym: &SymbolEntry) -> Option<String> {
    match sym.kind {
        SemanticSymbolKind::Class
        | SemanticSymbolKind::Struct
        | SemanticSymbolKind::Enum
        | SemanticSymbolKind::Interface
        | SemanticSymbolKind::TypeAlias => Some(sym.name.clone()),
        SemanticSymbolKind::Variable
        | SemanticSymbolKind::Constant
        | SemanticSymbolKind::Parameter => sym
            .type_annotation
            .as_ref()
            .map(|t| base_type_name(t).to_string()),
        _ => None,
    }
}

/// Strip generics/nullability/pointer syntax from an annotation:
/// `"User<int>"` → `"User"`, `"User?"` → `"User"`.
fn base_type_name(type_str: &str) -> &str {
    let s = type_str
        .trim()
        .trim_start_matches('*')
        .trim_end_matches('?')
        .trim();
    match s.find('<') {
        Some(idx) => s[..idx].trim(),
        None => s,
    }
}

/// Append a markdown "Members of X" section listing the type's fields, methods,
/// static members and variants. The type can be defined in this file or any
/// other file in the workspace.
fn append_type_members(
    content: &mut String,
    index: &SemanticIndex,
    workspace: &WorkspaceIndex,
    type_name: &str,
) {
    if type_name.is_empty() {
        return;
    }
    let members = if index.get_type(type_name).is_some() {
        index.get_type_members(type_name)
    } else {
        workspace.get_type_members(type_name).unwrap_or_default()
    };
    if members.is_empty() {
        return;
    }

    content.push_str(&format!("\n\n**Members of `{}`:**\n", type_name));
    for m in members {
        let head = match m.kind {
            SemanticSymbolKind::Method => "`fn`",
            SemanticSymbolKind::StaticMethod => "`static`",
            SemanticSymbolKind::EnumVariant => "`variant`",
            SemanticSymbolKind::Field => "`field`",
            SemanticSymbolKind::Property => "`property`",
            _ => continue,
        };
        let sig = m.signature.clone().unwrap_or_else(|| {
            m.type_annotation
                .as_ref()
                .map(|t| format!("{}: {}", m.name, t))
                .unwrap_or_else(|| m.name.clone())
        });
        content.push_str(&format!("- {} `{}`\n", head, sig));
    }
}

/// Hover for a type definition: kind, generics, parent/interfaces, fields,
/// methods, static members, and variants.
fn type_definition_hover(td: &TypeDefinition) -> Hover {
    let mut content = format!("**{}** ({})\n", td.name, format_symbol_kind(td.kind));

    if !td.type_params.is_empty() {
        content.push_str(&format!("`<{}>`\n", td.type_params.join(", ")));
    }
    if let Some(parent) = &td.extends {
        content.push_str(&format!("\n`extends {}`", parent));
    }
    if !td.implements.is_empty() {
        content.push_str(&format!("\n`implements {}`", td.implements.join(", ")));
    }

    if !td.fields.is_empty() {
        content.push_str("\n\n**Fields:**\n");
        for (fname, ftype, fvis) in &td.fields {
            content.push_str(&format!("- `{}: {}`{}\n", fname, ftype, vis_suffix(*fvis)));
        }
    }
    if !td.methods.is_empty() {
        content.push_str("\n**Methods:**\n");
        for m in &td.methods {
            content.push_str(&format!(
                "- `{}`\n",
                m.signature.as_deref().unwrap_or(&m.name)
            ));
        }
    }
    if !td.static_methods.is_empty() {
        content.push_str("\n**Static methods:**\n");
        for m in &td.static_methods {
            content.push_str(&format!(
                "- `{}`\n",
                m.signature.as_deref().unwrap_or(&m.name)
            ));
        }
    }
    if !td.static_properties.is_empty() {
        content.push_str("\n**Static properties:**\n");
        for (name, ty) in &td.static_properties {
            content.push_str(&format!("- `{}: {}`\n", name, ty));
        }
    }
    if !td.variants.is_empty() {
        content.push_str("\n**Variants:**\n");
        for (vname, vtype) in &td.variants {
            match vtype {
                Some(t) => content.push_str(&format!("- `{}({})`\n", vname, t)),
                None => content.push_str(&format!("- `{}`\n", vname)),
            }
        }
    }

    create_markdown_hover(&content)
}

fn vis_suffix(v: VisibilityKind) -> &'static str {
    match v {
        VisibilityKind::Public => " `public`",
        VisibilityKind::Private => " `private`",
        VisibilityKind::Protected => " `protected`",
        VisibilityKind::Default => "",
    }
}

fn format_symbol_kind(kind: SemanticSymbolKind) -> &'static str {
    match kind {
        SemanticSymbolKind::Variable => "variable",
        SemanticSymbolKind::Constant => "constant",
        SemanticSymbolKind::Parameter => "parameter",
        SemanticSymbolKind::Function => "function",
        SemanticSymbolKind::Method => "method",
        SemanticSymbolKind::StaticMethod => "static method",
        SemanticSymbolKind::Field => "field",
        SemanticSymbolKind::Property => "property",
        SemanticSymbolKind::Class => "class",
        SemanticSymbolKind::Struct => "struct",
        SemanticSymbolKind::Enum => "enum",
        SemanticSymbolKind::EnumVariant => "enum variant",
        SemanticSymbolKind::Interface => "interface",
        SemanticSymbolKind::TypeAlias => "type alias",
        SemanticSymbolKind::Module => "module",
        SemanticSymbolKind::Import => "import",
    }
}

fn create_markdown_hover(content: &str) -> Hover {
    Hover {
        contents: HoverContents::Markup(MarkupContent {
            kind: MarkupKind::Markdown,
            value: content.to_string(),
        }),
        range: None,
    }
}

/// Hover for the names the language itself provides.
fn get_builtin_hover(word: &str) -> Option<Hover> {
    use crate::reference::{KEYWORDS, TYPES};
    if let Some((_, doc)) = TYPES.iter().find(|(name, _)| *name == word) {
        return Some(create_hover(&format!("type {word}"), doc));
    }
    if let Some((_, doc)) = KEYWORDS.iter().find(|(name, _)| *name == word) {
        return Some(create_hover(&format!("keyword {word}"), doc));
    }
    None
}

/// Hover for a runtime function or standard module that the file does not
/// declare itself.
fn get_runtime_hover(word: &str) -> Option<Hover> {
    if let Some((_, signature, doc)) = crate::reference::FUNCTIONS
        .iter()
        .find(|(name, ..)| *name == word)
    {
        return Some(create_hover(signature, doc));
    }
    if let Some(doc) = crate::catalog::catalog().decorators.get(word) {
        return Some(create_hover(&format!("decorator @{word}"), doc));
    }
    if let Some(module) = crate::type_utils::stdlib_modules()
        .iter()
        .find(|module| module.name == word)
    {
        let mut names: Vec<&str> = module.exports.iter().map(|e| e.name).collect();
        names.sort_unstable();
        let more = names.len().saturating_sub(30);
        names.truncate(30);
        let mut doc = format!("{}\n\n`{}`", module.description, names.join("`, `"));
        if more > 0 {
            doc.push_str(&format!(" and {more} more"));
        }
        doc.push_str(&format!("\n\n```adesh\nimport \"{word}\";\n```"));
        return Some(create_hover(&format!("module {word}"), &doc));
    }
    let spec = crate::type_utils::find_builtin_fn(word)?;
    Some(create_hover(spec.signature, spec.doc))
}

fn create_hover(title: &str, doc: &str) -> Hover {
    create_markdown_hover(&format!("**{}**\n\n{}", title, doc))
}

// ===== Legacy API (for backward compatibility) =====

use crate::analysis::{analyze, extract_symbols_with_positions};

/// Get hover information for a position in a document (legacy API)
#[allow(dead_code)]
pub fn get_hover(doc: &Document, line: u32, col: u32) -> Option<Hover> {
    let word = doc.get_word_at(line, col)?;

    // Check built-ins first
    if let Some(hover) = get_builtin_hover(&word).or_else(|| get_runtime_hover(&word)) {
        return Some(hover);
    }

    // Check user-defined symbols
    let result = analyze(&doc.content);
    let symbols = extract_symbols_with_positions(&result.statements, &result.tokens);

    for sym in &symbols {
        if sym.name == word {
            let mut content = String::new();
            if let Some(sig) = &sym.signature {
                content.push_str(&format!("```adesh\n{}\n```", sig));
            } else if let Some(t) = &sym.type_name {
                content.push_str(&format!("```adesh\n{}: {}\n```", sym.name, t));
            } else {
                content.push_str(&format!("```adesh\n{}\n```", sym.name));
            }
            return Some(create_markdown_hover(&content));
        }
    }

    None
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hover_value(source: &str, line: u32, col: u32) -> Option<String> {
        let index = adeshlang::semantics::index_source(source);
        let workspace = WorkspaceIndex::new();
        let uri = crate::uri_compat::parse("file:///test.adesh").unwrap();
        let doc = Document::new(uri, source.to_string(), 1);
        let hover = get_hover_semantic(&index, &workspace, &doc, line, col)?;
        match hover.contents {
            HoverContents::Markup(m) => Some(m.value),
            _ => None,
        }
    }

    #[test]
    fn test_print_hover_is_detailed() {
        let source = "let x = 1;\nprint(x);\n";
        let h = hover_value(source, 1, 1).expect("hover for print");
        // All print options are documented.
        for opt in [
            "sep",
            "end",
            "file",
            "flush",
            "color",
            "background",
            "bold",
            "italic",
            "underline",
            "strikethrough",
            "pretty",
        ] {
            assert!(
                h.contains(opt),
                "print hover missing option '{}': {}",
                opt,
                h
            );
        }
        assert!(h.contains("Examples"));
        assert!(h.contains("...args"));
        assert!(h.contains("Hello"));
    }

    #[test]
    fn test_keyword_hover() {
        // `for` is a keyword token, not an identifier.
        let source = "for i in items {\n    print(i);\n}\n";
        let h = hover_value(source, 0, 1).expect("hover for for");
        assert!(h.contains("Loops over a range"), "hover: {}", h);
        assert!(h.contains("```adesh"));
    }

    #[test]
    fn test_type_annotated_variable_hover_shows_fields() {
        let source = "class User {\n    id: i32;\n    name: string;\n}\n\nlet user: User = User(1, \"Ajay\");\n";
        let h = hover_value(source, 5, 4).expect("hover for user");
        assert!(h.contains("Members of `User`"), "hover: {}", h);
        assert!(h.contains("id"), "hover: {}", h);
        assert!(h.contains("name"), "hover: {}", h);
    }

    #[test]
    fn test_interface_variable_hover_shows_methods() {
        // Interface method declarations use `fn name(...);` (no return type syntax).
        let source = "interface Drawable {\n    fn draw();\n    fn resize(w: f64, h: f64);\n}\n\nlet d: Drawable = create_drawable();\n";
        let h = hover_value(source, 5, 4).expect("hover for d");
        assert!(h.contains("Members of `Drawable`"), "hover: {}", h);
        assert!(h.contains("draw"), "hover: {}", h);
        assert!(h.contains("resize"), "hover: {}", h);
    }

    #[test]
    fn test_type_name_hover_shows_definition() {
        let source = "class User {\n    id: i32;\n    name: string;\n    fn save(): bool { return true; }\n}\n\nlet user: User = User(1, \"Ajay\");\n";
        // Hover the type name in the annotation.
        let h = hover_value(source, 6, 10).expect("hover for User type");
        assert!(h.contains("**User** (class)"), "hover: {}", h);
        assert!(h.contains("Fields"), "hover: {}", h);
        assert!(h.contains("save"), "hover: {}", h);
    }
}
