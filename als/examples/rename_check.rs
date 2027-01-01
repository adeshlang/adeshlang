//! Renames names in the files given, and reports a file that then has other
//! problems than before.
//!
//! ```text
//! cargo run -p als --example rename_check -- FILE…
//! ```

use adeshlang::parsing::ast::TokenKind;
use als::names::check_names;
use als::references::References;
use als::workspace::WorkspaceIndex;
use std::collections::HashSet;
use std::str::FromStr;

fn problems(workspace: &WorkspaceIndex, uri: &als::uri_compat::Url) -> (usize, usize) {
    let index = workspace.get_index(uri).unwrap();
    (index.errors.len(), check_names(&index.statements).len())
}

fn main() {
    let (mut done, mut refused, mut broken) = (0, 0, 0);
    for file in std::env::args().skip(1) {
        let Ok(source) = std::fs::read_to_string(&file) else {
            continue;
        };
        let uri = als::uri_compat::Url::from_str("file:///C:/check/a.adesh").unwrap();
        let mut workspace = WorkspaceIndex::new();
        workspace.open_document(&uri, &source);
        let before = problems(&workspace, &uri);
        if before.0 > 0 {
            continue;
        }
        let tokens: Vec<_> = workspace
            .get_index(&uri)
            .unwrap()
            .tokens
            .iter()
            .filter(|t| t.kind == TokenKind::Identifier)
            .map(|t| (t.lexeme.clone(), t.line, t.col, t.line_text.clone()))
            .collect();
        let mut seen = HashSet::new();
        for (name, line, col, text) in tokens {
            if !seen.insert(name.clone()) || seen.len() > 40 {
                continue;
            }
            let character = text.get(..col - 1).unwrap_or("").encode_utf16().count();
            let at = lsp_types::Position::new(line as u32 - 1, character as u32);
            let edit = match References::rename(&workspace, &uri, at, "renamed_zz") {
                Ok(edit) => edit,
                Err(reason) => {
                    refused += 1;
                    if std::env::var_os("WHY").is_some() {
                        println!("{file}:{line} `{name}`: refused: {reason}");
                    }
                    continue;
                }
            };
            let mut lines: Vec<String> = source.split('\n').map(str::to_string).collect();
            let mut edits = edit.changes.unwrap().remove(&uri).unwrap_or_default();
            edits.sort_by_key(|e| std::cmp::Reverse(e.range.start));
            for edit in edits {
                let line = &mut lines[edit.range.start.line as usize];
                let units: Vec<u16> = line.encode_utf16().collect();
                let (from, to) = (
                    edit.range.start.character as usize,
                    edit.range.end.character as usize,
                );
                assert_eq!(String::from_utf16_lossy(&units[from..to]), name, "{file}");
                *line = String::from_utf16_lossy(&units[..from])
                    + &edit.new_text
                    + &String::from_utf16_lossy(&units[to..]);
            }
            let mut changed = WorkspaceIndex::new();
            changed.open_document(&uri, &lines.join("\n"));
            done += 1;
            let after = problems(&changed, &uri);
            if after != before {
                broken += 1;
                println!("{file}:{line} `{name}`: {before:?} became {after:?}");
            }
        }
    }
    println!("{done} renamed, {refused} refused, {broken} changed the program");
}
