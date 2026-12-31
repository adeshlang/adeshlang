use crate::contracts::{
    AnalysisFinding, AnalysisSummary, CycleInfo, FindingSeverity, FolderAnalysis, GraphEdge,
    GraphEdgeKind, GraphNode, GraphNodeKind, StudioError, StudioResult,
};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::fs;
use std::path::{Component, Path, PathBuf};

const MAX_FILES: usize = 800;
const MAX_FILE_BYTES: u64 = 512 * 1024;
const IGNORED_DIRS: &[&str] = &[
    ".git",
    "node_modules",
    "target",
    ".adesh_cache",
    ".adl",
    "dist",
    "build",
    "__pycache__",
    ".venv",
    ".next",
    ".turbo",
    ".cache",
];

fn is_ignored_dir(name: &str) -> bool {
    IGNORED_DIRS.contains(&name)
}

fn detect_language(path: &Path) -> &'static str {
    match path.extension().and_then(|e| e.to_str()).unwrap_or("").to_ascii_lowercase().as_str() {
        "adesh" => "adesh",
        "adl" => "adl",
        "rs" => "rust",
        "ts" | "mts" | "cts" => "typescript",
        "tsx" => "tsx",
        "js" | "mjs" | "cjs" => "javascript",
        "jsx" => "jsx",
        "svelte" => "svelte",
        "py" => "python",
        "go" => "go",
        "c" | "h" => "c",
        "cpp" | "cc" | "cxx" | "hpp" => "cpp",
        "json" => "json",
        "toml" => "toml",
        "yaml" | "yml" => "yaml",
        "md" => "markdown",
        "css" => "css",
        "html" => "html",
        "sql" => "sql",
        "sh" | "ps1" => "shell",
        _ => "text",
    }
}

fn is_analyzable_source(lang: &str) -> bool {
    matches!(
        lang,
        "adesh" | "rust" | "typescript" | "tsx" | "javascript" | "jsx" | "svelte" | "python" | "go" | "c" | "cpp"
    )
}

fn is_entrypoint(file_name: &str) -> bool {
    let lower = file_name.to_ascii_lowercase();
    matches!(
        lower.as_str(),
        "main.adesh"
            | "lib.adesh"
            | "index.adesh"
            | "app.adesh"
            | "main.rs"
            | "lib.rs"
            | "mod.rs"
            | "build.rs"
            | "index.ts"
            | "index.tsx"
            | "index.js"
            | "index.jsx"
            | "main.ts"
            | "main.tsx"
            | "main.js"
            | "app.svelte"
            | "app.tsx"
            | "app.jsx"
            | "main.py"
            | "__init__.py"
            | "__main__.py"
            | "main.go"
            | "main.c"
            | "main.cpp"
            | "vite.config.ts"
            | "svelte.config.js"
    ) || lower.ends_with(".test.ts")
        || lower.ends_with(".test.js")
        || lower.ends_with("_test.rs")
        || lower.ends_with("_test.go")
        || lower.starts_with("test_")
}

struct ParsedImport {
    specifier: String,
    kind: GraphEdgeKind,
}

struct FileStats {
    total_lines: u32,
    code_lines: u32,
    comment_lines: u32,
    functions: u32,
    types: u32,
    complexity: u32,
    imports: Vec<ParsedImport>,
    exports: Vec<String>,
}

fn count_word_occurrences(line: &str, keyword: &str) -> u32 {
    let mut count = 0;
    let bytes = line.as_bytes();
    let kw = keyword.as_bytes();
    let mut i = 0;
    while i + kw.len() <= bytes.len() {
        if &bytes[i..i + kw.len()] == kw {
            let before_ok = i == 0 || !(bytes[i - 1].is_ascii_alphanumeric() || bytes[i - 1] == b'_');
            let after_idx = i + kw.len();
            let after_ok = after_idx == bytes.len()
                || !(bytes[after_idx].is_ascii_alphanumeric() || bytes[after_idx] == b'_');
            if before_ok && after_ok {
                count += 1;
                i = after_idx;
                continue;
            }
        }
        i += 1;
    }
    count
}

fn extract_quoted(s: &str) -> Option<String> {
    for quote in ['"', '\''] {
        if let Some(start) = s.find(quote) {
            let rest = &s[start + 1..];
            if let Some(end) = rest.find(quote) {
                let value = rest[..end].trim();
                if !value.is_empty() {
                    return Some(value.to_string());
                }
            }
        }
    }
    None
}

fn extract_ident_after(s: &str, keyword: &str) -> Option<String> {
    let idx = s.find(keyword)?;
    let rest = s[idx + keyword.len()..].trim_start();
    let ident: String = rest
        .chars()
        .take_while(|c| c.is_ascii_alphanumeric() || *c == '_')
        .collect();
    if ident.is_empty() { None } else { Some(ident) }
}

