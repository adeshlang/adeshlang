use crate::process::run_bounded;
use std::{
    ffi::OsString,
    path::{Component, Path, PathBuf},
    time::Duration,
};
use studio_core::{
    StudioError, StudioResult,
    contracts::{GitCommit, GitFileChange, GitStatus},
};

const GIT_ENV: &[(&str, &str)] = &[
    ("GIT_TERMINAL_PROMPT", "0"),
    ("GCM_INTERACTIVE", "never"),
    ("NO_COLOR", "1"),
];

pub fn find_tool(name: &str, windows_fallbacks: &[&str]) -> Option<PathBuf> {
    let file_name = format!("{name}{}", std::env::consts::EXE_SUFFIX);
    let mut candidates: Vec<PathBuf> = Vec::new();
    if cfg!(windows)
        && let Some(pf) = std::env::var_os("ProgramFiles").map(PathBuf::from)
    {
        for rel in windows_fallbacks {
            candidates.push(pf.join(rel));
        }
    }
    if let Some(paths) = std::env::var_os("PATH") {
        for dir in std::env::split_paths(&paths).filter(|p| p.is_absolute()) {
            candidates.push(dir.join(&file_name));
        }
    }
    candidates.into_iter().find(|p| p.is_file())
}

pub fn git_executable() -> Option<PathBuf> {
    find_tool("git", &["Git\\cmd\\git.exe", "Git\\bin\\git.exe"])
}

fn base_args(read_only: bool) -> Vec<OsString> {
    let mut args = vec![
        "-c".into(),
        "core.fsmonitor=false".into(),
        "-c".into(),
        "core.pager=cat".into(),
    ];
    if read_only {
        args.push("--no-optional-locks".into());
    }
    args
}

async fn run_git(
    exe: &Path,
    root: &Path,
    read_only: bool,
    sub_args: &[OsString],
    timeout_secs: u64,
) -> StudioResult<crate::process::CommandOutput> {
    let mut args = base_args(read_only);
    args.extend_from_slice(sub_args);
    run_bounded(
        exe,
        root,
        &args,
        GIT_ENV,
        Duration::from_secs(timeout_secs),
        512 * 1024,
    )
    .await
}

fn combined_output(out: &crate::process::CommandOutput) -> String {
    let s = out.stdout.trim();
    let e = out.stderr.trim();
    match (s.is_empty(), e.is_empty()) {
        (true, true) => String::new(),
        (false, true) => s.to_string(),
        (true, false) => e.to_string(),
        (false, false) => format!("{s}\n{e}"),
    }
}

pub fn validate_relative_path(raw: &str) -> StudioResult<String> {
    if raw.is_empty() || raw.len() > 1024 || raw.contains('\0') || raw.starts_with('-') {
        return Err(StudioError::new("invalid_request", "Invalid repository file path."));
    }
    let normalized = raw.replace('\\', "/");
    let path = Path::new(&normalized);
    if path.is_absolute()
        || path.components().any(|c| !matches!(c, Component::Normal(_)))
    {
        return Err(StudioError::new("path_outside_root", "Path must stay inside the workspace repository."));
    }
    Ok(normalized)
}

pub fn validate_branch_name(raw: &str) -> StudioResult<String> {
    let name = raw.trim();
    let invalid = name.is_empty()
        || name.len() > 200
        || name.starts_with('-')
        || name.starts_with('.')
        || name.ends_with('/')
        || name.ends_with('.')
        || name.ends_with(".lock")
        || name.contains("..")
        || name.contains("@{")
        || name.chars().any(|c| c.is_control() || matches!(c, ' ' | '\t' | '~' | '^' | ':' | '\\' | '?' | '*' | '['));
    if invalid {
        return Err(StudioError::new("invalid_request", "Invalid Git branch name."));
    }
    Ok(name.to_string())
}

