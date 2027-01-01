//! What each name in a file refers to, for references, highlights and rename.
//!
//! Works on tokens rather than the syntax tree, because type annotations are
//! plain text there and declarations do not record where their name stands.
//! Every block is a scope, as at run time; order within one is ignored.

use crate::catalog::catalog;
use crate::document::Document;
use crate::type_utils::{is_valid_identifier, resolve_expression_chain_type};
use crate::uri_compat::Url;
use crate::workspace::WorkspaceIndex;
use adeshlang::parsing::ast::TokenKind;
use adeshlang::parsing::lexer::Lexer;
use adeshlang::semantics::SemanticIndex;
use adeshlang::typesystem::checker::Ty;
use lsp_types::{Location, Position, Range, TextEdit, WorkspaceEdit};
use std::collections::{HashMap, HashSet};

struct Tok {
    kind: TokenKind,
    text: String,
    /// 1-based line and byte column.
    line: usize,
    col: usize,
}

#[derive(Clone)]
enum DeclKind {
    Variable,
    Function,
    Type,
    /// A function of a C library, whose name is not ours to change.
    Foreign,
    /// `import { name } from "path"`
    ImportedName(String),
    /// `import path;`, `import "path" as name;`
    ImportedFile(String),
}

struct Decl {
    token: usize,
    name: String,
    /// The tokens that can see it.
    scope: (usize, usize),
    kind: DeclKind,
}

struct TypeBody {
    name: String,
    kind: TokenKind,
    supers: Vec<String>,
    /// Name tokens of its fields, methods and variants.
    members: Vec<usize>,
}

/// The names of one file.
pub struct FileNames {
    tokens: Vec<Tok>,
    lines: Vec<String>,
    /// For each opening bracket its closing one, and the reverse.
    pairs: HashMap<usize, usize>,
    /// For each token the bracket around it.
    parents: Vec<Option<usize>>,
    decls: Vec<Decl>,
    types: Vec<TypeBody>,
    member_owner: HashMap<usize, usize>,
    /// `import "./models";` makes `models` known without writing the name.
    implicit_files: HashMap<String, String>,
    by_name: HashMap<String, Vec<usize>>,
}

/// What a name refers to.
#[derive(Clone, PartialEq, Eq, Hash, Debug)]
enum Symbol {
    /// Declared in a scope of a file.
    Scoped(Url, (usize, usize)),
    /// A member of the type of that name in that file.
    Member(Url, String),
    /// A name from a module that is not a file of this workspace.
    External(String),
    /// A member of something whose type is not known.
    UnknownMember,
    /// A key of an object without a type name.
    Key,
    Undeclared,
}

fn byte_offset(line_starts: &[usize], line: usize, col: usize) -> usize {
    line_starts
        .get(line.saturating_sub(1))
        .copied()
        .unwrap_or(0)
        + col.saturating_sub(1)
}

/// Where the template that opens at `start` ends, and its `${…}` parts.
fn scan_template(source: &[u8], start: usize) -> Option<(usize, Vec<(usize, usize)>)> {
    let mut i = start + 1;
    let mut parts = Vec::new();
    while i < source.len() {
        match source[i] {
            b'\\' => i += 2,
            b'`' => return Some((i, parts)),
            b'$' if source.get(i + 1) == Some(&b'{') => {
                let from = i + 2;
                let mut depth = 1;
                let mut quote = None;
                i = from;
                while i < source.len() && depth > 0 {
                    match (quote, source[i]) {
                        (_, b'\\') => i += 1,
                        (Some(q), c) if c == q => quote = None,
                        (Some(_), _) => {}
                        (None, c @ (b'"' | b'\'')) => quote = Some(c),
                        (None, b'{') => depth += 1,
                        (None, b'}') => depth -= 1,
                        _ => {}
                    }
                    i += 1;
                }
                parts.push((from, i.saturating_sub(1)));
            }
            _ => i += 1,
        }
    }
    None
}

impl FileNames {
    pub fn new(index: &SemanticIndex) -> Self {
        let source = index.source.as_str();
        let mut line_starts = vec![0];
        line_starts.extend(source.match_indices('\n').map(|(i, _)| i + 1));
        let line_of = |offset: usize| line_starts.partition_point(|&start| start <= offset);

        let mut tokens = Vec::new();
        for token in &index.tokens {
            match token.kind {
                TokenKind::DocComment | TokenKind::Eof => {}
                TokenKind::Template => {
                    // A template over several lines has the line it ends on.
                    let found = (1..=token.line).rev().find_map(|line| {
                        let start = byte_offset(&line_starts, line, token.col);
                        let opens = source.as_bytes().get(start) == Some(&b'`');
                        let (end, parts) =
                            opens.then(|| scan_template(source.as_bytes(), start))??;
                        (line_of(end) == token.line).then_some((line, parts))
                    });
                    let bracket = |kind, line| Tok {
                        kind,
                        text: String::new(),
                        line,
                        col: token.col,
                    };
                    let (line, parts) = found.unwrap_or((token.line, Vec::new()));
                    tokens.push(bracket(TokenKind::LeftParen, line));
                    for (from, to) in parts {
                        let Some(Ok(inner)) = source
                            .get(from..to)
                            .map(|s| Lexer::new(s).tokenize().map_err(drop))
                        else {
                            continue;
                        };
                        let first = line_of(from);
                        let indent = from - line_starts[first - 1];
                        tokens.push(bracket(TokenKind::LeftParen, line));
                        for t in inner {
                            if t.kind != TokenKind::Eof {
                                tokens.push(Tok {
                                    kind: t.kind,
                                    text: t.lexeme,
                                    line: first + t.line - 1,
                                    col: t.col + if t.line == 1 { indent } else { 0 },
                                });
                            }
                        }
                        tokens.push(bracket(TokenKind::RightParen, line));
                    }
                    tokens.push(bracket(TokenKind::RightParen, line));
                }
                _ => tokens.push(Tok {
                    kind: token.kind,
                    text: token.lexeme.clone(),
                    line: token.line,
                    col: token.col,
                }),
            }
        }

        let mut names = Self {
            tokens,
            lines: source.lines().map(str::to_string).collect(),
            pairs: HashMap::new(),
            parents: Vec::new(),
            decls: Vec::new(),
            types: Vec::new(),
            member_owner: HashMap::new(),
            implicit_files: HashMap::new(),
            by_name: HashMap::new(),
        };
        names.match_brackets();
        names.find_types();
        names.find_declarations();
        for (i, token) in names.tokens.iter().enumerate() {
            if token.kind == TokenKind::Identifier {
                names.by_name.entry(token.text.clone()).or_default().push(i);
            }
        }
        names
    }