fn parse_source(content: &str, lang: &str) -> FileStats {
    let mut total_lines = 0u32;
    let mut code_lines = 0u32;
    let mut comment_lines = 0u32;
    let mut functions = 0u32;
    let mut types = 0u32;
    let mut complexity = 1u32;
    let mut imports = Vec::new();
    let mut exports = Vec::new();
    let mut in_block_comment = false;
    let mut seen_exports = HashSet::new();

    let push_export = |exports: &mut Vec<String>, seen: &mut HashSet<String>, name: String| {
        if seen.insert(name.clone()) && exports.len() < 40 {
            exports.push(name);
        }
    };

    for raw in content.lines() {
        total_lines += 1;
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            continue;
        }
        if in_block_comment {
            comment_lines += 1;
            if trimmed.contains("*/") {
                in_block_comment = false;
            }
            continue;
        }
        if trimmed.starts_with("/*") {
            comment_lines += 1;
            if !trimmed.contains("*/") {
                in_block_comment = true;
            }
            continue;
        }
        if trimmed.starts_with("//") || (lang == "python" && trimmed.starts_with('#')) {
            comment_lines += 1;
            continue;
        }
        code_lines += 1;

        // Complexity estimate
        if is_analyzable_source(lang) {
            for kw in ["if", "else", "for", "while", "match", "case", "catch", "elif", "loop"] {
                complexity += count_word_occurrences(trimmed, kw);
            }
            complexity += trimmed.matches("&&").count() as u32;
            complexity += trimmed.matches("||").count() as u32;
        }

        match lang {
            "adesh" => {
                if trimmed.starts_with("import ") {
                    if let Some(spec) = extract_quoted(trimmed) {
                        imports.push(ParsedImport { specifier: spec, kind: GraphEdgeKind::Import });
                    } else if let Some(rest) = trimmed.strip_prefix("import ") {
                        let spec = rest.trim_end_matches(';').trim();
                        if !spec.is_empty() {
                            imports.push(ParsedImport { specifier: spec.to_string(), kind: GraphEdgeKind::Import });
                        }
                    }
                } else if trimmed.starts_with("use ") {
                    let spec = trimmed.strip_prefix("use ").unwrap_or("").trim_end_matches(';').trim();
                    if !spec.is_empty() {
                        imports.push(ParsedImport { specifier: spec.to_string(), kind: GraphEdgeKind::Import });
                    }
                }
                if trimmed.starts_with("fn ") || trimmed.starts_with("pub fn ") || trimmed.starts_with("export fn ") || trimmed.starts_with("async fn ") {
                    functions += 1;
                }
                if trimmed.starts_with("struct ") || trimmed.starts_with("pub struct ") || trimmed.starts_with("enum ") || trimmed.starts_with("pub enum ") || trimmed.starts_with("trait ") || trimmed.starts_with("class ") {
                    types += 1;
                }
                if trimmed.starts_with("export ") || trimmed.starts_with("pub ") {
                    for kw in ["fn ", "struct ", "enum ", "trait ", "type ", "const ", "let ", "class "] {
                        if let Some(name) = extract_ident_after(trimmed, kw) {
                            push_export(&mut exports, &mut seen_exports, name);
                            break;
                        }
                    }
                }
            }
            "typescript" | "tsx" | "javascript" | "jsx" | "svelte" => {
                if (trimmed.starts_with("import ") && trimmed.contains("from ")) || (trimmed.starts_with("import ") && (trimmed.contains('"') || trimmed.contains('\''))) {
                    if let Some(from_idx) = trimmed.rfind("from ") {
                        if let Some(spec) = extract_quoted(&trimmed[from_idx..]) {
                            imports.push(ParsedImport { specifier: spec, kind: GraphEdgeKind::Import });
                        }
                    } else if let Some(spec) = extract_quoted(trimmed) {
                        imports.push(ParsedImport { specifier: spec, kind: GraphEdgeKind::Import });
                    }
                }
                if trimmed.starts_with("export ") && trimmed.contains("from ") {
                    if let Some(from_idx) = trimmed.rfind("from ") {
                        if let Some(spec) = extract_quoted(&trimmed[from_idx..]) {
                            imports.push(ParsedImport { specifier: spec, kind: GraphEdgeKind::Reexport });
                        }
                    }
                }
                if let Some(req_idx) = trimmed.find("require(") {
                    if let Some(spec) = extract_quoted(&trimmed[req_idx..]) {
                        imports.push(ParsedImport { specifier: spec, kind: GraphEdgeKind::Import });
                    }
                }
                if trimmed.contains("function ") || trimmed.starts_with("async function ") {
                    functions += 1;
                }
                if trimmed.starts_with("class ") || trimmed.starts_with("export class ") || trimmed.starts_with("interface ") || trimmed.starts_with("export interface ") || trimmed.starts_with("type ") || trimmed.starts_with("export type ") || trimmed.starts_with("enum ") || trimmed.starts_with("export enum ") {
                    types += 1;
                }
                if trimmed.starts_with("export ") && !trimmed.contains("from ") {
                    for kw in ["function ", "class ", "interface ", "type ", "enum ", "const ", "let ", "var "] {
                        if let Some(name) = extract_ident_after(trimmed, kw) {
                            push_export(&mut exports, &mut seen_exports, name);
                            break;
                        }
                    }
                }
            }
            "rust" => {
                if let Some(rest) = trimmed.strip_prefix("mod ").or_else(|| trimmed.strip_prefix("pub mod ")) {
                    if !rest.contains('{') {
                        let name = rest.trim_end_matches(';').trim();
                        if !name.is_empty() && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') {
                            imports.push(ParsedImport { specifier: format!("mod::{name}"), kind: GraphEdgeKind::Import });
                            if trimmed.starts_with("pub mod ") {
                                push_export(&mut exports, &mut seen_exports, name.to_string());
                            }
                        }
                    }
                }
                if let Some(rest) = trimmed.strip_prefix("use ").or_else(|| trimmed.strip_prefix("pub use ")) {
                    let is_reexport = trimmed.starts_with("pub use ");
                    let spec = rest.trim_end_matches(';').trim();
                    if spec.starts_with("crate::") || spec.starts_with("super::") || spec.starts_with("self::") {
                        imports.push(ParsedImport {
                            specifier: spec.to_string(),
                            kind: if is_reexport { GraphEdgeKind::Reexport } else { GraphEdgeKind::Import },
                        });
                    } else if let Some(first) = spec.split("::").next() {
                        if !first.is_empty() {
                            imports.push(ParsedImport {
                                specifier: first.trim_start_matches('{').trim().to_string(),
                                kind: if is_reexport { GraphEdgeKind::Reexport } else { GraphEdgeKind::Import },
                            });
                        }
                    }
                }
                if trimmed.starts_with("fn ") || trimmed.starts_with("pub fn ") || trimmed.starts_with("pub async fn ") || trimmed.starts_with("async fn ") || trimmed.starts_with("pub(crate) fn ") {
                    functions += 1;
                }
                if trimmed.starts_with("struct ") || trimmed.starts_with("pub struct ") || trimmed.starts_with("enum ") || trimmed.starts_with("pub enum ") || trimmed.starts_with("trait ") || trimmed.starts_with("pub trait ") || trimmed.starts_with("pub type ") {
                    types += 1;
                }
                if trimmed.starts_with("pub ") {
                    for kw in ["fn ", "struct ", "enum ", "trait ", "type ", "const ", "static "] {
                        if let Some(name) = extract_ident_after(trimmed, kw) {
                            push_export(&mut exports, &mut seen_exports, name);
                            break;
                        }
                    }
                }
            }
            "python" => {
                if let Some(rest) = trimmed.strip_prefix("from ") {
                    if let Some((module, _)) = rest.split_once(" import ") {
                        let spec = module.trim();
                        if !spec.is_empty() {
                            imports.push(ParsedImport { specifier: spec.to_string(), kind: GraphEdgeKind::Import });
                        }
                    }
                } else if let Some(rest) = trimmed.strip_prefix("import ") {
                    let module = rest.split(',').next().unwrap_or("").split(" as ").next().unwrap_or("").trim();
                    if !module.is_empty() {
                        imports.push(ParsedImport { specifier: module.to_string(), kind: GraphEdgeKind::Import });
                    }
                }
                if trimmed.starts_with("def ") || trimmed.starts_with("async def ") {
                    functions += 1;
                    if let Some(name) = extract_ident_after(trimmed, "def ") {
                        if !name.starts_with('_') {
                            push_export(&mut exports, &mut seen_exports, name);
                        }
                    }
                }
                if trimmed.starts_with("class ") {
                    types += 1;
                    if let Some(name) = extract_ident_after(trimmed, "class ") {
                        if !name.starts_with('_') {
                            push_export(&mut exports, &mut seen_exports, name);
                        }
                    }
                }
            }
            "c" | "cpp" => {
                if trimmed.starts_with("#include") {
                    if let Some(spec) = extract_quoted(trimmed) {
                        imports.push(ParsedImport { specifier: spec, kind: GraphEdgeKind::Import });
                    }
                }
            }
            _ => {}
        }
    }

    FileStats {
        total_lines,
        code_lines,
        comment_lines,
        functions,
        types,
        complexity,
        imports,
        exports,
    }
}

