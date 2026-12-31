use crate::process::{run_bounded, strip_ansi};
use std::{ffi::OsString, path::Path, time::Duration};
use studio_core::{
    StudioError, StudioResult,
    contracts::{AdlCommand, AdlEdge, AdlPackage, AdlStatus},
};

fn validate_package_name(raw: &str) -> StudioResult<String> {
    let name = raw.trim();
    if name.is_empty()
        || name.len() > 128
        || name.starts_with('-')
        || !name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.' | '/'))
    {
        return Err(StudioError::new(
            "invalid_request",
            "Package name must use letters, digits, '_', '-', '.', or '/' and not start with '-'.",
        ));
    }
    Ok(name.to_string())
}

fn validate_version_req(raw: &str) -> StudioResult<String> {
    let req = raw.trim();
    if req.is_empty()
        || req.len() > 64
        || req.starts_with('-')
        || req.chars().any(|c| c.is_control() || c.is_whitespace())
    {
        return Err(StudioError::new(
            "invalid_request",
            "Version requirement must not contain spaces, control characters, or start with '-'.",
        ));
    }
    Ok(req.to_string())
}

fn empty_status(available: bool, has_manifest: bool, message: impl Into<String>) -> AdlStatus {
    AdlStatus {
        available,
        has_manifest,
        project_name: None,
        project_version: None,
        info_text: String::new(),
        tree_text: String::new(),
        packages: Vec::new(),
        nodes: Vec::new(),
        edges: Vec::new(),
        message: Some(message.into()),
    }
}

fn has_manifest(root: &Path) -> bool {
    root.join("adesh.adl").is_file() || root.join("Adesh.adl").is_file()
}

pub async fn status(executable: Option<&Path>, root: &Path) -> StudioResult<AdlStatus> {
    let Some(exe) = executable else {
        return Ok(empty_status(
            false,
            has_manifest(root),
            "adl executable was not found in your installed Adesh toolchain.",
        ));
    };
    if !has_manifest(root) {
        return Ok(empty_status(
            true,
            false,
            "No adesh.adl manifest found in this workspace root.",
        ));
    }

    let info_out = run_bounded(exe, root, &["info".into()], &[], Duration::from_secs(15), 256 * 1024).await?;
    let info_text = strip_ansi(info_out.stdout.trim());
    let (project_name, project_version) = parse_info(&info_text);

    let list_out = run_bounded(exe, root, &["list".into()], &[], Duration::from_secs(15), 256 * 1024).await?;
    let tree_out = run_bounded(exe, root, &["tree".into()], &[], Duration::from_secs(15), 256 * 1024).await?;
    let graph_out = run_bounded(exe, root, &["graph".into()], &[], Duration::from_secs(15), 256 * 1024).await?;

    let tree_text = strip_ansi(tree_out.stdout.trim());
    let graph_text = strip_ansi(graph_out.stdout.trim());
    let list_text = strip_ansi(list_out.stdout.trim());

    let mut packages = parse_tree(&tree_text);
    if packages.is_empty() && list_out.exit_code == Some(0) {
        packages = parse_list(&list_text);
    }
    let (nodes, edges) = parse_graph(&graph_text);

    let message = if info_out.exit_code != Some(0) && !info_out.stderr.trim().is_empty() {
        Some(strip_ansi(info_out.stderr.trim()))
    } else if graph_out.exit_code != Some(0) && !graph_out.stderr.trim().is_empty() {
        Some(strip_ansi(graph_out.stderr.trim()))
    } else {
        None
    };

    Ok(AdlStatus {
        available: true,
        has_manifest: true,
        project_name,
        project_version,
        info_text,
        tree_text,
        packages,
        nodes,
        edges,
        message,
    })
}

pub async fn run_command(
    executable: &Path,
    root: &Path,
    command: AdlCommand,
    package: Option<&str>,
    version: Option<&str>,
) -> StudioResult<(String, String)> {
    let mut args: Vec<OsString> = Vec::new();
    let summary = match command {
        AdlCommand::Install => {
            args.push("install".into());
            "Ran adl install".to_string()
        }
        AdlCommand::Update => {
            args.push("update".into());
            "Ran adl update".to_string()
        }
        AdlCommand::Clean => {
            args.push("clean".into());
            "Ran adl clean".to_string()
        }
        AdlCommand::Add => {
            let name = validate_package_name(package.unwrap_or(""))?;
            args.push("add".into());
            args.push(name.clone().into());
            if let Some(req) = version.filter(|v| !v.trim().is_empty()) {
                args.push(validate_version_req(req)?.into());
            }
            format!("Added {name}")
        }
        AdlCommand::Remove => {
            let name = validate_package_name(package.unwrap_or(""))?;
            args.push("remove".into());
            args.push(name.clone().into());
            format!("Removed {name}")
        }
        AdlCommand::Why => {
            let name = validate_package_name(package.unwrap_or(""))?;
            args.push("why".into());
            args.push(name.clone().into());
            format!("Dependency info for {name}")
        }
    };

    let timeout = if matches!(command, AdlCommand::Install | AdlCommand::Update) { 60 } else { 20 };
    let out = run_bounded(executable, root, &args, &[], Duration::from_secs(timeout), 512 * 1024).await?;
    let combined = if out.stderr.trim().is_empty() {
        out.stdout
    } else if out.stdout.trim().is_empty() {
        out.stderr
    } else {
        format!("{}\n{}", out.stdout.trim(), out.stderr.trim())
    };
    let clean = strip_ansi(combined.trim());
    if out.exit_code != Some(0) {
        return Err(StudioError::new(
            "adl_error",
            if clean.is_empty() { format!("adl command exited with code {:?}.", out.exit_code) } else { clean },
        ));
    }
    Ok((summary, clean))
}