    fn kind(&self, i: usize) -> Option<TokenKind> {
        self.tokens.get(i).map(|t| t.kind)
    }

    fn before(&self, i: usize) -> Option<TokenKind> {
        i.checked_sub(1).and_then(|k| self.kind(k))
    }

    fn is_name(&self, i: usize) -> bool {
        self.kind(i) == Some(TokenKind::Identifier)
    }

    fn close(&self, open: usize) -> usize {
        let end = self.tokens.len();
        self.pairs.get(&open).copied().unwrap_or(end)
    }

    fn match_brackets(&mut self) {
        let mut open = Vec::new();
        for i in 0..self.tokens.len() {
            match self.tokens[i].kind {
                TokenKind::LeftParen
                | TokenKind::LeftBrace
                | TokenKind::LeftBracket
                | TokenKind::HashBracket => {
                    self.parents.push(open.last().copied());
                    open.push(i);
                }
                TokenKind::RightParen | TokenKind::RightBrace | TokenKind::RightBracket => {
                    if let Some(start) = open.pop() {
                        self.pairs.insert(start, i);
                        self.pairs.insert(i, start);
                    }
                    self.parents.push(open.last().copied());
                }
                _ => self.parents.push(open.last().copied()),
            }
        }
    }

    /// The next token of `kind` after `i` that is not inside other brackets,
    /// unless a `;` comes first.
    fn ahead(&self, mut i: usize, kind: TokenKind) -> Option<usize> {
        while let Some(found) = self.kind(i) {
            if found == kind {
                return Some(i);
            }
            match found {
                TokenKind::Semicolon | TokenKind::RightBrace => return None,
                TokenKind::LeftParen
                | TokenKind::LeftBrace
                | TokenKind::LeftBracket
                | TokenKind::HashBracket => i = self.close(i),
                _ => {}
            }
            i += 1;
        }
        None
    }

    fn find_types(&mut self) {
        for i in 0..self.tokens.len() {
            let kind = self.tokens[i].kind;
            if !matches!(
                kind,
                TokenKind::Class
                    | TokenKind::Struct
                    | TokenKind::Enum
                    | TokenKind::Interface
                    | TokenKind::Extend
            ) || self.before(i) == Some(TokenKind::Dot)
            {
                continue;
            }
            let Some(open) = self.ahead(i + 1, TokenKind::LeftBrace) else {
                continue;
            };
            // `extend T`, `extend on T`, `extend Name on T`
            let name = if kind == TokenKind::Extend {
                (i + 1..open)
                    .find(|&k| self.before(k) == Some(TokenKind::On))
                    .unwrap_or(i + 1)
            } else {
                i + 1
            };
            if !self.is_name(name) {
                continue;
            }
            let heritage = (i + 1..open).find(|&k| {
                matches!(
                    self.tokens[k].kind,
                    TokenKind::Extends | TokenKind::Implements
                )
            });
            let supers = heritage.map_or(Vec::new(), |from| {
                (from..open)
                    .filter(|&k| {
                        self.is_name(k)
                            && matches!(
                                self.before(k),
                                Some(TokenKind::Extends | TokenKind::Implements | TokenKind::Comma)
                            )
                    })
                    .map(|k| self.tokens[k].text.clone())
                    .collect()
            });
            let members = self.body_members(open);
            for &member in &members {
                self.member_owner.insert(member, self.types.len());
            }
            self.types.push(TypeBody {
                name: self.tokens[name].text.clone(),
                kind,
                supers,
                members,
            });
        }
    }

    fn body_members(&self, open: usize) -> Vec<usize> {
        let end = self.close(open);
        let mut members = Vec::new();
        let mut i = open + 1;
        let mut in_value = false;
        while i < end {
            let token = &self.tokens[i];
            match token.kind {
                TokenKind::LeftParen
                | TokenKind::LeftBrace
                | TokenKind::LeftBracket
                | TokenKind::HashBracket => {
                    let braces = token.kind == TokenKind::LeftBrace;
                    i = self.close(i);
                    in_value &= !braces;
                }
                TokenKind::Equal => in_value = true,
                TokenKind::Semicolon | TokenKind::Comma => in_value = false,
                TokenKind::Identifier => {
                    let new_line = self.tokens[i - 1].line != token.line;
                    let starts = new_line && !in_value
                        || matches!(
                            self.before(i),
                            Some(
                                TokenKind::LeftBrace
                                    | TokenKind::RightBrace
                                    | TokenKind::Comma
                                    | TokenKind::Semicolon
                                    | TokenKind::Static
                                    | TokenKind::Readonly
                                    | TokenKind::Private
                                    | TokenKind::Public
                                    | TokenKind::Protected
                                    | TokenKind::Abstract
                                    | TokenKind::Async
                                    | TokenKind::Fn
                                    | TokenKind::Let
                                    | TokenKind::Const
                                    | TokenKind::Get
                                    | TokenKind::Set
                            )
                        );
                    let named = matches!(
                        self.kind(i + 1),
                        Some(
                            TokenKind::Colon
                                | TokenKind::LeftParen
                                | TokenKind::Less
                                | TokenKind::Equal
                                | TokenKind::Semicolon
                                | TokenKind::Comma
                                | TokenKind::RightBrace
                                | TokenKind::Question
                        )
                    ) || self
                        .tokens
                        .get(i + 1)
                        .is_some_and(|next| next.line != token.line);
                    if starts && named && self.before(i) != Some(TokenKind::At) {
                        members.push(i);
                    }
                }
                _ => {}
            }
            i += 1;
        }
        members
    }

    fn whole_file(&self) -> (usize, usize) {
        (0, self.tokens.len())
    }

    /// The block around token `i`.
    fn block(&self, i: usize) -> (usize, usize) {
        let mut around = self.parents[i];
        while let Some(open) = around {
            if self.tokens[open].kind == TokenKind::LeftBrace {
                return (open, self.close(open));
            }
            around = self.parents[open];
        }
        self.whole_file()
    }