fn normalize_rel(path: &Path) -> String {
    let mut parts = Vec::new();
    for comp in path.components() {
        match comp {
            Component::Normal(s) => parts.push(s.to_string_lossy().to_string()),
            Component::ParentDir => { parts.pop(); }
            Component::CurDir => {}
            _ => {}
        }
    }
    parts.join("/")
}

fn resolve_import(from_rel: &str, specifier: &str, lang: &str, file_ids: &HashSet<String>) -> Option<(String, bool)> {
    let from_dir = Path::new(from_rel).parent().unwrap_or(Path::new(""));
    let mut candidates = Vec::new();

    if lang == "rust" && specifier.starts_with("mod::") {
        let name = &specifier[5..];
        let base = if from_rel.ends_with("/mod.rs") || from_rel == "mod.rs" || from_rel.ends_with("/lib.rs") || from_rel == "lib.rs" || from_rel.ends_with("/main.rs") || from_rel == "main.rs" {
            from_dir.to_path_buf()
        } else {
            Path::new(from_rel).with_extension("")
        };
        candidates.push(normalize_rel(&base.join(format!("{name}.rs"))));
        candidates.push(normalize_rel(&base.join(name).join("mod.rs")));
        for c in candidates {
            if file_ids.contains(&c) {
                return Some((c, true));
            }
        }
        return Some((format!("ext:{specifier}"), false));
    }

    if lang == "rust" && (specifier.starts_with("crate::") || specifier.starts_with("super::") || specifier.starts_with("self::")) {
        let segments: Vec<&str> = specifier
            .split("::")
            .map(|s| s.trim_start_matches('{').trim())
            .take_while(|s| !s.is_empty() && s.chars().all(|c| c.is_ascii_alphanumeric() || c == '_'))
            .collect();
        let mut base = if specifier.starts_with("crate::") {
            PathBuf::new()
        } else if specifier.starts_with("super::") {
            from_dir.parent().unwrap_or(Path::new("")).to_path_buf()
        } else {
            from_dir.to_path_buf()
        };
        let skip = 1;
        for seg in segments.iter().skip(skip) {
            base.push(seg);
            let f1 = normalize_rel(&base.with_extension("rs"));
            let f2 = normalize_rel(&base.join("mod.rs"));
            if file_ids.contains(&f1) {
                return Some((f1, true));
            }
            if file_ids.contains(&f2) {
                return Some((f2, true));
            }
        }
        // Check src/ prefix if analyzing workspace root
        let mut src_base = PathBuf::from("src");
        for seg in segments.iter().skip(skip) {
            src_base.push(seg);
            let f1 = normalize_rel(&src_base.with_extension("rs"));
            let f2 = normalize_rel(&src_base.join("mod.rs"));
            if file_ids.contains(&f1) {
                return Some((f1, true));
            }
            if file_ids.contains(&f2) {
                return Some((f2, true));
            }
        }
        return None;
    }

    if specifier.starts_with("./") || specifier.starts_with("../") || (lang == "c" || lang == "cpp") {
        let base = from_dir.join(specifier);
        let base_str = normalize_rel(&base);
        candidates.push(base_str.clone());
        for ext in ["adesh", "ts", "tsx", "js", "jsx", "mjs", "svelte", "rs", "py", "h", "hpp", "c", "cpp"] {
            candidates.push(format!("{base_str}.{ext}"));
        }
        for idx in ["index.ts", "index.tsx", "index.js", "index.jsx", "mod.rs", "index.adesh", "__init__.py"] {
            candidates.push(format!("{base_str}/{idx}"));
        }
        for c in candidates {
            if file_ids.contains(&c) {
                return Some((c, true));
            }
        }
        return None; // unresolved local import!
    }

    // Adesh relative-style module imports without leading ./
    if lang == "adesh" && (specifier.contains('/') || specifier.ends_with(".adesh") || !specifier.contains("::")) {
        let base = from_dir.join(specifier);
        let b1 = normalize_rel(&base);
        let b2 = normalize_rel(&Path::new(specifier));
        for prefix in [b1, b2] {
            if file_ids.contains(&prefix) {
                return Some((prefix, true));
            }
            let with_ext = format!("{prefix}.adesh");
            if file_ids.contains(&with_ext) {
                return Some((with_ext, true));
            }
        }
    }

    // Python relative imports
    if lang == "python" && specifier.starts_with('.') {
        let dots = specifier.chars().take_while(|&c| c == '.').count();
        let rest = &specifier[dots..];
        let mut base = from_dir.to_path_buf();
        for _ in 1..dots {
            base = base.parent().unwrap_or(Path::new("")).to_path_buf();
        }
        if !rest.is_empty() {
            for seg in rest.split('.') {
                base.push(seg);
            }
        }
        let f1 = normalize_rel(&base.with_extension("py"));
        let f2 = normalize_rel(&base.join("__init__.py"));
        if file_ids.contains(&f1) {
            return Some((f1, true));
        }
        if file_ids.contains(&f2) {
            return Some((f2, true));
        }
        return None;
    }

    // External package / stdlib dependency
    let pkg = specifier.split('/').next().unwrap_or(specifier);
    let label = if specifier.starts_with('@') {
        specifier.split('/').take(2).collect::<Vec<_>>().join("/")
    } else {
        pkg.split("::").next().unwrap_or(pkg).to_string()
    };
    if label.is_empty() {
        return None;
    }
    Some((format!("ext:{label}"), false))
}

