//! The breakpoints that the client asked for.

use super::source_map;
use serde_json::{Value as Json, json};
use std::collections::HashMap;
use std::sync::Arc;

#[derive(Clone, Debug, PartialEq)]
pub enum HitCount {
    Exactly(u64),
    From(u64),
    After(u64),
    Every(u64),
}

impl HitCount {
    /// `5`, `>= 5`, `> 5` or `% 5`.
    fn parse(text: &str) -> Result<Self, String> {
        let text = text.trim();
        let forms: [(&str, fn(u64) -> Self); 5] = [
            (">=", Self::From),
            (">", Self::After),
            ("%", Self::Every),
            ("==", Self::Exactly),
            ("", Self::Exactly),
        ];
        for (sign, form) in forms {
            if let Some(number) = text.strip_prefix(sign) {
                return match number.trim().parse() {
                    Ok(number) if number > 0 => Ok(form(number)),
                    _ => Err(format!(
                        "`{text}` is not a hit count: use 5, >= 5, > 5 or % 5"
                    )),
                };
            }
        }
        unreachable!("the last form fits everything")
    }

    pub fn allows(&self, hits: u64) -> bool {
        match *self {
            Self::Exactly(count) => hits == count,
            Self::From(count) => hits >= count,
            Self::After(count) => hits > count,
            Self::Every(count) => hits.is_multiple_of(count),
        }
    }
}

#[derive(Clone, Debug)]
pub struct Breakpoint {
    pub id: u64,
    wanted: usize,
    /// The line of the statement at which it stops, once that is known.
    pub line: Option<usize>,
    pub condition: Option<String>,
    pub hit_count: Option<HitCount>,
    pub log: Option<String>,
    pub hits: u64,
    problem: Option<String>,
}

impl Breakpoint {
    fn place(&mut self, file: &str) -> bool {
        let before = (self.line, self.problem.clone());
        if self.line.is_none() && !self.is_invalid() {
            match source_map::lines_of(file) {
                None => self.problem = None,
                Some(lines) => {
                    self.line = lines.range(self.wanted..).next().copied();
                    self.problem = self
                        .line
                        .is_none()
                        .then(|| "There is no statement at or after this line".to_string());
                }
            }
        }
        before != (self.line, self.problem.clone())
    }

    fn is_invalid(&self) -> bool {
        self.wanted == 0
    }

    fn describe(&self, file: &str) -> Json {
        let mut text = json!({
            "id": self.id,
            "verified": self.line.is_some(),
            "line": self.line.unwrap_or(self.wanted),
            "source": source(file),
        });
        if self.line.is_none() {
            let waiting = "The program has not loaded this file yet";
            text["message"] = json!(self.problem.as_deref().unwrap_or(waiting));
        }
        text
    }
}

pub fn source(file: &str) -> Json {
    let name = std::path::Path::new(file)
        .file_name()
        .map_or(file.into(), |name| name.to_string_lossy());
    json!({ "name": name, "path": file })
}

#[derive(Default)]
pub struct Breakpoints {
    files: HashMap<Arc<str>, Vec<Breakpoint>>,
    last_id: u64,
}

impl Breakpoints {
    /// Replaces those of one file. This is what `setBreakpoints` does.
    pub fn set(&mut self, arguments: &Json) -> Result<Json, String> {
        let path = arguments["source"]["path"]
            .as_str()
            .ok_or("a breakpoint needs the path of its file")?;
        let file = source_map::canonical(path).unwrap_or_else(|| Arc::from(path));
        let text = |wanted: &Json, name: &str| {
            let text = wanted[name].as_str().unwrap_or_default().trim();
            (!text.is_empty()).then(|| text.to_string())
        };
        let mut list = Vec::new();
        for wanted in arguments["breakpoints"].as_array().into_iter().flatten() {
            self.last_id += 1;
            let mut breakpoint = Breakpoint {
                id: self.last_id,
                wanted: wanted["line"].as_u64().unwrap_or(0) as usize,
                line: None,
                condition: text(wanted, "condition"),
                hit_count: None,
                log: text(wanted, "logMessage"),
                hits: 0,
                problem: None,
            };
            let hit_count = text(wanted, "hitCondition").map(|text| HitCount::parse(&text));
            match hit_count.transpose() {
                Ok(count) => {
                    breakpoint.hit_count = count;
                    breakpoint.place(&file);
                    list.push((breakpoint.describe(&file), Some(breakpoint)));
                }
                Err(problem) => {
                    let mut text = breakpoint.describe(&file);
                    text["message"] = json!(problem);
                    list.push((text, None));
                }
            }
        }
        let (texts, kept): (Vec<_>, Vec<_>) = list.into_iter().unzip();
        self.files
            .insert(file, kept.into_iter().flatten().collect());
        Ok(json!({ "breakpoints": texts }))
    }

    /// Finds the lines of those in files that were loaded since. Gives the ones
    /// that changed.
    pub fn place_all(&mut self) -> Vec<Json> {
        let mut changed = Vec::new();
        for (file, list) in &mut self.files {
            for breakpoint in list {
                if breakpoint.place(file) {
                    changed.push(breakpoint.describe(file));
                }
            }
        }
        changed
    }

    /// The breakpoints on `line`.
    pub fn at(&self, file: &str, line: usize) -> Vec<Breakpoint> {
        let Some(list) = self.files.get(file) else {
            return Vec::new();
        };
        list.iter()
            .filter(|breakpoint| breakpoint.line == Some(line))
            .cloned()
            .collect()
    }

    /// Counts a visit at which the condition held.
    pub fn count(&mut self, file: &str, id: u64) -> u64 {
        let list = self.files.get_mut(file).into_iter().flatten();
        let mut hits = 0;
        for breakpoint in list.filter(|breakpoint| breakpoint.id == id) {
            breakpoint.hits += 1;
            hits = breakpoint.hits;
        }
        hits
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hit_counts() {
        let allowed = |text: &str| -> Vec<u64> {
            let count = HitCount::parse(text).unwrap();
            (1..=6).filter(|hits| count.allows(*hits)).collect()
        };
        assert_eq!(allowed("3"), [3]);
        assert_eq!(allowed("== 3"), [3]);
        assert_eq!(allowed(">= 5"), [5, 6]);
        assert_eq!(allowed(">5"), [6]);
        assert_eq!(allowed("% 2"), [2, 4, 6]);
        assert!(HitCount::parse("often").is_err());
        assert!(HitCount::parse("0").is_err());
    }
}