    /// The end of the statement or expression that starts at `i`.
    fn end_of(&self, mut i: usize) -> usize {
        if self.kind(i) == Some(TokenKind::LeftBrace) {
            return self.close(i);
        }
        while let Some(kind) = self.kind(i) {
            match kind {
                TokenKind::Semicolon | TokenKind::Comma => return i,
                TokenKind::RightParen | TokenKind::RightBrace | TokenKind::RightBracket => {
                    return i
                }
                TokenKind::LeftBrace => {
                    let end = self.close(i);
                    // `if (x) { … }` as the body of a loop ends here.
                    if self.kind(end + 1) != Some(TokenKind::Else) {
                        return end;
                    }
                    i = end;
                }
                TokenKind::LeftParen | TokenKind::LeftBracket => i = self.close(i),
                _ => {}
            }
            i += 1;
        }
        i
    }

    fn declare(&mut self, token: usize, scope: (usize, usize), kind: DeclKind) {
        if self.is_name(token) {
            self.decls.push(Decl {
                token,
                name: self.tokens[token].text.clone(),
                scope,
                kind,
            });
        }
    }

    /// Declares the names in `<T, U: Limit>` at `open`, and returns what
    /// follows the closing `>`.
    fn generics(&mut self, open: usize, end: usize) -> usize {
        if self.kind(open) != Some(TokenKind::Less) {
            return open;
        }
        let mut depth = 1;
        let mut i = open + 1;
        while depth > 0 && i < self.tokens.len() {
            match self.tokens[i].kind {
                TokenKind::Less => depth += 1,
                TokenKind::Greater => depth -= 1,
                TokenKind::ShiftRight => depth -= 2,
                TokenKind::Identifier
                    if depth == 1
                        && matches!(self.before(i), Some(TokenKind::Less | TokenKind::Comma)) =>
                {
                    self.declare(i, (open, end), DeclKind::Type);
                }
                _ => {}
            }
            i += 1;
        }
        i
    }

    fn params(&mut self, open: usize, end: usize) {
        let close = self.close(open);
        let mut angle = 0;
        let mut in_type = false;
        let mut i = open + 1;
        while i < close {
            match self.tokens[i].kind {
                TokenKind::LeftParen | TokenKind::LeftBrace | TokenKind::LeftBracket => {
                    i = self.close(i);
                }
                TokenKind::Colon => in_type = true,
                TokenKind::Equal => in_type = false,
                TokenKind::Less if in_type => angle += 1,
                TokenKind::Greater if in_type => angle -= 1,
                TokenKind::ShiftRight if in_type => angle -= 2,
                TokenKind::Comma if angle <= 0 => in_type = false,
                TokenKind::Identifier if !in_type => {
                    if matches!(
                        self.before(i),
                        Some(
                            TokenKind::LeftParen
                                | TokenKind::Comma
                                | TokenKind::DotDotDot
                                | TokenKind::Private
                                | TokenKind::Public
                                | TokenKind::Protected
                                | TokenKind::Readonly
                        )
                    ) {
                        self.declare(i, (open, end), DeclKind::Variable);
                    }
                }
                _ => {}
            }
            i += 1;
        }
    }

    /// Reads `<T>(params): Type { body }` at `i`, in a function or method.
    fn callable(&mut self, i: usize) {
        let Some(open) = self.ahead(i, TokenKind::LeftParen) else {
            return;
        };
        let close = self.close(open);
        let end = match self.ahead(close + 1, TokenKind::LeftBrace) {
            // The body, and not the next statement of an interface.
            Some(body) => self.close(body),
            None => close,
        };
        self.generics(i, end);
        self.params(open, end);
    }

    /// The `(` of the parameters that an arrow at `i` follows, past a type.
    fn arrow_params(&self, i: usize) -> Option<usize> {
        let mut k = i.checked_sub(1)?;
        if self.tokens[k].kind == TokenKind::RightParen {
            return self.pairs.get(&k).copied();
        }
        let floor = i.saturating_sub(24);
        while k > floor {
            match self.tokens[k].kind {
                TokenKind::Colon => {
                    return (self.before(k) == Some(TokenKind::RightParen))
                        .then(|| self.pairs.get(&(k - 1)).copied())
                        .flatten();
                }
                TokenKind::Identifier
                | TokenKind::Int
                | TokenKind::Uint
                | TokenKind::Less
                | TokenKind::Greater
                | TokenKind::Comma
                | TokenKind::Dot
                | TokenKind::Question => k -= 1,
                _ => return None,
            }
        }
        None
    }

