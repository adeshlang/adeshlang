use crate::{git::{find_tool, validate_branch_name}, process::run_bounded};
use std::{ffi::OsString, path::{Path, PathBuf}, time::Duration};
use studio_core::{
    StudioError, StudioResult,
    contracts::{GitHubInfo, GitHubIssue, GitHubPr, GitHubRun},
};

const GH_ENV: &[(&str, &str)] = &[
    ("GH_PROMPT_DISABLED", "1"),
    ("NO_COLOR", "1"),
];

pub fn gh_executable() -> Option<PathBuf> {
    find_tool("gh", &["GitHub CLI\\gh.exe"])
}

async fn run_gh(exe: &Path, root: &Path, args: &[OsString], timeout_secs: u64) -> StudioResult<crate::process::CommandOutput> {
    run_bounded(exe, root, args, GH_ENV, Duration::from_secs(timeout_secs), 512 * 1024).await
}

fn empty_info(available: bool, authenticated: bool, message: impl Into<String>) -> GitHubInfo {
    GitHubInfo {
        available,
        authenticated,
        account: None,
        repo_name: None,
        repo_url: None,
        default_branch: None,
        prs: Vec::new(),
        issues: Vec::new(),
        runs: Vec::new(),
        message: Some(message.into()),
    }
}

pub async fn info(root: &Path) -> StudioResult<GitHubInfo> {
    let Some(exe) = gh_executable() else {
        return Ok(empty_info(false, false, "GitHub CLI (gh) was not found. Install it and run `gh auth login` to enable GitHub integration."));
    };

    let auth = run_gh(&exe, root, &["auth".into(), "status".into()], 12).await?;
    let auth_text = format!("{}\n{}", auth.stdout, auth.stderr);
    if auth.exit_code != Some(0) {
        return Ok(empty_info(true, false, "Not signed in to GitHub CLI. Run `gh auth login` in the Terminal."));
    }
    let account = parse_account(&auth_text);

    let repo = run_gh(
        &exe,
        root,
        &[
            "repo".into(),
            "view".into(),
            "--json".into(),
            "nameWithOwner,url,defaultBranchRef".into(),
        ],
        15,
    )
    .await?;
    if repo.exit_code != Some(0) {
        let mut info = empty_info(true, true, "This folder is not connected to a GitHub repository.");
        info.account = account;
        return Ok(info);
    }

    let (repo_name, repo_url, default_branch) = parse_repo(&repo.stdout);

    let prs = run_gh(
        &exe,
        root,
        &[
            "pr".into(),
            "list".into(),
            "--limit".into(),
            "25".into(),
            "--json".into(),
            "number,title,state,headRefName,baseRefName,author,url,isDraft".into(),
        ],
        15,
    )
    .await
    .ok()
    .filter(|o| o.exit_code == Some(0))
    .map(|o| parse_prs(&o.stdout))
    .unwrap_or_default();

    let issues = run_gh(
        &exe,
        root,
        &[
            "issue".into(),
            "list".into(),
            "--limit".into(),
            "25".into(),
            "--json".into(),
            "number,title,state,author,url".into(),
        ],
        15,
    )
    .await
    .ok()
    .filter(|o| o.exit_code == Some(0))
    .map(|o| parse_issues(&o.stdout))
    .unwrap_or_default();

    let runs = run_gh(
        &exe,
        root,
        &[
            "run".into(),
            "list".into(),
            "--limit".into(),
            "15".into(),
            "--json".into(),
            "databaseId,name,status,conclusion,headBranch,url".into(),
        ],
        15,
    )
    .await
    .ok()
    .filter(|o| o.exit_code == Some(0))
    .map(|o| parse_runs(&o.stdout))
    .unwrap_or_default();

    Ok(GitHubInfo {
        available: true,
        authenticated: true,
        account,
        repo_name,
        repo_url,
        default_branch,
        prs,
        issues,
        runs,
        message: None,
    })
}

pub async fn create_pr(
    root: &Path,
    title: &str,
    body: &str,
    base: Option<&str>,
    draft: bool,
) -> StudioResult<String> {
    let title = title.trim();
    if title.is_empty() || title.len() > 256 {
        return Err(StudioError::new("invalid_request", "Pull request title must be 1–256 bytes."));
    }
    if body.len() > 16 * 1024 {
        return Err(StudioError::new("invalid_request", "Pull request description is limited to 16 KiB."));
    }
    let exe = gh_executable().ok_or_else(|| StudioError::new("tool_not_found", "GitHub CLI (gh) is not installed."))?;
    let mut args: Vec<OsString> = vec![
        "pr".into(),
        "create".into(),
        "--title".into(),
        title.into(),
        "--body".into(),
        body.into(),
    ];
    if let Some(base_branch) = base.filter(|b| !b.trim().is_empty()) {
        args.push("--base".into());
        args.push(validate_branch_name(base_branch)?.into());
    }
    if draft {
        args.push("--draft".into());
    }
    let out = run_gh(&exe, root, &args, 30).await?;
    if out.exit_code != Some(0) {
        let msg = if !out.stderr.trim().is_empty() { out.stderr.trim() } else { out.stdout.trim() };
        return Err(StudioError::new("github_error", msg));
    }
    Ok(out.stdout.trim().to_string())
}