pub async fn status(root: &Path) -> StudioResult<GitStatus> {
    let Some(exe) = git_executable() else {
        return Ok(GitStatus {
            available: false,
            is_repo: false,
            branch: None,
            upstream: None,
            ahead: 0,
            behind: 0,
            detached: false,
            changes: Vec::new(),
            branches: Vec::new(),
            remote_url: None,
            message: Some("Git was not found in PATH or Program Files. Install Git to use Source Control.".into()),
        });
    };

    let inside = run_git(&exe, root, true, &["rev-parse".into(), "--is-inside-work-tree".into()], 10).await?;
    if inside.exit_code != Some(0) || inside.stdout.trim() != "true" {
        return Ok(GitStatus {
            available: true,
            is_repo: false,
            branch: None,
            upstream: None,
            ahead: 0,
            behind: 0,
            detached: false,
            changes: Vec::new(),
            branches: Vec::new(),
            remote_url: None,
            message: Some("This folder is not a Git repository.".into()),
        });
    }

    let raw = run_git(
        &exe,
        root,
        true,
        &["status".into(), "--porcelain=v2".into(), "--branch".into(), "-z".into()],
        15,
    )
    .await?;
    if raw.exit_code != Some(0) {
        return Err(StudioError::new("git_error", combined_output(&raw)));
    }
    let mut parsed = parse_porcelain_v2(&raw.stdout);
    parsed.available = true;
    parsed.is_repo = true;

    if let Ok(branches_out) = run_git(
        &exe,
        root,
        true,
        &["branch".into(), "--format=%(refname:short)".into()],
        10,
    )
    .await
        && branches_out.exit_code == Some(0)
    {
        parsed.branches = branches_out
            .stdout
            .lines()
            .map(str::trim)
            .filter(|l| !l.is_empty())
            .take(200)
            .map(str::to_string)
            .collect();
    }

    if let Ok(remote_out) = run_git(
        &exe,
        root,
        true,
        &["remote".into(), "get-url".into(), "origin".into()],
        10,
    )
    .await
        && remote_out.exit_code == Some(0)
    {
        let url = remote_out.stdout.trim();
        if !url.is_empty() {
            parsed.remote_url = Some(url.to_string());
        }
    }

    Ok(parsed)
}

pub fn parse_porcelain_v2(raw: &str) -> GitStatus {
    let mut branch = None;
    let mut upstream = None;
    let mut ahead = 0u32;
    let mut behind = 0u32;
    let mut detached = false;
    let mut changes = Vec::new();

    let mut records = raw.split('\0');
    while let Some(rec) = records.next() {
        if rec.is_empty() {
            continue;
        }
        if let Some(rest) = rec.strip_prefix("# branch.head ") {
            if rest == "(detached)" {
                detached = true;
                branch = Some("HEAD (detached)".into());
            } else {
                branch = Some(rest.to_string());
            }
        } else if let Some(rest) = rec.strip_prefix("# branch.upstream ") {
            upstream = Some(rest.to_string());
        } else if let Some(rest) = rec.strip_prefix("# branch.ab ") {
            for part in rest.split_whitespace() {
                if let Some(a) = part.strip_prefix('+') {
                    ahead = a.parse().unwrap_or(0);
                } else if let Some(b) = part.strip_prefix('-') {
                    behind = b.parse().unwrap_or(0);
                }
            }
        } else if let Some(rest) = rec.strip_prefix("1 ") {
            let mut fields = rest.splitn(8, ' ');
            let xy = fields.next().unwrap_or("..");
            for _ in 0..6 { let _ = fields.next(); }
            if let Some(path) = fields.next() {
                let mut chars = xy.chars();
                let x = chars.next().unwrap_or('.');
                let y = chars.next().unwrap_or('.');
                push_xy_change(&mut changes, path, x, y, false);
            }
        } else if let Some(rest) = rec.strip_prefix("2 ") {
            let mut fields = rest.splitn(9, ' ');
            let xy = fields.next().unwrap_or("..");
            for _ in 0..7 { let _ = fields.next(); }
            let new_path = fields.next().unwrap_or("");
            let _orig_path = records.next();
            if !new_path.is_empty() {
                let mut chars = xy.chars();
                let x = chars.next().unwrap_or('.');
                let y = chars.next().unwrap_or('.');
                push_xy_change(&mut changes, new_path, x, y, false);
            }
        } else if let Some(rest) = rec.strip_prefix("u ") {
            let mut fields = rest.splitn(10, ' ');
            let xy = fields.next().unwrap_or("UU");
            for _ in 0..8 { let _ = fields.next(); }
            if let Some(path) = fields.next() {
                let mut chars = xy.chars();
                let x = chars.next().unwrap_or('U');
                let y = chars.next().unwrap_or('U');
                push_xy_change(&mut changes, path, x, y, true);
            }
        } else if let Some(path) = rec.strip_prefix("? ") {
            changes.push(GitFileChange {
                path: path.to_string(),
                index_status: "?".into(),
                worktree_status: "?".into(),
                staged: false,
                untracked: true,
                conflicted: false,
            });
        }
    }

    GitStatus {
        available: true,
        is_repo: true,
        branch,
        upstream,
        ahead,
        behind,
        detached,
        changes,
        branches: Vec::new(),
        remote_url: None,
        message: None,
    }
}