    fn find_declarations(&mut self) {
        for i in 0..self.tokens.len() {
            if matches!(
                self.before(i),
                Some(TokenKind::Dot | TokenKind::QuestionDot)
            ) {
                continue;
            }
            let next = i + 1;
            match self.tokens[i].kind {
                TokenKind::Let
                | TokenKind::Const
                | TokenKind::Share
                | TokenKind::Strong
                | TokenKind::Weak => self.variables(i),
                TokenKind::Region if self.is_name(next) => {
                    self.declare(next, self.block(i), DeclKind::Variable);
                }
                TokenKind::Fn => {
                    let named = self.is_name(next);
                    if named && !self.member_owner.contains_key(&next) {
                        self.declare(next, self.block(i), DeclKind::Function);
                    }
                    self.callable(if named { next + 1 } else { next });
                }
                // Methods without `fn`.
                TokenKind::Identifier
                    if self.member_owner.contains_key(&i)
                        && self.before(i) != Some(TokenKind::Fn)
                        && matches!(
                            self.kind(next),
                            Some(TokenKind::LeftParen | TokenKind::Less)
                        ) =>
                {
                    self.callable(next);
                }
                TokenKind::Constructor
                | TokenKind::Operator
                | TokenKind::Compile
                | TokenKind::Runtime
                | TokenKind::Typecheck
                | TokenKind::Emit
                    if self.ahead(next, TokenKind::LeftBrace).is_some() =>
                {
                    self.callable(next);
                }
                TokenKind::Decorator if self.is_name(next) => {
                    self.declare(next, self.block(i), DeclKind::Function);
                    self.callable(next + 1);
                }
                TokenKind::Class | TokenKind::Struct | TokenKind::Enum | TokenKind::Interface
                    if self.is_name(next) =>
                {
                    self.declare(next, self.block(i), DeclKind::Type);
                    let end = self
                        .ahead(next, TokenKind::LeftBrace)
                        .map_or(next, |open| self.close(open));
                    self.generics(next + 1, end);
                }
                TokenKind::Extend
                    if self.is_name(next) && self.kind(next + 1) == Some(TokenKind::On) =>
                {
                    self.declare(next, self.block(i), DeclKind::Type);
                }
                TokenKind::Type
                    if self.is_name(next)
                        && matches!(
                            self.kind(next + 1),
                            Some(TokenKind::Equal | TokenKind::Less)
                        ) =>
                {
                    self.declare(next, self.block(i), DeclKind::Type);
                    self.generics(next + 1, self.end_of(next));
                }
                TokenKind::Catch if self.kind(next) == Some(TokenKind::LeftParen) => {
                    let end = self.end_of(self.close(next) + 1);
                    self.declare(next + 1, (next, end), DeclKind::Variable);
                }
                TokenKind::For if self.kind(next) == Some(TokenKind::LeftParen) => {
                    let close = self.close(next);
                    let end = self.end_of(close + 1);
                    let head = (next + 1..close).find(|&k| {
                        matches!(self.tokens[k].kind, TokenKind::In | TokenKind::Of)
                            && self.parents[k] == Some(next)
                    });
                    for k in next + 1..head.unwrap_or(next + 1) {
                        self.declare(k, (next, end), DeclKind::Variable);
                    }
                }
                TokenKind::Extern => self.foreign(i),
                TokenKind::Arrow => self.arrow(i),
                TokenKind::Import => self.import(i),
                _ => {}
            }
        }
    }

    fn variables(&mut self, i: usize) {
        let mut name = i + 1;
        while self.kind(name) == Some(TokenKind::Readonly) {
            name += 1;
        }
        if self.member_owner.contains_key(&name) {
            return;
        }
        let in_for = self.parents[i].filter(|&open| {
            self.tokens[open].kind == TokenKind::LeftParen
                && self.before(open) == Some(TokenKind::For)
        });
        let scope = match in_for {
            Some(open) => (open, self.end_of(self.close(open) + 1)),
            None => self.block(i),
        };
        match self.kind(name) {
            Some(TokenKind::LeftParen | TokenKind::LeftBrace | TokenKind::LeftBracket) => {
                for k in name + 1..self.close(name) {
                    if self.kind(k + 1) != Some(TokenKind::Colon) {
                        self.declare(k, scope, DeclKind::Variable);
                    }
                }
            }
            _ => self.declare(name, scope, DeclKind::Variable),
        }
    }

    /// `extern "C" fn name(…);` and `extern "lib" { name(…): int; }`
    fn foreign(&mut self, i: usize) {
        let end = match self.ahead(i + 1, TokenKind::LeftBrace) {
            Some(open) => self.close(open),
            None => self.end_of(i + 1),
        };
        let block = self.block(i);
        for k in i + 1..end {
            if self.kind(k + 1) == Some(TokenKind::LeftParen)
                && self.before(k) != Some(TokenKind::Colon)
            {
                self.declare(k, block, DeclKind::Foreign);
            }
        }
    }

    fn arrow(&mut self, i: usize) {
        // `-> Type` after the parameters of a function is no arrow function.
        let end = self.end_of(i + 1);
        if let Some(open) = self.arrow_params(i) {
            self.params(open, end);
        } else if self.is_name(i - 1) && !self.variant_pattern(i - 1) {
            self.declare(i - 1, (i - 1, end), DeclKind::Variable);
        }
    }

    /// Whether the name before an arrow is a variant in `match`, not a new name.
    fn variant_pattern(&self, i: usize) -> bool {
        self.before(i) == Some(TokenKind::Dot)
            || self.types.iter().any(|t| {
                t.kind == TokenKind::Enum
                    && t.members
                        .iter()
                        .any(|&m| self.tokens[m].text == self.tokens[i].text)
            })
    }

    fn import(&mut self, i: usize) {
        let end = self.end_of_import(i);
        let path = (i + 1..end).find(|&k| self.tokens[k].kind == TokenKind::String);
        let file = self.whole_file();
        let alias = (i + 1..end).find(|&k| self.before(k) == Some(TokenKind::As));
        if self.kind(i + 1) == Some(TokenKind::LeftBrace) {
            let Some(path) = path.map(|k| self.tokens[k].text.clone()) else {
                return;
            };
            for k in i + 2..self.close(i + 1) {
                self.declare(k, file, DeclKind::ImportedName(path.clone()));
            }
        } else if let Some(name) = alias {
            let path = path.unwrap_or(i + 1);
            let path = self.tokens[path].text.clone();
            self.declare(name, file, DeclKind::ImportedFile(path));
        } else if self.is_name(i + 1) {
            let path = path.unwrap_or(i + 1);
            let path = self.tokens[path].text.clone();
            self.declare(i + 1, file, DeclKind::ImportedFile(path));
        } else if let Some(path) = path {
            let path = self.tokens[path].text.clone();
            let stem = path.rsplit(['/', '\\', ':']).next().unwrap_or(&path);
            let stem = stem.split('.').next().unwrap_or(stem);
            self.implicit_files.insert(stem.to_string(), path.clone());
        }
    }

    fn end_of_import(&self, i: usize) -> usize {
        let line = self.tokens[i].line;
        let mut k = i + 1;
        while let Some(kind) = self.kind(k) {
            if kind == TokenKind::Semicolon || kind == TokenKind::Import {
                break;
            }
            if kind == TokenKind::LeftBrace {
                k = self.close(k);
            } else if self.tokens[k].line > line && self.before(k) == Some(TokenKind::String) {
                break;
            }
            k += 1;
        }
        k
    }

    /// The declaration that a name at token `i` reaches.
    fn reach(&self, name: &str, i: usize) -> Option<&Decl> {
        self.decls
            .iter()
            .filter(|d| d.name == name && (d.scope.0 <= i && i <= d.scope.1 || d.token == i))
            .min_by_key(|d| (d.token != i, d.scope.1 - d.scope.0))
    }