pub fn parse_account(text: &str) -> Option<String> {
    for line in text.lines() {
        if let Some(idx) = line.find("account ") {
            let rest = &line[idx + "account ".len()..];
            let acct = rest.split([' ', '(', '\t']).next().unwrap_or("").trim();
            if !acct.is_empty() {
                return Some(acct.to_string());
            }
        }
    }
    None
}

pub fn parse_repo(json_text: &str) -> (Option<String>, Option<String>, Option<String>) {
    let Ok(val) = serde_json::from_str::<serde_json::Value>(json_text) else {
        return (None, None, None);
    };
    let name = val.get("nameWithOwner").and_then(|v| v.as_str()).map(str::to_string);
    let url = val.get("url").and_then(|v| v.as_str()).map(str::to_string);
    let branch = val.get("defaultBranchRef").and_then(|v| v.get("name")).and_then(|v| v.as_str()).map(str::to_string);
    (name, url, branch)
}

pub fn parse_prs(json_text: &str) -> Vec<GitHubPr> {
    let Ok(items) = serde_json::from_str::<Vec<serde_json::Value>>(json_text) else {
        return Vec::new();
    };
    items.into_iter().filter_map(|v| {
        Some(GitHubPr {
            number: v.get("number")?.as_u64()? as u32,
            title: v.get("title")?.as_str()?.to_string(),
            state: v.get("state").and_then(|x| x.as_str()).unwrap_or("OPEN").to_string(),
            head: v.get("headRefName").and_then(|x| x.as_str()).unwrap_or("").to_string(),
            base: v.get("baseRefName").and_then(|x| x.as_str()).unwrap_or("").to_string(),
            author: v.get("author").and_then(|a| a.get("login")).and_then(|x| x.as_str()).unwrap_or("").to_string(),
            url: v.get("url").and_then(|x| x.as_str()).unwrap_or("").to_string(),
            is_draft: v.get("isDraft").and_then(|x| x.as_bool()).unwrap_or(false),
        })
    }).collect()
}

pub fn parse_issues(json_text: &str) -> Vec<GitHubIssue> {
    let Ok(items) = serde_json::from_str::<Vec<serde_json::Value>>(json_text) else {
        return Vec::new();
    };
    items.into_iter().filter_map(|v| {
        Some(GitHubIssue {
            number: v.get("number")?.as_u64()? as u32,
            title: v.get("title")?.as_str()?.to_string(),
            state: v.get("state").and_then(|x| x.as_str()).unwrap_or("OPEN").to_string(),
            author: v.get("author").and_then(|a| a.get("login")).and_then(|x| x.as_str()).unwrap_or("").to_string(),
            url: v.get("url").and_then(|x| x.as_str()).unwrap_or("").to_string(),
        })
    }).collect()
}

pub fn parse_runs(json_text: &str) -> Vec<GitHubRun> {
    let Ok(items) = serde_json::from_str::<Vec<serde_json::Value>>(json_text) else {
        return Vec::new();
    };
    items.into_iter().filter_map(|v| {
        Some(GitHubRun {
            id: v.get("databaseId")?.as_u64()?,
            name: v.get("name")?.as_str()?.to_string(),
            status: v.get("status").and_then(|x| x.as_str()).unwrap_or("").to_string(),
            conclusion: v.get("conclusion").and_then(|x| x.as_str()).filter(|s| !s.is_empty()).map(str::to_string),
            branch: v.get("headBranch").and_then(|x| x.as_str()).unwrap_or("").to_string(),
            url: v.get("url").and_then(|x| x.as_str()).unwrap_or("").to_string(),
        })
    }).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_gh_account_and_json_payloads() {
        assert_eq!(parse_account("  ✓ Logged in to github.com account octocat (keyring)\n"), Some("octocat".into()));
        let (name, url, branch) = parse_repo(r#"{"nameWithOwner":"org/repo","url":"https://github.com/org/repo","defaultBranchRef":{"name":"main"}}"#);
        assert_eq!(name.as_deref(), Some("org/repo"));
        assert_eq!(url.as_deref(), Some("https://github.com/org/repo"));
        assert_eq!(branch.as_deref(), Some("main"));
        let prs = parse_prs(r#"[{"number":12,"title":"Add diff","state":"OPEN","headRefName":"feat","baseRefName":"main","author":{"login":"octocat"},"url":"https://github.com/org/repo/pull/12","isDraft":true}]"#);
        assert_eq!(prs.len(), 1);
        assert_eq!(prs[0].number, 12);
        assert!(prs[0].is_draft);
        let runs = parse_runs(r#"[{"databaseId":12345678901,"name":"CI","status":"completed","conclusion":"success","headBranch":"main","url":"https://github.com/org/repo/actions/runs/1"}]"#);
        assert_eq!(runs[0].id, 12345678901);
        assert_eq!(runs[0].conclusion.as_deref(), Some("success"));
    }
}
