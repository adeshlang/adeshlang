//! Keeps what the editors offer in step with the compiler.

use als::reference::{FUNCTIONS, KEYWORDS, RESERVED, TYPES};
use std::collections::BTreeMap;
use std::path::Path;

fn root() -> &'static Path {
    Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap()
}

fn read(path: &str) -> String {
    std::fs::read_to_string(root().join(path)).unwrap_or_else(|e| panic!("{path}: {e}"))
}

fn parse_error(source: &str) -> Option<String> {
    let mut lexer = adeshlang::parsing::lexer::Lexer::new(source);
    let tokens = match lexer.tokenize() {
        Ok(tokens) => tokens,
        Err(error) => return Some(error.to_string()),
    };
    adeshlang::parsing::parser::Parser::new(tokens, None)
        .parse_program()
        .err()
        .map(|error| error.to_string())
}

#[test]
fn the_catalog_matches_the_runtime() {
    use adeshlang::execution::language_catalog::{language_catalog, method_candidates};
    let current = language_catalog(&method_candidates(root()).unwrap()).unwrap();
    let current = serde_json::to_string_pretty(&current).unwrap() + "\n";
    assert!(
        current == read("als/data/language_catalog.json"),
        "run `cargo run -p als --example language_catalog`"
    );
}

#[test]
fn every_keyword_is_described_and_exists() {
    let real = adeshlang::parsing::lexer::KEYWORDS;
    let missing: Vec<_> = real
        .iter()
        .filter(|word| !KEYWORDS.iter().any(|(name, _)| name == *word))
        .filter(|word| !TYPES.iter().any(|(name, _)| name == *word))
        .collect();
    let invented: Vec<_> = KEYWORDS
        .iter()
        .map(|(name, _)| name)
        .filter(|word| !real.contains(word))
        .collect();
    assert!(missing.is_empty(), "no description: {missing:?}");
    assert!(invented.is_empty(), "not keywords: {invented:?}");
    assert!(RESERVED.iter().all(|word| real.contains(word)));
}

#[test]
fn every_described_function_exists() {
    let catalog = als::catalog::catalog();
    for (name, ..) in FUNCTIONS {
        assert!(catalog.globals.contains_key(*name), "{name}");
    }
    for spec in als::type_utils::builtin_functions() {
        assert!(catalog.globals.contains_key(spec.name), "{}", spec.name);
    }
}

#[test]
fn every_example_parses() {
    let docs = KEYWORDS
        .iter()
        .map(|(name, doc)| (*name, *doc))
        .chain(FUNCTIONS.iter().map(|(name, _, doc)| (*name, *doc)));
    let mut wrong = Vec::new();
    let mut seen = 0;
    for (name, doc) in docs {
        for block in doc.split("```adesh\n").skip(1) {
            seen += 1;
            let code = block.split("\n```").next().unwrap();
            if let Some(error) = parse_error(code) {
                wrong.push(format!("{name}: {error}\n{code}"));
            }
        }
    }
    assert!(seen > 60, "only {seen} examples were found");
    assert!(wrong.is_empty(), "{}", wrong.join("\n\n"));
}

/// The text a snippet inserts when every placeholder keeps its default.
fn expand(body: &str) -> String {
    let mut out = String::new();
    let mut rest = body;
    while let Some(start) = rest.find("${") {
        out.push_str(&rest[..start]);
        let inner = &rest[start + 2..];
        let end = inner.find('}').expect("placeholder is closed");
        if let Some((_, default)) = inner[..end].split_once(':') {
            out.push_str(default);
        }
        rest = &inner[end + 1..];
    }
    out + rest
}

#[test]
fn every_snippet_parses() {
    let snippets: BTreeMap<String, serde_json::Value> =
        serde_json::from_str(&read("als/data/snippets.json")).unwrap();
    for (name, snippet) in &snippets {
        let lines = snippet["body"].as_array().unwrap();
        let body: Vec<_> = lines.iter().map(|line| line.as_str().unwrap()).collect();
        let code = expand(&body.join("\n"));
        let code = match name.as_str() {
            "Getter" | "Operator" => format!("class C {{\n{code}\n}}"),
            "Arrow function" => format!("let f = {code};"),
            _ => code,
        };
        assert_eq!(parse_error(&code), None, "{name}:\n{code}");
    }
    assert_eq!(
        read("als/data/snippets.json"),
        read("als-vscode/snippets/adesh.json"),
        "copy als/data/snippets.json to als-vscode/snippets/adesh.json"
    );
}

/// The quoted words between the two markers of a keyword list.
fn listed_words(path: &str) -> Vec<String> {
    let text = read(path);
    let list = text
        .split("BEGIN adesh keywords")
        .nth(1)
        .and_then(|rest| rest.split("END adesh keywords").next())
        .unwrap_or_else(|| panic!("{path} has no marked keyword list"));
    let mut words = Vec::new();
    for line in list.lines().skip(1) {
        let quote = if line.contains('"') { '"' } else { '\'' };
        let parts: Vec<_> = line.split(quote).collect();
        // The last part is never inside a closed pair of quotes.
        for quoted in parts[..parts.len() - 1].iter().skip(1).step_by(2) {
            words.extend(quoted.split_whitespace().map(str::to_string));
        }
    }
    words
}

#[test]
fn every_editor_highlights_the_same_words() {
    let keywords = adeshlang::parsing::lexer::KEYWORDS;
    for path in [
        "als-emacs/adesh-mode.el",
        "als-neovim/als.lua",
        "editor/src/highlighter.rs",
        "adesh-studio/apps/desktop/src/editor/languages.ts",
    ] {
        let words = listed_words(path);
        let missing: Vec<_> = keywords
            .iter()
            .filter(|word| !words.iter().any(|listed| listed == *word))
            .collect();
        let invented: Vec<_> = words
            .iter()
            .filter(|word| !keywords.contains(&word.as_str()))
            .filter(|word| !TYPES.iter().any(|(name, _)| name == word))
            .collect();
        assert!(missing.is_empty(), "{path} lacks {missing:?}");
        assert!(invented.is_empty(), "{path} lists {invented:?}");
    }
}

/// Sublime Text reads the VS Code grammar in another file format.
#[test]
fn the_sublime_grammar_is_the_vs_code_grammar() {
    fn rules(value: &serde_json::Value, found: &mut Vec<String>) {
        match value {
            serde_json::Value::Object(map) => {
                for (key, value) in map {
                    match value.as_str() {
                        Some(text) if matches!(key.as_str(), "match" | "begin" | "end") => {
                            found.push(text.to_string());
                        }
                        _ => rules(value, found),
                    }
                }
            }
            serde_json::Value::Array(all) => all.iter().for_each(|value| rules(value, found)),
            _ => {}
        }
    }
    let grammar = serde_json::from_str(&read("als-vscode/syntaxes/adesh.tmLanguage.json")).unwrap();
    let mut found = Vec::new();
    rules(&grammar, &mut found);
    let sublime = read("als-sublime/Adesh.tmLanguage")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&amp;", "&");
    for rule in found {
        assert!(
            sublime.contains(&format!("<string>{rule}</string>")),
            "run `python3 als-sublime/build_syntax.py`: {rule}"
        );
    }
}