    fn top_level(&self, name: &str) -> Option<&Decl> {
        self.decls
            .iter()
            .find(|d| d.name == name && d.scope == self.whole_file())
    }

    fn token_at(&self, position: Position) -> Option<usize> {
        let line = position.line as usize + 1;
        let text = self.lines.get(line - 1)?;
        let col = Document::utf16_col_to_byte_offset(text, position.character) + 1;
        // The end of a word counts, so that a cursor behind it finds it.
        let on = |end: usize| {
            self.tokens.iter().position(|t| {
                t.kind == TokenKind::Identifier
                    && t.line == line
                    && t.col <= col
                    && col < t.col + t.text.len() + end
            })
        };
        on(0).or_else(|| on(1))
    }

    /// Whether the name at `position` is declared or assigned there.
    pub fn is_written(&self, position: Position) -> bool {
        let Some(i) = self.token_at(position) else {
            return false;
        };
        self.member_owner.contains_key(&i)
            || self.decls.iter().any(|d| d.token == i)
            || matches!(
                self.kind(i + 1),
                Some(
                    TokenKind::Equal
                        | TokenKind::PlusEqual
                        | TokenKind::MinusEqual
                        | TokenKind::StarEqual
                        | TokenKind::SlashEqual
                        | TokenKind::PercentEqual
                        | TokenKind::StarStarEqual
                        | TokenKind::AmpersandEqual
                        | TokenKind::PipeEqual
                        | TokenKind::CaretEqual
                        | TokenKind::ShiftLeftEqual
                        | TokenKind::ShiftRightEqual
                        | TokenKind::NullCoalesceEqual
                        | TokenKind::PlusPlus
                        | TokenKind::MinusMinus
                )
            )
    }

    fn range(&self, i: usize) -> Range {
        let token = &self.tokens[i];
        let text = self.lines.get(token.line - 1).map_or("", String::as_str);
        let before = text.get(..token.col - 1).unwrap_or(text);
        let start = before.encode_utf16().count() as u32;
        let line = token.line as u32 - 1;
        Range::new(
            Position::new(line, start),
            Position::new(line, start + token.text.encode_utf16().count() as u32),
        )
    }

    /// `T` for the name in `name: T`, `name = new T(…)` and `name = T { … }`.
    fn written_type(&self, name: usize) -> Option<&str> {
        let (at, closed_by): (usize, &[TokenKind]) = match self.kind(name + 1)? {
            // Not `T<…>`, `T[]` or `T | U`, whose members are not those of `T`.
            TokenKind::Colon => (
                name + 2,
                &[
                    TokenKind::Equal,
                    TokenKind::Comma,
                    TokenKind::RightParen,
                    TokenKind::Semicolon,
                ],
            ),
            TokenKind::Equal if self.kind(name + 2) == Some(TokenKind::New) => {
                (name + 3, &[TokenKind::LeftParen, TokenKind::LeftBrace])
            }
            TokenKind::Equal => (name + 2, &[TokenKind::LeftBrace]),
            _ => return None,
        };
        let mut end = at + 1;
        if closed_by.contains(&TokenKind::LeftBrace) {
            // `new T(…).other()` is something else.
            if !closed_by.contains(&self.kind(end)?) {
                return None;
            }
            end = self.close(end) + 1;
            if matches!(
                self.kind(end),
                Some(TokenKind::Dot | TokenKind::QuestionDot | TokenKind::LeftBracket)
            ) {
                return None;
            }
        } else if !closed_by.contains(&self.kind(end)?) {
            return None;
        }
        self.is_name(at).then(|| self.tokens[at].text.as_str())
    }

    /// The source of the expression before the `.` at `dot`, when it is a
    /// chain of names and calls.
    fn receiver(&self, dot: usize) -> Option<(usize, String)> {
        let mut i = dot.checked_sub(1)?;
        loop {
            while matches!(
                self.tokens[i].kind,
                TokenKind::RightParen | TokenKind::RightBracket
            ) {
                i = self.pairs.get(&i)?.checked_sub(1)?;
            }
            if !matches!(
                self.tokens[i].kind,
                TokenKind::Identifier | TokenKind::This | TokenKind::SelfKeyword | TokenKind::Super
            ) {
                return None;
            }
            match self.before(i) {
                Some(TokenKind::Dot | TokenKind::QuestionDot) => i = i.checked_sub(2)?,
                _ => break,
            }
        }
        let text = self.tokens[i..dot]
            .iter()
            .map(|t| match t.kind {
                TokenKind::String => format!("{:?}", t.text),
                _ => t.text.clone(),
            })
            .collect();
        Some((i, text))
    }
}

/// Looks names up across the workspace.
struct Resolver<'a> {
    workspace: &'a WorkspaceIndex,
}

