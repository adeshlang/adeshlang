//! Names the runtime provides, generated from the runtime itself.
//!
//! `data/language_catalog.json` is written by `examples/language_catalog.rs`;
//! `tests/catalog.rs` fails when it is out of date.

use once_cell::sync::Lazy;
use serde::Deserialize;
use std::collections::BTreeMap;

#[derive(Debug, Deserialize)]
pub struct Member {
    pub kind: String,
    pub params: Option<Vec<String>>,
    pub returns: Option<String>,
    pub doc: Option<String>,
    #[serde(default)]
    pub members: BTreeMap<String, Member>,
}

impl Member {
    pub fn is_callable(&self) -> bool {
        self.kind == "function"
    }

    /// The declaration to show. Native functions do not record parameters,
    /// so theirs are shown as unknown rather than guessed.
    pub fn signature(&self, name: &str) -> String {
        if !self.is_callable() {
            return format!("{} {name}", self.kind);
        }
        let params = match &self.params {
            Some(params) => params.join(", "),
            None => "…".to_string(),
        };
        match &self.returns {
            Some(returns) => format!("fn {name}({params}): {returns}"),
            None => format!("fn {name}({params})"),
        }
    }
}

#[derive(Debug, Deserialize)]
pub struct Catalog {
    pub keywords: Vec<String>,
    pub decorators: BTreeMap<String, String>,
    pub array_methods: Vec<String>,
    pub string_methods: Vec<String>,
    pub globals: BTreeMap<String, Member>,
    pub modules: BTreeMap<String, Member>,
}

static CATALOG: Lazy<Catalog> = Lazy::new(|| {
    serde_json::from_str(include_str!("../data/language_catalog.json"))
        .expect("the checked-in catalog is valid")
});

pub fn catalog() -> &'static Catalog {
    &CATALOG
}

/// Modules the runtime only imports whole: `import "Math";` works, while
/// `import { sqrt } from "Math";` looks for a file of that name.
const WHOLE_IMPORT_ONLY: &[&str] = &[
    "Collections",
    "Math",
    "Parallel",
    "Process",
    "Simd",
    "Time",
    "cmath",
];

impl Catalog {
    pub fn is_whole_import_only(&self, path: &str) -> bool {
        WHOLE_IMPORT_ONLY.contains(&path.strip_prefix("std:").unwrap_or(path))
    }

    /// A module by import path, with or without `std:` and in any case the
    /// runtime accepts.
    pub fn module(&self, path: &str) -> Option<(&str, &Member)> {
        let bare = path.strip_prefix("std:").unwrap_or(path);
        let find = |wanted: &str| {
            self.modules
                .get_key_value(wanted)
                .map(|(name, module)| (name.as_str(), module))
        };
        find(path).or_else(|| find(bare)).or_else(|| {
            self.modules
                .iter()
                .find(|(name, _)| name.eq_ignore_ascii_case(bare))
                .map(|(name, module)| (name.as_str(), module))
        })
    }

    /// What can follow `Name.` once the module is imported: its exports, and
    /// the static members of the class that shares its name.
    pub fn members(&self, path: &str) -> Vec<(&str, &Member)> {
        let Some((name, module)) = self.module(path) else {
            return Vec::new();
        };
        let mut all: BTreeMap<&str, &Member> = BTreeMap::new();
        for (member, described) in &module.members {
            all.insert(member, described);
        }
        if let Some(class) = module.members.get(name) {
            for (member, described) in &class.members {
                all.insert(member, described);
            }
        }
        all.into_iter().collect()
    }
}