fn push_xy_change(changes: &mut Vec<GitFileChange>, path: &str, x: char, y: char, conflicted: bool) {
    changes.push(GitFileChange {
        path: path.to_string(),
        index_status: x.to_string(),
        worktree_status: y.to_string(),
        staged: x != '.' && !conflicted,
        untracked: false,
        conflicted,
    });
}

pub async fn diff(root: &Path, raw_path: &str, staged: bool) -> StudioResult<String> {
    let exe = git_executable().ok_or_else(|| StudioError::new("tool_not_found", "Git is not installed."))?;
    let path = validate_relative_path(raw_path)?;
    let mut args: Vec<OsString> = vec![
        "diff".into(),
        "--no-ext-diff".into(),
        "--no-textconv".into(),
    ];
    if staged {
        args.push("--cached".into());
    }
    args.push("--".into());
    args.push(path.clone().into());
    let out = run_git(&exe, root, true, &args, 15).await?;
    if out.exit_code != Some(0) {
        return Err(StudioError::new("git_error", combined_output(&out)));
    }
    if !out.stdout.is_empty() || staged {
        return Ok(out.stdout);
    }
    // Only synthesize an added-file preview when the file is actually untracked.
    let tracked = run_git(
        &exe,
        root,
        true,
        &["ls-files".into(), "--error-unmatch".into(), "--".into(), path.clone().into()],
        10,
    )
    .await?;
    if tracked.exit_code == Some(0) {
        return Ok(String::new());
    }
    let full = root.join(&path);
    let meta = std::fs::symlink_metadata(&full)?;
    if meta.file_type().is_symlink() || !meta.is_file() {
        return Ok(String::new());
    }
    if meta.len() > 256 * 1024 {
        return Ok(format!("diff --git a/{path} b/{path}\n--- /dev/null\n+++ b/{path}\n@@ -0,0 +1,1 @@\n+[File exceeds 256 KiB preview limit]\n"));
    }
    let bytes = std::fs::read(&full)?;
    if bytes.contains(&0) {
        return Ok(format!("diff --git a/{path} b/{path}\nBinary file {path} (untracked)\n"));
    }
    let text = String::from_utf8_lossy(&bytes);
    let lines: Vec<&str> = text.lines().collect();
    let mut patch = format!("diff --git a/{path} b/{path}\nnew file\n--- /dev/null\n+++ b/{path}\n@@ -0,0 +1,{} @@\n", lines.len());
    for line in lines {
        patch.push('+');
        patch.push_str(line);
        patch.push('\n');
    }
    Ok(patch)
}

pub async fn stage(root: &Path, paths: &[String]) -> StudioResult<String> {
    if paths.is_empty() || paths.len() > 200 {
        return Err(StudioError::new("invalid_request", "Specify between 1 and 200 files to stage."));
    }
    let exe = git_executable().ok_or_else(|| StudioError::new("tool_not_found", "Git is not installed."))?;
    let mut args: Vec<OsString> = vec!["add".into(), "--".into()];
    for raw in paths {
        args.push(validate_relative_path(raw)?.into());
    }
    let out = run_git(&exe, root, false, &args, 20).await?;
    if out.exit_code != Some(0) {
        return Err(StudioError::new("git_error", combined_output(&out)));
    }
    Ok(combined_output(&out))
}

pub async fn stage_all(root: &Path) -> StudioResult<String> {
    let exe = git_executable().ok_or_else(|| StudioError::new("tool_not_found", "Git is not installed."))?;
    let out = run_git(&exe, root, false, &["add".into(), "-A".into()], 20).await?;
    if out.exit_code != Some(0) {
        return Err(StudioError::new("git_error", combined_output(&out)));
    }
    Ok(combined_output(&out))
}

pub async fn unstage(root: &Path, paths: &[String]) -> StudioResult<String> {
    if paths.is_empty() || paths.len() > 200 {
        return Err(StudioError::new("invalid_request", "Specify between 1 and 200 files to unstage."));
    }
    let exe = git_executable().ok_or_else(|| StudioError::new("tool_not_found", "Git is not installed."))?;
    let mut args: Vec<OsString> = vec!["restore".into(), "--staged".into(), "--".into()];
    for raw in paths {
        args.push(validate_relative_path(raw)?.into());
    }
    let out = run_git(&exe, root, false, &args, 20).await?;
    if out.exit_code != Some(0) {
        return Err(StudioError::new("git_error", combined_output(&out)));
    }
    Ok(combined_output(&out))
}