impl<'a> Resolver<'a> {
    fn names(&self, uri: &Url) -> Option<&'a FileNames> {
        self.workspace.names(uri)
    }

    /// The symbol a top-level `name` of `uri` stands for, through imports.
    fn top_level(&self, uri: &Url, name: &str) -> Option<Symbol> {
        let mut uri = uri.clone();
        for _ in 0..8 {
            let names = self.names(&uri)?;
            let decl = names.top_level(name)?;
            match &decl.kind {
                DeclKind::ImportedName(path) => match self.workspace.resolve_module(&uri, path) {
                    Some(next) if self.names(&next).is_some() => uri = next,
                    _ => return Some(Symbol::External(path.clone())),
                },
                _ => return Some(Symbol::Scoped(uri, decl.scope)),
            }
        }
        None
    }

    /// The file and name of the type that `name` means in `uri`.
    fn type_named(&self, uri: &Url, name: &str) -> Option<(Url, String)> {
        match self.top_level(uri, name) {
            Some(Symbol::Scoped(home, _)) => Some((home, name.to_string())),
            Some(_) => None,
            // A type that is used without naming it: `let p = make();`.
            None => {
                let mut homes = self.workspace.iter_names().filter(|(_, names)| {
                    names
                        .types
                        .iter()
                        .any(|t| t.name == name && t.kind != TokenKind::Extend)
                });
                let home = homes.next()?.0.clone();
                homes.next().is_none().then(|| (home, name.to_string()))
            }
        }
    }

    /// Every body of a type: its own and the ones that extend it.
    fn bodies(&self, home: &Url, name: &str) -> Vec<(&'a Url, &'a FileNames, &'a TypeBody)> {
        self.workspace
            .iter_names()
            .flat_map(|(uri, names)| names.types.iter().map(move |t| (uri, names, t)))
            .filter(|(uri, _, t)| {
                t.name == name
                    && (*uri == home
                        || t.kind == TokenKind::Extend
                            && self
                                .type_named(uri, name)
                                .is_some_and(|(at, _)| at == *home))
            })
            .collect()
    }

    fn declares(&self, home: &Url, name: &str, member: &str) -> bool {
        self.bodies(home, name)
            .iter()
            .any(|(_, names, t)| t.members.iter().any(|&m| names.tokens[m].text == member))
    }

    fn supers(&self, home: &Url, name: &str) -> Vec<(Url, String)> {
        self.bodies(home, name)
            .iter()
            .flat_map(|(uri, _, t)| t.supers.iter().map(move |s| (*uri, s)))
            .filter_map(|(uri, name)| self.type_named(uri, name))
            .collect()
    }

    /// The type that declares `member` for values of a type.
    fn declaring(&self, home: Url, name: String, member: &str) -> Option<(Url, String)> {
        let mut queue = vec![(home, name)];
        let mut seen = HashSet::new();
        while let Some((home, name)) = queue.pop() {
            if !seen.insert((home.clone(), name.clone())) {
                continue;
            }
            if self.declares(&home, &name, member) {
                return Some((home, name));
            }
            queue.extend(self.supers(&home, &name));
        }
        None
    }

    fn member_of(&self, uri: &Url, type_name: &str, member: &str) -> Symbol {
        self.type_named(uri, type_name)
            .and_then(|(home, name)| self.declaring(home, name, member))
            .map_or(Symbol::UnknownMember, |(home, name)| {
                Symbol::Member(home, name)
            })
    }

    fn symbol(&self, uri: &Url, names: &FileNames, i: usize) -> Symbol {
        let text = names.tokens[i].text.as_str();
        if let Some(&owner) = names.member_owner.get(&i) {
            return self.member_of(uri, &names.types[owner].name, text);
        }
        if matches!(
            names.before(i),
            Some(TokenKind::Dot | TokenKind::QuestionDot)
        ) {
            return self.accessed(uri, names, i);
        }
        let in_braces = names.parents[i]
            .filter(|&open| names.tokens[open].kind == TokenKind::LeftBrace)
            .filter(|_| names.kind(i + 1) == Some(TokenKind::Colon))
            .filter(|_| {
                matches!(
                    names.before(i),
                    Some(TokenKind::LeftBrace | TokenKind::Comma)
                )
            });
        if let Some(open) = in_braces {
            // `Point { x: 1 }`, unlike `{ x: 1 }`
            if open > 0 && names.is_name(open - 1) {
                return self.member_of(uri, &names.tokens[open - 1].text, text);
            }
            return Symbol::Key;
        }
        match names.reach(text, i) {
            Some(decl) if decl.scope == names.whole_file() => {
                self.top_level(uri, text).unwrap_or(Symbol::Undeclared)
            }
            Some(decl) => Symbol::Scoped(uri.clone(), decl.scope),
            None if names.implicit_files.contains_key(text) => {
                Symbol::External(names.implicit_files[text].clone())
            }
            None if self.is_assigned(names, text) => {
                Symbol::Scoped(uri.clone(), names.whole_file())
            }
            None => self.variant(uri, names, text),
        }
    }

    /// A plain assignment to an unknown name makes a variable.
    fn is_assigned(&self, names: &FileNames, name: &str) -> bool {
        !catalog().globals.contains_key(name)
            && names.by_name.get(name).is_some_and(|all| {
                all.iter().any(|&i| {
                    names.kind(i + 1) == Some(TokenKind::Equal)
                        && !matches!(
                            names.before(i),
                            Some(TokenKind::Dot | TokenKind::QuestionDot)
                        )
                        && !names.member_owner.contains_key(&i)
                })
            })
    }

    /// `Red => …` in a `match` may leave out the enum.
    fn variant(&self, uri: &Url, names: &FileNames, name: &str) -> Symbol {
        let mut enums = names.decls.iter().filter_map(|decl| {
            let (home, name_of) = self.type_named(uri, &decl.name)?;
            let is_enum = self
                .bodies(&home, &name_of)
                .iter()
                .any(|(_, _, t)| t.kind == TokenKind::Enum);
            (is_enum && self.declares(&home, &name_of, name)).then_some((home, name_of))
        });
        match (enums.next(), enums.next()) {
            (Some((home, name)), None) => Symbol::Member(home, name),
            _ => Symbol::Undeclared,
        }
    }

    fn accessed(&self, uri: &Url, names: &FileNames, i: usize) -> Symbol {
        let member = names.tokens[i].text.as_str();
        let Some((start, text)) = names.receiver(i - 1) else {
            return Symbol::UnknownMember;
        };
        if start + 2 == i && names.is_name(start) {
            let receiver = names.tokens[start].text.as_str();
            let decl = names.reach(receiver, start);
            // `models.User` for `import "./models";`
            let path = match decl.map(|d| &d.kind) {
                Some(DeclKind::ImportedFile(path)) => Some(path),
                None => names.implicit_files.get(receiver),
                _ => None,
            };
            if let Some(path) = path {
                return self
                    .workspace
                    .resolve_module(uri, path)
                    .and_then(|file| self.top_level(&file, member))
                    .unwrap_or_else(|| Symbol::External(path.clone()));
            }
            if matches!(
                decl.map(|d| &d.kind),
                Some(DeclKind::Type | DeclKind::ImportedName(_))
            ) {
                let found = self.member_of(uri, receiver, member);
                if found != Symbol::UnknownMember {
                    return found;
                }
            }
            if let Some(name) = decl.and_then(|d| names.written_type(d.token)) {
                let found = self.member_of(uri, name, member);
                if found != Symbol::UnknownMember {
                    return found;
                }
            }
        }
        let Some(index) = self.workspace.get_index(uri) else {
            return Symbol::UnknownMember;
        };
        let line = names.tokens[i].line;
        match resolve_expression_chain_type(index, self.workspace, &text, line) {
            Some(Ty::Class(name) | Ty::Struct(name) | Ty::Interface(name) | Ty::Enum(name)) => {
                self.member_of(uri, &name, member)
            }
            Some(Ty::GenericInstance { name, .. }) => self.member_of(uri, &name, member),
            Some(Ty::Any) | None => Symbol::UnknownMember,
            // A member of a built-in type.
            Some(other) => Symbol::External(format!("{other:?}")),
        }
    }

    /// The types whose `member` is the same one: what it overrides, and what
    /// overrides it.
    fn family(&self, home: Url, name: String, member: &str) -> HashSet<(Url, String)> {
        let all: Vec<(Url, String)> = self
            .workspace
            .iter_names()
            .flat_map(|(uri, names)| {
                names
                    .types
                    .iter()
                    .filter(|t| t.kind != TokenKind::Extend)
                    .map(|t| (uri.clone(), t.name.clone()))
            })
            .collect();
        let declared_above: Vec<_> = all
            .iter()
            .filter(|(uri, name)| self.declares(uri, name, member))
            .map(|ty| {
                let above: Vec<_> = self
                    .supers(&ty.0, &ty.1)
                    .into_iter()
                    .filter_map(|(uri, name)| self.declaring(uri, name, member))
                    .collect();
                (ty, above)
            })
            .collect();
        let mut family = HashSet::from([(home, name)]);
        loop {
            let size = family.len();
            for (ty, above) in &declared_above {
                if family.contains(*ty) {
                    family.extend(above.iter().cloned());
                } else if above.iter().any(|t| family.contains(t)) {
                    family.insert((*ty).clone());
                }
            }
            if family.len() == size {
                return family;
            }
        }
    }
}