fn find_cycles(nodes: &[String], adj: &HashMap<String, Vec<String>>) -> Vec<Vec<String>> {
    struct Tarjan<'a> {
        index: usize,
        indices: HashMap<&'a str, usize>,
        lowlink: HashMap<&'a str, usize>,
        stack: Vec<&'a str>,
        on_stack: HashSet<&'a str>,
        sccs: Vec<Vec<String>>,
        adj: &'a HashMap<String, Vec<String>>,
    }

    impl<'a> Tarjan<'a> {
        fn visit(&mut self, v: &'a str) {
            self.indices.insert(v, self.index);
            self.lowlink.insert(v, self.index);
            self.index += 1;
            self.stack.push(v);
            self.on_stack.insert(v);

            if let Some(neighbors) = self.adj.get(v) {
                for w in neighbors {
                    if !self.indices.contains_key(w.as_str()) {
                        self.visit(w.as_str());
                        let lw = self.lowlink[w.as_str()];
                        if let Some(lv) = self.lowlink.get_mut(v) {
                            *lv = (*lv).min(lw);
                        }
                    } else if self.on_stack.contains(w.as_str()) {
                        let iw = self.indices[w.as_str()];
                        if let Some(lv) = self.lowlink.get_mut(v) {
                            *lv = (*lv).min(iw);
                        }
                    }
                }
            }

            if self.lowlink[v] == self.indices[v] {
                let mut comp = Vec::new();
                while let Some(w) = self.stack.pop() {
                    self.on_stack.remove(w);
                    comp.push(w.to_string());
                    if w == v {
                        break;
                    }
                }
                if comp.len() > 1 {
                    comp.sort();
                    self.sccs.push(comp);
                } else if comp.len() == 1 {
                    let only = &comp[0];
                    if self.adj.get(only).is_some_and(|n| n.iter().any(|t| t == only)) {
                        self.sccs.push(comp);
                    }
                }
            }
        }
    }

    let mut t = Tarjan {
        index: 0,
        indices: HashMap::new(),
        lowlink: HashMap::new(),
        stack: Vec::new(),
        on_stack: HashSet::new(),
        sccs: Vec::new(),
        adj,
    };
    for node in nodes {
        if !t.indices.contains_key(node.as_str()) {
            t.visit(node.as_str());
        }
    }
    t.sccs
}