pub async fn discard(root: &Path, raw_path: &str) -> StudioResult<String> {
    let exe = git_executable().ok_or_else(|| StudioError::new("tool_not_found", "Git is not installed."))?;
    let path = validate_relative_path(raw_path)?;
    let out = run_git(&exe, root, false, &["restore".into(), "--".into(), path.into()], 20).await?;
    if out.exit_code != Some(0) {
        return Err(StudioError::new("git_error", combined_output(&out)));
    }
    Ok(combined_output(&out))
}

pub async fn commit(root: &Path, message: &str) -> StudioResult<String> {
    let trimmed = message.trim();
    if trimmed.is_empty() || trimmed.len() > 8192 {
        return Err(StudioError::new("invalid_request", "Commit message must be 1–8192 bytes."));
    }
    let exe = git_executable().ok_or_else(|| StudioError::new("tool_not_found", "Git is not installed."))?;
    let out = run_git(&exe, root, false, &["commit".into(), "-m".into(), trimmed.into()], 30).await?;
    if out.exit_code != Some(0) {
        return Err(StudioError::new("git_error", combined_output(&out)));
    }
    Ok(combined_output(&out))
}

pub async fn log(root: &Path, limit: u32) -> StudioResult<Vec<GitCommit>> {
    let exe = git_executable().ok_or_else(|| StudioError::new("tool_not_found", "Git is not installed."))?;
    let capped = limit.clamp(1, 200);
    let out = run_git(
        &exe,
        root,
        true,
        &[
            "log".into(),
            "--all".into(),
            "--topo-order".into(),
            "--decorate=short".into(),
            format!("-n{capped}").into(),
            "--pretty=format:%H%x1f%h%x1f%an%x1f%ar%x1f%s%x1f%P%x1f%D%x1e".into(),
        ],
        15,
    )
    .await?;
    if out.exit_code != Some(0) {
        let msg = combined_output(&out);
        if msg.contains("does not have any commits yet") {
            return Ok(Vec::new());
        }
        return Err(StudioError::new("git_error", msg));
    }
    Ok(parse_log(&out.stdout))
}

pub fn parse_log(raw: &str) -> Vec<GitCommit> {
    raw.split('\x1e')
        .filter_map(|record| {
            let trimmed = record.trim_matches(['\r', '\n']);
            if trimmed.is_empty() {
                return None;
            }
            let mut parts = trimmed.splitn(7, '\x1f');
            let hash = parts.next()?.to_string();
            let short_hash = parts.next()?.to_string();
            let author = parts.next()?.to_string();
            let date = parts.next()?.to_string();
            let subject = parts.next()?.to_string();
            let parents = parts
                .next()
                .map(|p| p.split_whitespace().map(str::to_string).collect())
                .unwrap_or_default();
            let refs = parts
                .next()
                .map(|r| {
                    r.split(',')
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(str::to_string)
                        .collect()
                })
                .unwrap_or_default();
            Some(GitCommit { hash, short_hash, author, date, subject, parents, refs })
        })
        .collect()
}

pub async fn checkout(root: &Path, raw_branch: &str) -> StudioResult<String> {
    let branch = validate_branch_name(raw_branch)?;
    let exe = git_executable().ok_or_else(|| StudioError::new("tool_not_found", "Git is not installed."))?;
    let out = run_git(&exe, root, false, &["switch".into(), branch.into()], 20).await?;
    if out.exit_code != Some(0) {
        return Err(StudioError::new("git_error", combined_output(&out)));
    }
    Ok(combined_output(&out))
}

pub async fn create_branch(root: &Path, raw_name: &str) -> StudioResult<String> {
    let name = validate_branch_name(raw_name)?;
    let exe = git_executable().ok_or_else(|| StudioError::new("tool_not_found", "Git is not installed."))?;
    let out = run_git(&exe, root, false, &["switch".into(), "-c".into(), name.into()], 20).await?;
    if out.exit_code != Some(0) {
        return Err(StudioError::new("git_error", combined_output(&out)));
    }
    Ok(combined_output(&out))
}

pub async fn pull(root: &Path) -> StudioResult<String> {
    let exe = git_executable().ok_or_else(|| StudioError::new("tool_not_found", "Git is not installed."))?;
    let out = run_git(&exe, root, false, &["pull".into()], 60).await?;
    if out.exit_code != Some(0) {
        return Err(StudioError::new("git_error", combined_output(&out)));
    }
    Ok(combined_output(&out))
}