/// A name and all places that mean the same thing.
pub struct References {
    pub name: String,
    /// Where it is declared and used.
    pub certain: Vec<Location>,
    /// Members of that name whose owner is not known.
    pub possible: Vec<Location>,
    declarations: Vec<Location>,
    target: Target,
    foreign: bool,
}

enum Target {
    Scoped(Url, (usize, usize)),
    Member(HashSet<(Url, String)>),
    External(String),
    Unknown,
}

impl References {
    pub fn find(workspace: &WorkspaceIndex, uri: &Url, position: Position) -> Option<Self> {
        let resolver = Resolver { workspace };
        let names = workspace.names(uri)?;
        let i = names.token_at(position)?;
        let name = names.tokens[i].text.clone();
        let symbol = resolver.symbol(uri, names, i);
        let target = match &symbol {
            Symbol::Scoped(uri, scope) => Target::Scoped(uri.clone(), *scope),
            Symbol::Member(uri, owner) => {
                Target::Member(resolver.family(uri.clone(), owner.clone(), &name))
            }
            Symbol::External(path) => Target::External(path.clone()),
            Symbol::UnknownMember | Symbol::Key | Symbol::Undeclared => Target::Unknown,
        };
        // An object may be written without its type only where fields are all
        // there is to it.
        let keys_count = match &target {
            Target::Member(family) => family.iter().any(|(home, owner)| {
                resolver
                    .bodies(home, owner)
                    .iter()
                    .any(|(_, _, t)| matches!(t.kind, TokenKind::Interface | TokenKind::Struct))
            }),
            Target::Unknown => symbol != Symbol::Undeclared,
            _ => false,
        };

        let mut found = Self {
            name,
            certain: Vec::new(),
            possible: Vec::new(),
            declarations: Vec::new(),
            target,
            foreign: false,
        };
        for (file, names) in workspace.iter_names() {
            // Nothing outside a file sees what is declared inside one of its blocks.
            if let Target::Scoped(home, scope) = &found.target {
                let local = resolver
                    .names(home)
                    .is_some_and(|n| *scope != n.whole_file());
                if local && file != home {
                    continue;
                }
            }
            if matches!(found.target, Target::External(_)) && file != uri {
                continue;
            }
            for &i in names.by_name.get(&found.name).into_iter().flatten() {
                let here = resolver.symbol(file, names, i);
                let (same, maybe) = match (&found.target, &here) {
                    (Target::Scoped(home, scope), Symbol::Scoped(uri, s)) => {
                        (home == uri && scope == s, false)
                    }
                    (Target::Member(family), Symbol::Member(uri, owner)) => {
                        (family.contains(&(uri.clone(), owner.clone())), false)
                    }
                    (Target::Member(_), Symbol::UnknownMember) => (false, true),
                    (Target::Member(_), Symbol::Key) => (false, keys_count),
                    (Target::External(path), Symbol::External(p)) => (path == p, false),
                    (Target::Unknown, Symbol::UnknownMember | Symbol::Key) => (false, keys_count),
                    (Target::Unknown, Symbol::Undeclared) => (!keys_count, false),
                    _ => (false, false),
                };
                let location = Location::new(file.clone(), names.range(i));
                if same {
                    found.foreign |= names
                        .decls
                        .iter()
                        .any(|d| d.token == i && matches!(d.kind, DeclKind::Foreign));
                    if names.member_owner.contains_key(&i)
                        || names.decls.iter().any(|d| d.token == i)
                    {
                        found.declarations.push(location.clone());
                    }
                    found.certain.push(location);
                } else if maybe {
                    found.possible.push(location);
                }
            }
        }
        // With a single owner in the whole workspace there is no other
        // candidate, unless a built-in type has such a member too.
        if matches!(found.target, Target::Member(_))
            && !found.possible.is_empty()
            && !is_builtin_member(&found.name)
            && resolver.owners(&found.name) == found.family_size()
        {
            found.certain.append(&mut found.possible);
        }
        let order = |l: &Location| {
            (
                l.uri.to_string(),
                l.range.start.line,
                l.range.start.character,
            )
        };
        found.certain.sort_by_key(order);
        found.possible.sort_by_key(order);
        Some(found)
    }

    fn family_size(&self) -> usize {
        match &self.target {
            Target::Member(family) => family.len(),
            _ => 0,
        }
    }

    pub fn is_declaration(&self, location: &Location) -> bool {
        self.declarations.contains(location)
    }

