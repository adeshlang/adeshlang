//! What a program can name without declaring it: globals and standard modules.
//!
//! The lists are read from a live interpreter, not written by hand, so editor
//! tools that use them cannot drift from the runtime.

use crate::execution::runtime_core::{Interpreter, ModuleLoader};
use crate::parsing::ast::{UserClass, UserFn, Value};
use crate::parsing::lexer::KEYWORDS;
use serde::Serialize;
use std::collections::{BTreeMap, BTreeSet};

/// Module paths accepted by `import`. Lower-case aliases are left out.
pub const MODULES: &[&str] = &[
    "ATP",
    "Collections",
    "Compression",
    "Crypto",
    "DNS",
    "Encoding",
    "Env",
    "HTTP",
    "IO",
    "JSON",
    "Math",
    "Net",
    "Parallel",
    "Path",
    "Process",
    "Random",
    "Regex",
    "Simd",
    "TLS",
    "Time",
    "URL",
    "WebSocket",
    "cmath",
    "fs",
    "std:async",
    "std:atp",
    "std:channel",
    "std:crypto:tls",
    "std:http",
    "std:net",
    "std:net:diagnostics",
    "std:net:dns",
    "std:sync",
    "std:websocket",
    "thread",
    "time",
];

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct Member {
    /// `function`, `class`, `module`, `enum` or `value`.
    pub kind: &'static str,
    /// Parameters as in source. `None` for native functions, which do not
    /// record them.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub params: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub returns: Option<String>,
    /// What the standard library's own registry says about the name.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub doc: Option<String>,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub members: BTreeMap<String, Member>,
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct LanguageCatalog {
    pub keywords: Vec<&'static str>,
    /// Decorators the runtime provides, by name without `@`.
    pub decorators: BTreeMap<String, String>,
    pub array_methods: Vec<String>,
    pub string_methods: Vec<String>,
    pub globals: BTreeMap<String, Member>,
    pub modules: BTreeMap<String, Member>,
}

/// Modules nest (`HTTP.DTO.string`), but never deeper than this.
const MAX_DEPTH: usize = 3;

fn function(f: &UserFn) -> Member {
    let params = f
        .params
        .iter()
        .map(|(name, default, ty)| {
            let optional = if default.is_some() { "?" } else { "" };
            match ty {
                Some(ty) => format!("{name}{optional}: {ty}"),
                None => format!("{name}{optional}"),
            }
        })
        .collect();
    Member {
        kind: "function",
        params: Some(params),
        returns: f.ret_type.clone(),
        doc: None,
        members: BTreeMap::new(),
    }
}

fn plain(kind: &'static str) -> Member {
    Member {
        kind,
        params: None,
        returns: None,
        doc: None,
        members: BTreeMap::new(),
    }
}

fn is_public(name: &str) -> bool {
    !name.starts_with("__")
}

fn class(class: &UserClass, depth: usize) -> Member {
    let mut member = plain("class");
    for (name, overloads) in &class.static_methods {
        if let Some(first) = overloads.first().filter(|_| is_public(name)) {
            member.members.insert(name.to_string(), function(first));
        }
    }
    for (name, value) in &class.static_properties {
        if is_public(name) && depth < MAX_DEPTH {
            member
                .members
                .insert(name.to_string(), describe(value, depth + 1));
        }
    }
    member
}

fn describe(value: &Value, depth: usize) -> Member {
    match value {
        Value::Function(_) | Value::BoundNative(..) | Value::EnumCtor(..) => plain("function"),
        Value::UserFunction(f) | Value::BoundMethod(f, _) => function(f),
        Value::Class(c) => class(c, depth),
        Value::Enum(_) => plain("enum"),
        Value::Object(map) => {
            // The network modules keep a function as an object with this key.
            let callable = map.contains_key("__net_callable");
            let mut member = plain(if callable { "function" } else { "module" });
            if depth < MAX_DEPTH {
                for (name, value) in map.iter().filter(|(name, _)| is_public(name)) {
                    member
                        .members
                        .insert(name.to_string(), describe(value, depth + 1));
                }
            }
            member
        }
        Value::Instance(instance) => {
            let mut member = class(&instance.class, depth);
            member.kind = "module";
            for (name, overloads) in &instance.class.methods {
                if let Some(first) = overloads
                    .first()
                    .filter(|f| is_public(name) && !f.is_constructor)
                {
                    member.members.insert(name.to_string(), function(first));
                }
            }
            if let (true, Ok(fields)) = (depth < MAX_DEPTH, instance.fields.read()) {
                for (name, value) in fields.iter().filter(|(name, _)| is_public(name)) {
                    member
                        .members
                        .insert(name.to_string(), describe(value, depth + 1));
                }
            }
            member
        }
        _ => plain("value"),
    }
}

/// Every quoted word in the sources that dispatch methods by name.
pub fn method_candidates(repository: &std::path::Path) -> std::io::Result<BTreeSet<String>> {
    let mut words = BTreeSet::new();
    for file in [
        "src/execution/runtime_core/interpreter_core.rs",
        "src/execution/runtime_core/interpreter_impl/builtins/arrays.rs",
        "src/execution/runtime_core/interpreter_impl/builtins/strings.rs",
    ] {
        let source = std::fs::read_to_string(repository.join(file))?;
        words.extend(
            source
                .split('"')
                .filter(|word| {
                    // `mock` answers on every value but belongs to the test runner.
                    *word != "mock"
                        && word.starts_with(|c: char| c.is_ascii_alphabetic())
                        && word.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
                })
                .map(str::to_string),
        );
    }
    Ok(words)
}

/// The names among `candidates` that `receiver` answers to as methods.
fn methods(receiver: &str, candidates: &BTreeSet<String>) -> Vec<String> {
    candidates
        .iter()
        .filter(|name| {
            let call = format!("let receiver = {receiver};\nreceiver.{name}();\n");
            let result = Interpreter::new().run_module(
                &call,
                &mut ModuleLoader::new(std::path::Path::new(".")),
                None,
            );
            // A method that exists may still reject the missing arguments.
            result.err().is_none_or(|error| {
                ![
                    "Unknown method",
                    "Unknown array method",
                    "only available on",
                    "is not a method of",
                    "not supported on this type",
                    "require BigInt timestamp",
                    "AD000",
                ]
                .iter()
                .any(|refusal| error.contains(refusal))
            })
        })
        .cloned()
        .collect()
}

/// What `import "path"` gives a program.
fn module_value(path: &str) -> Result<Value, String> {
    let mut interpreter = Interpreter::new();
    let mut loader = ModuleLoader::new(std::path::Path::new("."));
    interpreter
        .run_module(
            &format!("import \"{path}\" as catalog_module;\n"),
            &mut loader,
            None,
        )
        .map_err(|error| format!("import \"{path}\": {error}"))?;
    interpreter
        .global_values()
        .into_iter()
        .find_map(|(name, value)| (name == "catalog_module").then_some(value))
        .ok_or_else(|| format!("import \"{path}\" bound no name"))
}

/// `Path.basename` is reached through `Path` but registered on its own.
fn registered_members(
    registry: &crate::runtime::stdlib_src::registry::BuiltinRegistry,
    module: &str,
) -> Vec<String> {
    let prefix = format!("{module}.");
    registry
        .all_names()
        .into_iter()
        .filter_map(|name| Some(name.strip_prefix(&prefix)?.to_string()))
        .collect()
}

/// The names that `import { name } from "path"` can bind for a standard
/// module, or `None` if its members are not known.
pub fn module_members(path: &str) -> Option<BTreeSet<String>> {
    let Value::Object(members) = module_value(path).ok()? else {
        return None;
    };
    let mut names: BTreeSet<String> = members.keys().map(|name| name.to_string()).collect();
    let module = path.strip_prefix("std:").unwrap_or(path);
    names.extend(registered_members(&crate::stdlib::create_stdlib(), module));
    // `Env.get` is a static method of the class `Env` in the module `Env`.
    for (name, member) in members.iter() {
        if let Value::Class(class) = member
            && name.eq_ignore_ascii_case(module)
        {
            names.extend(class.static_methods.keys().cloned());
        }
    }
    Some(names)
}

/// Builds the catalog. The runtime cannot list the methods of arrays and
/// strings, so each of `method_candidates` is tried on one. An `Err` names a module of [`MODULES`] that `import`
/// does not accept.
pub fn language_catalog(method_candidates: &BTreeSet<String>) -> Result<LanguageCatalog, String> {
    let mut globals: BTreeMap<String, Member> = Interpreter::new()
        .global_values()
        .into_iter()
        .filter(|(name, _)| is_public(name) && !name.contains('.'))
        .map(|(name, value)| (name, describe(&value, 0)))
        .collect();
    let mut modules = BTreeMap::new();
    for path in MODULES {
        let value = module_value(path)?;
        modules.insert(path.to_string(), describe(&value, 0));
    }
    let registry = crate::stdlib::create_stdlib();
    let doc = |name: &str| registry.description(name).map(str::to_string);
    for (name, member) in &mut globals {
        member.doc = doc(name);
    }
    for (module, described) in &mut modules {
        for member in registered_members(&registry, module) {
            described
                .members
                .entry(member)
                .or_insert_with(|| plain("function"));
        }
        for (name, member) in &mut described.members {
            member.doc = doc(&format!("{module}.{name}"));
        }
    }
    let decorators = registry
        .list_category("decorators")
        .into_iter()
        .map(|name| (name.to_string(), doc(name).unwrap_or_default()))
        .collect();
    Ok(LanguageCatalog {
        decorators,
        array_methods: methods("[3, 1, 2]", method_candidates),
        string_methods: methods("\"abc\"", method_candidates),
        keywords: KEYWORDS.to_vec(),
        globals,
        modules,
    })
}