fn walk_dir(
    root: &Path,
    dir: &Path,
    depth: u32,
    dirs: &mut Vec<(String, u32)>,
    files: &mut Vec<(String, PathBuf, u32, u64)>,
    truncated: &mut bool,
) -> StudioResult<()> {
    let entries = match fs::read_dir(dir) {
        Ok(e) => e,
        Err(err) => return Err(StudioError::from(err)),
    };
    let mut items = Vec::new();
    for entry in entries.flatten() {
        items.push(entry);
    }
    items.sort_by_key(|e| e.file_name());

    for entry in items {
        let name = entry.file_name().to_string_lossy().to_string();
        let meta = match entry.metadata() {
            Ok(m) => m,
            Err(_) => continue,
        };
        if meta.file_type().is_symlink() {
            continue;
        }
        let path = entry.path();
        let rel = normalize_rel(path.strip_prefix(root).unwrap_or(&path));
        if meta.is_dir() {
            if is_ignored_dir(&name) || depth > 12 {
                continue;
            }
            dirs.push((rel, depth));
            walk_dir(root, &path, depth + 1, dirs, files, truncated)?;
        } else if meta.is_file() {
            if files.len() >= MAX_FILES {
                *truncated = true;
                return Ok(());
            }
            files.push((rel, path, depth, meta.len()));
        }
    }
    Ok(())
}