    /// The places in one file, when all of them are inside one of its blocks.
    pub fn local_ranges(&self, workspace: &WorkspaceIndex) -> Option<Vec<Range>> {
        let Target::Scoped(uri, scope) = &self.target else {
            return None;
        };
        (*scope != workspace.names(uri)?.whole_file())
            .then(|| self.certain.iter().map(|l| l.range).collect())
    }

    /// Why this name cannot be changed, if it cannot.
    fn fixed(&self) -> Option<String> {
        let name = &self.name;
        match &self.target {
            Target::External(path) if path.ends_with(".adesh") || path.starts_with('.') => Some(
                format!("`{name}` comes from \"{path}\", which is not open in this workspace"),
            ),
            Target::External(_) => Some(format!("`{name}` is not declared in this workspace")),
            Target::Unknown
                if catalog().globals.contains_key(name)
                    || crate::reference::TYPES.iter().any(|t| t.0 == name) =>
            {
                Some(format!("`{name}` is part of Adesh"))
            }
            Target::Unknown => Some(format!(
                "`{name}` cannot be renamed, because its declaration is not known"
            )),
            _ if self.foreign => Some(format!(
                "`{name}` is a function of a C library, which would not know the new name"
            )),
            _ if self.declarations.is_empty() && !matches!(self.target, Target::Scoped(..)) => {
                Some(format!("`{name}` is not declared in this workspace"))
            }
            _ => None,
        }
    }

    /// The range to rename at `position`, or why there is none.
    pub fn prepare_rename(
        workspace: &WorkspaceIndex,
        uri: &Url,
        position: Position,
    ) -> Result<Range, String> {
        let found = Self::find(workspace, uri, position)
            .ok_or("There is no name to change here".to_string())?;
        match found.fixed() {
            Some(reason) => Err(reason),
            None => found
                .certain
                .iter()
                .find(|l| l.uri == *uri && l.range.start <= position && position <= l.range.end)
                .map(|l| l.range)
                .ok_or_else(|| format!("`{}` cannot be renamed", found.name)),
        }
    }

    /// Renames every place, or none when one of them is not certain or the
    /// new name would mean something else there.
    pub fn rename(
        workspace: &WorkspaceIndex,
        uri: &Url,
        position: Position,
        new_name: &str,
    ) -> Result<WorkspaceEdit, String> {
        if !is_valid_identifier(new_name) {
            return Err(format!("`{new_name}` is not a valid Adesh identifier"));
        }
        let found = Self::find(workspace, uri, position)
            .ok_or("There is no name to change here".to_string())?;
        if let Some(reason) = found.fixed() {
            return Err(reason);
        }
        if let Some(first) = found.possible.first() {
            return Err(format!(
                "{} use{} of `{}` might belong to another type, the first in {} on line {}. \
                 Add a type annotation there, then rename.",
                found.possible.len(),
                if found.possible.len() == 1 { "" } else { "s" },
                found.name,
                file_name(&first.uri),
                first.range.start.line + 1,
            ));
        }
        if new_name != found.name {
            if let Some((uri, line)) = found.conflict(workspace, new_name) {
                return Err(format!(
                    "`{new_name}` is already used in {} on line {line}",
                    file_name(&uri)
                ));
            }
        }
        let mut changes: HashMap<Url, Vec<TextEdit>> = HashMap::new();
        for location in found.certain {
            changes
                .entry(location.uri)
                .or_default()
                .push(TextEdit::new(location.range, new_name.to_string()));
        }
        Ok(WorkspaceEdit {
            changes: Some(changes),
            ..WorkspaceEdit::default()
        })
    }

    /// Where `new_name` already means something that the renamed one would
    /// hide, or be hidden by.
    fn conflict(&self, workspace: &WorkspaceIndex, new_name: &str) -> Option<(Url, usize)> {
        let resolver = Resolver { workspace };
        if let Target::Member(family) = &self.target {
            return family.iter().find_map(|(home, owner)| {
                let (home, owner) = resolver.declaring(home.clone(), owner.clone(), new_name)?;
                resolver
                    .bodies(&home, &owner)
                    .iter()
                    .find_map(|(uri, names, t)| {
                        let &m = t
                            .members
                            .iter()
                            .find(|&&m| names.tokens[m].text == new_name)?;
                        Some(((*uri).clone(), names.tokens[m].line))
                    })
            });
        }
        for location in &self.certain {
            let names = resolver.names(&location.uri)?;
            let i = names.token_at(location.range.start)?;
            if matches!(
                names.before(i),
                Some(TokenKind::Dot | TokenKind::QuestionDot)
            ) {
                continue;
            }
            if let Some(decl) = names.reach(new_name, i) {
                return Some((location.uri.clone(), names.tokens[decl.token].line));
            }
            // A use of something further out that the new name would hide.
            let scope = names.reach(&self.name, i).map(|d| d.scope)?;
            let hidden = names
                .by_name
                .get(new_name)
                .into_iter()
                .flatten()
                .find(|&&k| {
                    scope.0 <= k
                        && k <= scope.1
                        && names.reach(new_name, k).is_none()
                        && !matches!(
                            resolver.symbol(&location.uri, names, k),
                            Symbol::Member(..)
                                | Symbol::UnknownMember
                                | Symbol::Key
                                | Symbol::External(_)
                        )
                });
            if let Some(&k) = hidden {
                return Some((location.uri.clone(), names.tokens[k].line));
            }
        }
        None
    }
}

impl Resolver<'_> {
    /// How many types declare a member of this name.
    fn owners(&self, member: &str) -> usize {
        let mut owners = HashSet::new();
        for (uri, names) in self.workspace.iter_names() {
            for &i in names.by_name.get(member).into_iter().flatten() {
                if names.member_owner.contains_key(&i) {
                    owners.insert(self.symbol(uri, names, i));
                }
            }
        }
        owners.len()
    }
}

fn is_builtin_member(name: &str) -> bool {
    let catalog = catalog();
    let known = |list: &[String]| list.iter().any(|m| m == name);
    known(&catalog.array_methods)
        || known(&catalog.string_methods)
        || catalog.modules.values().any(|module| {
            module.members.contains_key(name)
                || module
                    .members
                    .values()
                    .any(|m| m.members.contains_key(name))
        })
}

fn file_name(uri: &Url) -> String {
    let text = uri.to_string();
    text.rsplit('/').next().unwrap_or(&text).to_string()
}