pub async fn push(root: &Path) -> StudioResult<String> {
    let exe = git_executable().ok_or_else(|| StudioError::new("tool_not_found", "Git is not installed."))?;
    let out = run_git(&exe, root, false, &["push".into()], 60).await?;
    if out.exit_code != Some(0) {
        return Err(StudioError::new("git_error", combined_output(&out)));
    }
    Ok(combined_output(&out))
}

pub async fn init(root: &Path) -> StudioResult<String> {
    let exe = git_executable().ok_or_else(|| StudioError::new("tool_not_found", "Git is not installed."))?;
    let out = run_git(&exe, root, false, &["init".into()], 15).await?;
    if out.exit_code != Some(0) {
        return Err(StudioError::new("git_error", combined_output(&out)));
    }
    Ok(combined_output(&out))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_porcelain_v2_branch_and_changes() {
        let sample = concat!(
            "# branch.head main\0",
            "# branch.upstream origin/main\0",
            "# branch.ab +2 -1\0",
            "1 M. N... 100644 100644 100644 aaa bbb src/main.adesh\0",
            "1 .M N... 100644 100644 100644 ccc ddd README.md\0",
            "2 R. N... 100644 100644 100644 eee fff R100 new name.adesh\0old name.adesh\0",
            "? notes/todo.txt\0"
        );
        let st = parse_porcelain_v2(sample);
        assert_eq!(st.branch.as_deref(), Some("main"));
        assert_eq!(st.upstream.as_deref(), Some("origin/main"));
        assert_eq!(st.ahead, 2);
        assert_eq!(st.behind, 1);
        assert_eq!(st.changes.len(), 4);
        assert!(st.changes[0].staged);
        assert!(!st.changes[1].staged);
        assert_eq!(st.changes[2].path, "new name.adesh");
        assert!(st.changes[3].untracked);
    }

    #[test]
    fn parses_log_records() {
        let sample = "abc123\x1fabc\x1fAlice\x1f2 hours ago\x1fAdd parser\x1fdef456\x1fHEAD -> main, tag: v0.4.0\x1e\ndef456\x1fdef\x1fBob\x1f1 day ago\x1fInitial commit\x1f\x1f\x1e";
        let commits = parse_log(sample);
        assert_eq!(commits.len(), 2);
        assert_eq!(commits[0].short_hash, "abc");
        assert_eq!(commits[0].parents, vec!["def456"]);
        assert_eq!(commits[0].refs, vec!["HEAD -> main", "tag: v0.4.0"]);
        assert_eq!(commits[1].subject, "Initial commit");
        assert!(commits[1].parents.is_empty());
    }

    #[test]
    fn validates_paths_and_branch_names() {
        assert!(validate_relative_path("src/main.adesh").is_ok());
        assert!(validate_relative_path("../escape").is_err());
        assert!(validate_relative_path("-rf").is_err());
        assert!(validate_branch_name("feat/git-panel").is_ok());
        assert!(validate_branch_name("bad branch").is_err());
        assert!(validate_branch_name("bad..ref").is_err());
        assert!(validate_branch_name("HEAD.lock").is_err());
    }

    #[tokio::test]
    async fn exercises_real_git_workflow_in_temp_repo() {
        if git_executable().is_none() {
            return;
        }
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        init(root).await.unwrap();
        let file = root.join("hello.adesh");
        std::fs::write(&file, "print(\"hello\");\n").unwrap();

        let st = status(root).await.unwrap();
        assert!(st.is_repo);
        assert_eq!(st.changes.len(), 1);
        assert!(st.changes[0].untracked);

        let untracked_diff = diff(root, "hello.adesh", false).await.unwrap();
        assert!(untracked_diff.contains("print(\"hello\")"));

        stage(root, &["hello.adesh".into()]).await.unwrap();
        let staged = status(root).await.unwrap();
        assert!(staged.changes[0].staged);

        // Configure repo-local identity so commit works in CI without global config.
        let exe = git_executable().unwrap();
        run_git(&exe, root, false, &["config".into(), "user.name".into(), "Studio Test".into()], 10).await.unwrap();
        run_git(&exe, root, false, &["config".into(), "user.email".into(), "test@example.invalid".into()], 10).await.unwrap();

        commit(root, "Initial test commit").await.unwrap();
        let commits = log(root, 10).await.unwrap();
        assert_eq!(commits.len(), 1);
        assert_eq!(commits[0].subject, "Initial test commit");

        create_branch(root, "feat/temp-check").await.unwrap();
        let on_branch = status(root).await.unwrap();
        assert_eq!(on_branch.branch.as_deref(), Some("feat/temp-check"));
    }
}
