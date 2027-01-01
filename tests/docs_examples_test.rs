//! Runs the examples of the documentation, so that it cannot say what is not true.
//!
//! The words after `adesh` at the start of a code block say how it is checked:
//!
//! - nothing: the program gives the same output in the interpreter, both JITs
//!   and as an executable
//! - `jit`: in the interpreter and both JITs
//! - `interpreter`: in the interpreter only
//! - `test`: `adesh test` passes
//! - `check`: it is valid, but not started (servers and the like)
//! - `no-run`: not checked, as it needs other files, shows an error while it
//!   runs, or is a design
//! - `fails=TEXT`: the compiler refuses it on every engine and prints TEXT
//!
//! A block that starts with `text output` right after it is what it prints.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};

struct Example {
    place: String,
    how: String,
    code: String,
    output: Option<String>,
}

fn root() -> &'static Path {
    Path::new(env!("CARGO_MANIFEST_DIR"))
}

fn markdown_files(dir: &Path, files: &mut Vec<PathBuf>) {
    for entry in std::fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            markdown_files(&path, files);
        } else if path.extension().is_some_and(|e| e == "md") {
            files.push(path);
        }
    }
}

fn examples(file: &Path) -> Vec<Example> {
    let text = std::fs::read_to_string(file).unwrap();
    let name = file.strip_prefix(root()).unwrap().display().to_string();
    let mut found: Vec<Example> = Vec::new();
    let mut is_next_output = false;
    let mut lines = text.lines().enumerate();
    while let Some((number, line)) = lines.next() {
        let Some(info) = line.strip_prefix("```") else {
            // A short sentence may stand between a program and its output.
            is_next_output &= !line.starts_with('#');
            continue;
        };
        let body: Vec<&str> = lines
            .by_ref()
            .map(|(_, line)| line)
            .take_while(|line| !line.starts_with("```"))
            .collect();
        let body = body.join("\n");
        if info == "text output" {
            assert!(is_next_output, "{name}:{}: no program", number + 1);
            found.last_mut().unwrap().output = Some(body);
            is_next_output = false;
        } else if let Some(how) = info.strip_prefix("adesh") {
            found.push(Example {
                place: format!("{name}:{}", number + 1),
                how: how.trim().to_string(),
                code: body,
                output: None,
            });
            is_next_output = true;
        } else {
            is_next_output = false;
        }
    }
    found
}

fn run(program: &Path, args: &[&str], dir: &Path) -> (bool, String, String) {
    let out = Command::new(program)
        .args(args)
        .current_dir(dir)
        .env("NO_COLOR", "1")
        .output()
        .unwrap();
    (
        out.status.success(),
        String::from_utf8_lossy(&out.stdout).trim_end().to_string(),
        String::from_utf8_lossy(&out.stderr).to_string(),
    )
}