pub fn parse_info(text: &str) -> (Option<String>, Option<String>) {
    let mut name = None;
    let mut version = None;
    for line in text.lines() {
        if let Some(rest) = line.strip_prefix("Name:") {
            let v = rest.trim();
            if !v.is_empty() { name = Some(v.to_string()); }
        } else if let Some(rest) = line.strip_prefix("Version:") {
            let v = rest.trim();
            if !v.is_empty() { version = Some(v.to_string()); }
        }
    }
    (name, version)
}

pub fn parse_tree(text: &str) -> Vec<AdlPackage> {
    let mut out = Vec::new();
    let mut started = false;
    for line in text.lines() {
        if line.starts_with("===") {
            started = true;
            continue;
        }
        if line.starts_with("Dependency Tree:") {
            continue;
        }
        if !started && text.contains("Dependency Tree:") {
            continue;
        }
        let trimmed_end = line.trim_end();
        if trimmed_end.is_empty() {
            continue;
        }
        let spaces = trimmed_end.bytes().take_while(|b| *b == b' ').count();
        let depth = (spaces / 2) as u32;
        if depth == 0 && out.is_empty() && !trimmed_end.contains(' ') {
            // Root project line; skip it from the dependency list.
            continue;
        }
        let content = trimmed_end.trim_start();
        let (content, source) = if let Some(open) = content.rfind(" [") {
            if let Some(close) = content[open + 2..].find(']') {
                (content[..open].trim(), Some(content[open + 2..open + 2 + close].to_string()))
            } else {
                (content, None)
            }
        } else {
            (content, None)
        };
        let mut parts = content.split_whitespace();
        let Some(name) = parts.next() else { continue; };
        let version = parts.next().unwrap_or("").to_string();
        out.push(AdlPackage {
            name: name.to_string(),
            version,
            source,
            depth,
        });
    }
    out
}

pub fn parse_list(text: &str) -> Vec<AdlPackage> {
    let mut out = Vec::new();
    for line in text.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with("Packages in ") || trimmed.starts_with("===") || trimmed.starts_with("(root)") {
            continue;
        }
        let mut parts = trimmed.split_whitespace();
        let Some(name) = parts.next() else { continue; };
        let version = parts.next().unwrap_or("").to_string();
        out.push(AdlPackage { name: name.to_string(), version, source: None, depth: 1 });
    }
    out
}

pub fn parse_graph(text: &str) -> (Vec<String>, Vec<AdlEdge>) {
    let mut nodes: Vec<String> = Vec::new();
    let mut edges: Vec<AdlEdge> = Vec::new();
    let push_node = |n: &str, nodes: &mut Vec<String>| {
        if !n.is_empty() && !nodes.iter().any(|existing| existing == n) {
            nodes.push(n.to_string());
        }
    };
    for line in text.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with("Dependency Graph:") || trimmed.starts_with("===") {
            continue;
        }
        let Some((from, rest)) = trimmed.split_once("->") else { continue; };
        let from = from.trim();
        if from.is_empty() {
            continue;
        }
        push_node(from, &mut nodes);
        for target in rest.split(',') {
            let to = target.trim();
            if !to.is_empty() {
                push_node(to, &mut nodes);
                edges.push(AdlEdge { from: from.to_string(), to: to.to_string() });
            }
        }
    }
    (nodes, edges)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_adl_info_tree_and_graph() {
        let info = "Project Information:\n====================\nName:         demo\nVersion:      0.2.0\n";
        assert_eq!(parse_info(info), (Some("demo".into()), Some("0.2.0".into())));

        let tree = "Dependency Tree:\n================\ndemo\n  http 1.0.0 [path]\n    tls 0.4.2 [registry]\n  json 2.1.0 [local]\n";
        let pkgs = parse_tree(tree);
        assert_eq!(pkgs.len(), 3);
        assert_eq!(pkgs[0].name, "http");
        assert_eq!(pkgs[0].source.as_deref(), Some("path"));
        assert_eq!(pkgs[1].depth, 2);
        assert_eq!(pkgs[2].name, "json");

        let graph = "Dependency Graph:\n==================\ndemo -> http@1.0.0, json@2.1.0\nhttp@1.0.0 -> tls@0.4.2\n";
        let (nodes, edges) = parse_graph(graph);
        assert_eq!(nodes, vec!["demo", "http@1.0.0", "json@2.1.0", "tls@0.4.2"]);
        assert_eq!(edges.len(), 3);
        assert_eq!(edges[2].from, "http@1.0.0");
        assert_eq!(edges[2].to, "tls@0.4.2");
    }

    #[test]
    fn validates_package_names_and_versions() {
        assert!(validate_package_name("my_pkg-1.0").is_ok());
        assert!(validate_package_name("-bad").is_err());
        assert!(validate_package_name("bad pkg").is_err());
        assert!(validate_version_req("^1.2.3").is_ok());
        assert!(validate_version_req("--flag").is_err());
    }
}