pub fn analyze_folder(abs_dir: &Path, display_folder: &str) -> StudioResult<FolderAnalysis> {
    if !abs_dir.is_dir() {
        return Err(StudioError::new("invalid_request", "Selected path is not a folder."));
    }
    let mut dirs = Vec::new();
    let mut files = Vec::new();
    let mut truncated = false;
    walk_dir(abs_dir, abs_dir, 1, &mut dirs, &mut files, &mut truncated)?;

    let root_label = if display_folder.is_empty() {
        abs_dir.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_else(|| "root".into())
    } else {
        Path::new(display_folder).file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_else(|| display_folder.into())
    };

    let mut nodes: BTreeMap<String, GraphNode> = BTreeMap::new();
    let mut edges: Vec<GraphEdge> = Vec::new();
    let mut findings: Vec<AnalysisFinding> = Vec::new();

    nodes.insert(
        "dir:.".into(),
        GraphNode {
            id: "dir:.".into(),
            label: root_label,
            path: display_folder.to_string(),
            parent: None,
            kind: GraphNodeKind::Dir,
            depth: 0,
            language: "folder".into(),
            lines: 0,
            code_lines: 0,
            comment_lines: 0,
            bytes: 0,
            functions: 0,
            types: 0,
            complexity: 0,
            imports_count: 0,
            exports_count: 0,
            fan_in: 0,
            fan_out: 0,
            exports: Vec::new(),
            in_cycle: false,
            is_orphan: false,
        },
    );

    for (rel, depth) in &dirs {
        let parent_rel = Path::new(rel).parent().map(normalize_rel).unwrap_or_default();
        let parent_id = if parent_rel.is_empty() { "dir:.".into() } else { format!("dir:{parent_rel}") };
        let id = format!("dir:{rel}");
        let label = Path::new(rel).file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_else(|| rel.clone());
        let full_path = if display_folder.is_empty() { rel.clone() } else { format!("{display_folder}/{rel}") };
        nodes.insert(
            id.clone(),
            GraphNode {
                id: id.clone(),
                label,
                path: full_path,
                parent: Some(parent_id.clone()),
                kind: GraphNodeKind::Dir,
                depth: *depth,
                language: "folder".into(),
                lines: 0,
                code_lines: 0,
                comment_lines: 0,
                bytes: 0,
                functions: 0,
                types: 0,
                complexity: 0,
                imports_count: 0,
                exports_count: 0,
                fan_in: 0,
                fan_out: 0,
                exports: Vec::new(),
                in_cycle: false,
                is_orphan: false,
            },
        );
        edges.push(GraphEdge {
            from: parent_id,
            to: id,
            kind: GraphEdgeKind::Contains,
            specifier: String::new(),
            resolved: true,
            in_cycle: false,
        });
    }

    let file_id_set: HashSet<String> = files.iter().map(|(rel, _, _, _)| rel.clone()).collect();
    let mut parsed_files: Vec<(String, String, FileStats)> = Vec::new();
    let mut total_lines = 0u32;
    let mut total_code_lines = 0u32;

    for (rel, path, depth, bytes) in &files {
        let lang = detect_language(path).to_string();
        let parent_rel = Path::new(rel).parent().map(normalize_rel).unwrap_or_default();
        let parent_id = if parent_rel.is_empty() { "dir:.".into() } else { format!("dir:{parent_rel}") };
        let label = Path::new(rel).file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_else(|| rel.clone());
        let full_path = if display_folder.is_empty() { rel.clone() } else { format!("{display_folder}/{rel}") };

        let stats = if *bytes <= MAX_FILE_BYTES && lang != "text" {
            match fs::read_to_string(path) {
                Ok(content) => parse_source(&content, &lang),
                Err(_) => FileStats { total_lines: 0, code_lines: 0, comment_lines: 0, functions: 0, types: 0, complexity: 0, imports: Vec::new(), exports: Vec::new() },
            }
        } else {
            FileStats { total_lines: 0, code_lines: 0, comment_lines: 0, functions: 0, types: 0, complexity: 0, imports: Vec::new(), exports: Vec::new() }
        };

        total_lines += stats.total_lines;
        total_code_lines += stats.code_lines;

        nodes.insert(
            rel.clone(),
            GraphNode {
                id: rel.clone(),
                label,
                path: full_path,
                parent: Some(parent_id.clone()),
                kind: GraphNodeKind::File,
                depth: *depth,
                language: lang.clone(),
                lines: stats.total_lines,
                code_lines: stats.code_lines,
                comment_lines: stats.comment_lines,
                bytes: *bytes,
                functions: stats.functions,
                types: stats.types,
                complexity: stats.complexity,
                imports_count: stats.imports.len() as u32,
                exports_count: stats.exports.len() as u32,
                fan_in: 0,
                fan_out: 0,
                exports: stats.exports.clone(),
                in_cycle: false,
                is_orphan: false,
            },
        );
        edges.push(GraphEdge {
            from: parent_id,
            to: rel.clone(),
            kind: GraphEdgeKind::Contains,
            specifier: String::new(),
            resolved: true,
            in_cycle: false,
        });
        parsed_files.push((rel.clone(), lang, stats));
    }

    let mut internal_adj: HashMap<String, Vec<String>> = HashMap::new();
    let mut seen_edges: HashSet<(String, String, u8)> = HashSet::new();
    let mut internal_edges = 0u32;
    let mut external_edges = 0u32;
    let mut unresolved_count = 0u32;

    for (rel, lang, stats) in &parsed_files {
        for imp in &stats.imports {
            match resolve_import(rel, &imp.specifier, lang, &file_id_set) {
                Some((target, is_internal)) => {
                    let kind_code = match imp.kind { GraphEdgeKind::Reexport => 2, _ => 1 };
                    if !seen_edges.insert((rel.clone(), target.clone(), kind_code)) {
                        continue;
                    }
                    if is_internal {
                        internal_edges += 1;
                        internal_adj.entry(rel.clone()).or_default().push(target.clone());
                        if let Some(n) = nodes.get_mut(rel) { n.fan_out += 1; }
                        if let Some(n) = nodes.get_mut(&target) { n.fan_in += 1; }
                    } else {
                        external_edges += 1;
                        if !nodes.contains_key(&target) {
                            let label = target.strip_prefix("ext:").unwrap_or(&target).to_string();
                            nodes.insert(
                                target.clone(),
                                GraphNode {
                                    id: target.clone(),
                                    label,
                                    path: target.clone(),
                                    parent: None,
                                    kind: GraphNodeKind::External,
                                    depth: 1,
                                    language: "external".into(),
                                    lines: 0,
                                    code_lines: 0,
                                    comment_lines: 0,
                                    bytes: 0,
                                    functions: 0,
                                    types: 0,
                                    complexity: 0,
                                    imports_count: 0,
                                    exports_count: 0,
                                    fan_in: 0,
                                    fan_out: 0,
                                    exports: Vec::new(),
                                    in_cycle: false,
                                    is_orphan: false,
                                },
                            );
                        }
                        if let Some(n) = nodes.get_mut(&target) { n.fan_in += 1; }
                    }
                    edges.push(GraphEdge {
                        from: rel.clone(),
                        to: target,
                        kind: imp.kind,
                        specifier: imp.specifier.clone(),
                        resolved: true,
                        in_cycle: false,
                    });
                }
                None => {
                    unresolved_count += 1;
                    let full_path = nodes.get(rel).map(|n| n.path.clone()).unwrap_or_else(|| rel.clone());
                    findings.push(AnalysisFinding {
                        severity: FindingSeverity::Warning,
                        category: "Unresolved Import".into(),
                        path: full_path,
                        message: format!("Could not resolve local import '{}'", imp.specifier),
                        detail: Some(format!("Imported from {rel}")),
                    });
                }
            }
        }
    }

    // Cycle detection (Tarjan SCC)
    let file_keys: Vec<String> = parsed_files.iter().map(|(r, _, _)| r.clone()).collect();
    let sccs = find_cycles(&file_keys, &internal_adj);
    let mut cycle_nodes: BTreeSet<String> = BTreeSet::new();
    let mut cycles = Vec::new();
    for comp in sccs {
        let comp_set: HashSet<&str> = comp.iter().map(|s| s.as_str()).collect();
        for id in &comp {
            cycle_nodes.insert(id.clone());
            if let Some(n) = nodes.get_mut(id) { n.in_cycle = true; }
        }
        for edge in &mut edges {
            if edge.kind != GraphEdgeKind::Contains && comp_set.contains(edge.from.as_str()) && comp_set.contains(edge.to.as_str()) {
                edge.in_cycle = true;
            }
        }
        let first_path = nodes.get(&comp[0]).map(|n| n.path.clone()).unwrap_or_else(|| comp[0].clone());
        findings.push(AnalysisFinding {
            severity: FindingSeverity::Error,
            category: "Circular Dependency".into(),
            path: first_path,
            message: format!("Cycle involving {} modules", comp.len()),
            detail: Some(comp.join(" → ")),
        });
        cycles.push(CycleInfo { nodes: comp });
    }

    // Orphan, complexity, large-file, and god-module findings
    let mut orphan_count = 0u32;
    let mut complexity_sum = 0u32;
    let mut source_count = 0u32;
    for (rel, lang, _) in &parsed_files {
        if !is_analyzable_source(lang) {
            continue;
        }
        source_count += 1;
        let (path, label, lines, complexity, fan_in, fan_out) = match nodes.get(rel) {
            Some(n) => (n.path.clone(), n.label.clone(), n.lines, n.complexity, n.fan_in, n.fan_out),
            None => continue,
        };
        complexity_sum += complexity;
        if fan_in == 0 && !is_entrypoint(&label) && !cycle_nodes.contains(rel) {
            orphan_count += 1;
            if let Some(n) = nodes.get_mut(rel) { n.is_orphan = true; }
            findings.push(AnalysisFinding {
                severity: FindingSeverity::Info,
                category: "Orphan Module".into(),
                path: path.clone(),
                message: format!("{label} has no incoming imports inside this folder"),
                detail: Some("May be an entrypoint, dynamically loaded, or unused.".into()),
            });
        }
        if complexity >= 25 {
            findings.push(AnalysisFinding {
                severity: FindingSeverity::Warning,
                category: "High Complexity".into(),
                path: path.clone(),
                message: format!("{label} has estimated cyclomatic complexity {complexity}"),
                detail: Some("Consider splitting branching logic into smaller helpers.".into()),
            });
        }
        if lines >= 400 {
            findings.push(AnalysisFinding {
                severity: FindingSeverity::Info,
                category: "Large File".into(),
                path: path.clone(),
                message: format!("{label} is {lines} lines long"),
                detail: None,
            });
        }
        if fan_out >= 10 {
            findings.push(AnalysisFinding {
                severity: FindingSeverity::Warning,
                category: "High Fan-Out".into(),
                path,
                message: format!("{label} depends on {fan_out} internal modules"),
                detail: Some("High coupling makes changes ripple further.".into()),
            });
        }
    }

    findings.sort_by_key(|f| match f.severity {
        FindingSeverity::Error => 0,
        FindingSeverity::Warning => 1,
        FindingSeverity::Info => 2,
    });

    let summary = AnalysisSummary {
        total_files: files.len() as u32,
        total_dirs: dirs.len() as u32,
        total_lines,
        total_code_lines,
        internal_edges,
        external_edges,
        cycle_count: cycles.len() as u32,
        orphan_count,
        unresolved_count,
        avg_complexity: if source_count > 0 { (complexity_sum as f64 / source_count as f64 * 10.0).round() / 10.0 } else { 0.0 },
        truncated,
    };

    Ok(FolderAnalysis {
        folder: display_folder.to_string(),
        nodes: nodes.into_values().collect(),
        edges,
        cycles,
        findings,
        summary,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn temp_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "adesh_studio_analysis_{name}_{}",
            SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos()
        ));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn analyzes_tree_imports_cycles_orphans_and_unresolved() {
        let root = temp_dir("cycles");
        fs::create_dir_all(root.join("sub")).unwrap();
        fs::write(root.join("main.ts"), "import { a } from './a';\nimport { ext } from 'lodash';\nimport { miss } from './missing';\nexport function run() { if (a) return ext; }\n").unwrap();
        fs::write(root.join("a.ts"), "import { b } from './sub/b';\nexport const a = b;\n").unwrap();
        fs::write(root.join("sub/b.ts"), "import { a } from '../a';\nexport const b = 1;\n").unwrap();
        fs::write(root.join("unused.ts"), "export function helper() { return 42; }\n").unwrap();

        let report = analyze_folder(&root, "src").unwrap();
        let _ = fs::remove_dir_all(&root);

        assert_eq!(report.summary.total_files, 4);
        assert_eq!(report.summary.total_dirs, 1);
        assert_eq!(report.summary.cycle_count, 1);
        assert_eq!(report.summary.orphan_count, 1);
        assert_eq!(report.summary.unresolved_count, 1);
        assert_eq!(report.summary.external_edges, 1);
        assert!(report.nodes.iter().any(|n| n.id == "a.ts" && n.in_cycle));
        assert!(report.nodes.iter().any(|n| n.id == "sub/b.ts" && n.in_cycle));
        assert!(report.nodes.iter().any(|n| n.id == "unused.ts" && n.is_orphan));
        assert!(report.nodes.iter().any(|n| n.id == "ext:lodash" && n.kind == GraphNodeKind::External));
    }

    #[test]
    fn analyzes_adesh_and_rust_modules() {
        let root = temp_dir("adesh");
        fs::write(root.join("main.adesh"), "import \"./util.adesh\";\nexport fn greet() { return true; }\n").unwrap();
        fs::write(root.join("util.adesh"), "pub fn helper() { return 1; }\n").unwrap();
        let report = analyze_folder(&root, "").unwrap();
        let _ = fs::remove_dir_all(&root);

        assert_eq!(report.summary.internal_edges, 1);
        let util = report.nodes.iter().find(|n| n.id == "util.adesh").unwrap();
        assert_eq!(util.fan_in, 1);
        assert!(util.exports.contains(&"helper".to_string()));
    }
}