fn check(example: &Example, runtime: bool) -> Result<(), String> {
    let adesh = Path::new(env!("CARGO_BIN_EXE_adesh"));
    let dir = tempfile::tempdir().unwrap();
    let dir = dir.path();
    std::fs::write(dir.join("main.adesh"), &example.code).unwrap();
    let plain = ["--quiet", "--no-color", "main.adesh"];
    let with = |first: &[&'static str]| -> Vec<&'static str> {
        first.iter().chain(&plain).copied().collect()
    };

    match example.how.as_str() {
        "test" => {
            let (ok, out, err) = run(adesh, &["test", "main.adesh", "--no-color"], dir);
            return ok.then_some(()).ok_or(out + &err);
        }
        "no-run" => return Ok(()),
        "check" => {
            let (ok, out, err) = run(adesh, &["check", "main.adesh"], dir);
            return ok.then_some(()).ok_or(out + &err);
        }
        _ => {}
    }

    let jits = ["--njit", "--adesh-njit"];
    if let Some(expected) = example.how.strip_prefix("fails=") {
        for engine in ["--interpreter"].iter().chain(&jits) {
            let (ok, out, err) = run(adesh, &with(&["run", engine]), dir);
            if ok || !(out.clone() + &err).contains(expected) {
                return Err(format!("{engine} should refuse it: {out}{err}"));
            }
        }
        return Ok(());
    }

    let (ok, expected, err) = run(adesh, &with(&["run", "--interpreter"]), dir);
    if !ok || err.contains("error") {
        return Err(format!("the interpreter failed: {expected}\n{err}"));
    }
    if let Some(output) = &example.output
        && output.trim_end() != expected
    {
        return Err(format!("it prints:\n{expected}"));
    }
    match example.how.as_str() {
        "interpreter" => return Ok(()),
        "" | "jit" => {}
        other => return Err(format!("unknown kind `{other}`")),
    }
    for engine in jits {
        let (_, out, err) = run(adesh, &with(&["run", engine]), dir);
        if out != expected {
            return Err(format!("{engine} prints:\n{out}\n{err}"));
        }
    }
    if example.how.is_empty() && runtime {
        let (ok, out, err) = run(adesh, &["build", "-O2", "main.adesh", "-o", "program"], dir);
        if !ok {
            return Err(format!("no executable: {out}{err}"));
        }
        let program = ["program", "program.exe"].map(|name| dir.join(name));
        let program = program.iter().find(|p| p.exists()).unwrap();
        let (_, out, err) = run(program, &[], dir);
        if out != expected {
            return Err(format!("the executable prints:\n{out}\n{err}"));
        }
    }
    Ok(())
}

#[test]
fn examples_in_the_documentation_work() {
    let mut files = vec![root().join("Readme.md")];
    markdown_files(&root().join("docs"), &mut files);
    files.sort();
    let filter = std::env::var("ADESH_DOCS").unwrap_or_default();
    let examples: Vec<Example> = files
        .iter()
        .flat_map(|file| examples(file))
        .filter(|example| example.place.contains(&filter))
        .collect();
    assert!(!examples.is_empty());

    let built = Path::new(env!("CARGO_BIN_EXE_adesh")).with_file_name("x");
    let runtime = ["libadesh_runtime.a", "adesh_runtime.lib"]
        .iter()
        .any(|name| built.with_file_name(name).exists());
    if !runtime {
        eprintln!("executables are not checked: run `cargo build -p adesh-runtime` first");
    }

    let next = AtomicUsize::new(0);
    let failures = Mutex::new(Vec::new());
    std::thread::scope(|scope| {
        for _ in 0..std::thread::available_parallelism().map_or(2, |n| n.get()) {
            scope.spawn(|| {
                while let Some(example) = examples.get(next.fetch_add(1, Ordering::Relaxed)) {
                    if let Err(why) = check(example, runtime) {
                        let place = &example.place;
                        failures.lock().unwrap().push(format!("{place}: {why}"));
                    }
                }
            });
        }
    });
    let failures = failures.into_inner().unwrap();
    assert!(
        failures.is_empty(),
        "{} of {} examples:\n\n{}",
        failures.len(),
        examples.len(),
        failures.join("\n\n")
    );
    println!("{} examples", examples.len());
}

/// The name GitHub gives to a heading.
fn anchor(heading: &str) -> String {
    heading
        .trim_start_matches('#')
        .trim()
        .to_lowercase()
        .chars()
        .filter(|c| c.is_alphanumeric() || matches!(c, ' ' | '-' | '_'))
        .map(|c| if c == ' ' { '-' } else { c })
        .collect()
}

/// The lines that are not in a code block.
fn prose(text: &str) -> Vec<&str> {
    let mut is_code = false;
    text.lines()
        .filter(|line| {
            let is_fence = line.trim_start().starts_with("```");
            is_code ^= is_fence;
            !is_code && !is_fence
        })
        .collect()
}

#[test]
fn links_in_the_documentation_lead_somewhere() {
    let mut files: Vec<PathBuf> = ["Readme.md", "llms.txt", "SECURITY.md", "CONTRIBUTING.md"]
        .map(|name| root().join(name))
        .to_vec();
    files.push(root().join("examples/README.md"));
    files.push(root().join("doc_status/README.md"));
    markdown_files(&root().join("docs"), &mut files);
    let mut broken = Vec::new();
    for file in &files {
        let text = std::fs::read_to_string(file).unwrap();
        for link in prose(&text).iter().flat_map(|l| l.split("](").skip(1)) {
            let link = link.split([')', ' ']).next().unwrap().replace("%20", " ");
            if link.contains("://") || link.starts_with("mailto:") {
                continue;
            }
            let (path, section) = link.split_once('#').unwrap_or((&link, ""));
            let target = match path {
                "" => file.clone(),
                path => file.parent().unwrap().join(path),
            };
            let has_section = || {
                let text = std::fs::read_to_string(&target).unwrap_or_default();
                text.contains(&format!("<a id=\"{section}\">"))
                    || prose(&text)
                        .iter()
                        .any(|line| line.starts_with('#') && anchor(line) == section)
            };
            if !target.exists() || (!section.is_empty() && !has_section()) {
                let name = file.strip_prefix(root()).unwrap().display();
                broken.push(format!("{name}: {link}"));
            }
        }
    }
    assert!(broken.is_empty(), "broken links:\n{}", broken.join("\n"));
}
