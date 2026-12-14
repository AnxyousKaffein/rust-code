//! Filesystem snapshots (`Snapshot` service subset): a shadow git repository
//! per project under `<data>/snapshot/<project-id>/<hash>` seeded from the
//! source repo index, capturing worktree trees per scope. `capture` returns
//! the tree id; `files`/`diff` compare trees; `restore` checks files out of
//! a tree. Best-effort like TS: any failure yields `None`/empty.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::process::Stdio;

use opencode_util::error;
use ring::digest::{SHA1_FOR_LEGACY_USE_ONLY, digest};
use tokio::process::Command;

struct Repo {
    source_worktree: PathBuf,
    source_git_dir: PathBuf,
    shadow_dir: PathBuf,
}

fn hash_fast(value: &str) -> String {
    // Mirrors the wire identity hash (SHA-1 hex), like TS `Hash.fast` for paths.
    let bytes = digest(&SHA1_FOR_LEGACY_USE_ONLY, value.as_bytes());
    bytes.as_ref().iter().map(|byte| format!("{byte:02x}")).collect()
}

async fn git(cwd: &Path, git_dir: Option<&Path>, work_tree: Option<&Path>, args: &[&str]) -> Option<String> {
    let mut command = Command::new("git");
    command.arg("--no-pager");
    if let Some(dir) = git_dir {
        command.arg("--git-dir").arg(dir);
    }
    if let Some(tree) = work_tree {
        command.arg("--work-tree").arg(tree);
    }
    command.args(args).current_dir(cwd);
    command
        .env_remove("OPENCODE_PASSWORD")
        .env_remove("OPENCODE_SERVER_PASSWORD")
        .env("GIT_NO_LAZY_FETCH", "1")
        .env("GIT_ALLOW_PROTOCOL", "")
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .kill_on_drop(true);
    let output = command.output().await.ok()?;
    output.status.success().then(|| String::from_utf8_lossy(&output.stdout).into_owned())
}

async fn git_status(
    cwd: &Path,
    git_dir: Option<&Path>,
    work_tree: Option<&Path>,
    args: &[&str],
) -> Option<(bool, String)> {
    let mut command = Command::new("git");
    command.arg("--no-pager");
    if let Some(dir) = git_dir {
        command.arg("--git-dir").arg(dir);
    }
    if let Some(tree) = work_tree {
        command.arg("--work-tree").arg(tree);
    }
    command.args(args).current_dir(cwd);
    command
        .env_remove("OPENCODE_PASSWORD")
        .env_remove("OPENCODE_SERVER_PASSWORD")
        .env("GIT_NO_LAZY_FETCH", "1")
        .env("GIT_ALLOW_PROTOCOL", "")
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .kill_on_drop(true);
    let output = command.output().await.ok()?;
    Some((output.status.success(), String::from_utf8_lossy(&output.stdout).into_owned()))
}

/// Discover the source repo for `root` (nearest `.git` ancestor) and ensure
/// the shadow snapshot repo exists seeded with the source index.
async fn shadow_repo(root: &str, project_id: &str) -> Option<Repo> {
    let canonical = tokio::fs::canonicalize(root).await.ok()?;
    let mut source_git_dir: Option<PathBuf> = None;
    let mut worktree: Option<PathBuf> = None;
    for ancestor in canonical.ancestors() {
        let dotgit = ancestor.join(".git");
        if tokio::fs::try_exists(&dotgit).await.unwrap_or(false) {
            if dotgit.is_dir() {
                worktree = Some(ancestor.to_path_buf());
                source_git_dir = Some(dotgit);
            } else if let Ok(text) = tokio::fs::read_to_string(&dotgit).await
                && let Some(rest) = text.trim().strip_prefix("gitdir: ")
            {
                let resolved = if Path::new(rest).is_absolute() { PathBuf::from(rest) } else { ancestor.join(rest) };
                worktree = Some(ancestor.to_path_buf());
                source_git_dir = Some(resolved);
            }
            break;
        }
    }
    let (worktree, source_git_dir) = (worktree?, source_git_dir?);
    let data = opencode_local::paths::Paths::from_env().ok()?.data;
    let shadow_dir = data.join("snapshot").join(project_id).join(hash_fast(&worktree.to_string_lossy()));
    if !shadow_dir.join("HEAD").exists() {
        tokio::fs::create_dir_all(&shadow_dir).await.ok()?;
        // `git init` with the shadow as git dir, sharing the source worktree.
        git(&worktree, Some(&shadow_dir), Some(&worktree), &["init", "--quiet"]).await?;
        // Seed alternates to the source object store is unnecessary: capture
        // adds every in-scope file fresh, which is correct but slower than TS.
        // Copy the source index so tracked state starts reconciled.
        let source_index = source_git_dir.join("index");
        if source_index.exists() {
            let _ = tokio::fs::copy(&source_index, shadow_dir.join("index")).await;
        }
        let _ = git(&worktree, Some(&shadow_dir), Some(&worktree), &["config", "core.untrackedCache", "false"]).await;
        let _ = git(&worktree, Some(&shadow_dir), Some(&worktree), &["config", "core.fsmonitor", "false"]).await;
    }
    Some(Repo { source_worktree: worktree, source_git_dir, shadow_dir })
}

/// Scope of `root` relative to the worktree (`.` for the root itself).
fn scope_of(worktree: &Path, root: &Path) -> Option<String> {
    let canonical = std::fs::canonicalize(root).ok()?;
    let relative = canonical.strip_prefix(std::fs::canonicalize(worktree).ok()?).ok()?;
    let text = relative.to_string_lossy().replace('\\', "/");
    Some(if text.is_empty() { ".".into() } else { text })
}

/// Capture the current tree for `root`'s scope; `None` when snapshots are
/// unavailable (non-git project, root/home location, or any git failure).
pub(super) async fn capture(root: &str, project_id: &str) -> Option<String> {
    let repo = match shadow_repo(root, project_id).await {
        Some(repo) => repo,
        None => {
            return None;
        }
    };
    if repo.source_worktree == Path::new("/") {
        return None;
    }
    let scope = match scope_of(&repo.source_worktree, Path::new(root)) {
        Some(scope) => scope,
        None => {
            return None;
        }
    };
    let excl = repo.source_git_dir.join("info").join("exclude");
    let mut args: Vec<String> = vec!["add".into(), "-A".into(), "--".into()];
    if scope == "." {
        args.push(".".into());
    } else {
        args.push(scope.clone());
    }
    // Untracked files over 2 MiB are skipped like TS (`maximumUntrackedFileBytes`).
    // Plain `git add -A` would include them; reconcile by removing oversized
    // untracked entries from the index afterwards.
    let arg_refs: Vec<&str> = args.iter().map(String::as_str).collect();
    git(&repo.source_worktree, Some(&repo.shadow_dir), Some(&repo.source_worktree), &arg_refs).await?;
    let _ = &excl;
    prune_oversized(&repo).await;
    let tree =
        match git(&repo.source_worktree, Some(&repo.shadow_dir), Some(&repo.source_worktree), &["write-tree"]).await {
            Some(tree) => tree,
            None => {
                return None;
            }
        };
    Some(tree.trim().to_owned())
}

async fn prune_oversized(repo: &Repo) {
    let Some(listing) = git(
        &repo.source_worktree,
        Some(&repo.shadow_dir),
        Some(&repo.source_worktree),
        &["ls-files", "--others", "--exclude-standard", "-z"],
    )
    .await
    else {
        return;
    };
    let mut remove: Vec<String> = Vec::new();
    for name in listing.split('\0').filter(|name| !name.is_empty()) {
        let path = repo.source_worktree.join(name);
        if let Ok(meta) = std::fs::metadata(&path)
            && meta.is_file()
            && meta.len() > 2 * 1024 * 1024
        {
            remove.push(name.to_owned());
        }
    }
    if !remove.is_empty() {
        let mut args: Vec<&str> = vec!["rm", "--cached", "--ignore-unmatch", "-r", "--"];
        args.extend(remove.iter().map(String::as_str));
        let _ = git(&repo.source_worktree, Some(&repo.shadow_dir), Some(&repo.source_worktree), &args).await;
    }
}

/// Source-repo ignored paths among `paths` (dropped from diffs like TS).
async fn ignored(repo: &Repo, paths: &[String]) -> HashSet<String> {
    if paths.is_empty() {
        return HashSet::new();
    }
    // `git check-ignore` exits 0 when any path is ignored; feed via stdin-less args is
    // bounds-risky, so query one by one for the (small) changed set.
    let mut out = HashSet::new();
    for path in paths {
        if let Some((ok, _)) = git_status(
            &repo.source_worktree,
            Some(&repo.source_git_dir),
            Some(&repo.source_worktree),
            &["check-ignore", "-q", "--", path],
        )
        .await
            && ok
        {
            out.insert(path.clone());
        }
    }
    out
}

/// Paths changed between two trees (`Snapshot.files`), ignores dropped.
pub(super) async fn files(root: &str, project_id: &str, from: &str, to: &str) -> Vec<String> {
    let Some(repo) = shadow_repo(root, project_id).await else { return Vec::new() };
    let Some(text) = git(
        &repo.source_worktree,
        Some(&repo.shadow_dir),
        Some(&repo.source_worktree),
        &["diff-tree", "--no-commit-id", "--name-only", "-r", from, to],
    )
    .await
    else {
        return Vec::new();
    };
    let mut changed: Vec<String> = text.lines().filter(|line| !line.is_empty()).map(ToOwned::to_owned).collect();
    if changed.is_empty() {
        return changed;
    }
    let skipped = ignored(&repo, &changed).await;
    changed.retain(|path| !skipped.contains(path));
    changed
}

/// Per-file diffs between two trees (`Snapshot.diff`) with unified patches.
pub(super) async fn diff(
    root: &str,
    project_id: &str,
    from: &str,
    to: &str,
    context: i64,
    paths: Option<&[String]>,
) -> Vec<opencode_api_types::FileDiffInfo> {
    if matches!(paths, Some(list) if list.is_empty()) {
        return Vec::new();
    }
    let Some(repo) = shadow_repo(root, project_id).await else {
        return Vec::new();
    };
    let mut args: Vec<String> = vec![
        "diff-tree".into(),
        "--no-commit-id".into(),
        "-p".into(),
        format!("-U{context}"),
        "-r".into(),
        from.to_owned(),
        to.to_owned(),
    ];
    if let Some(list) = paths {
        args.push("--".into());
        args.extend(list.iter().cloned());
    }
    let arg_refs: Vec<&str> = args.iter().map(String::as_str).collect();
    let Some(text) = git(&repo.source_worktree, Some(&repo.shadow_dir), Some(&repo.source_worktree), &arg_refs).await
    else {
        return Vec::new();
    };
    let all = parse_patch(&text);
    if all.is_empty() {
        return Vec::new();
    }
    let names: Vec<String> = all.iter().map(|diff| diff.file.clone()).collect();
    let skipped = ignored(&repo, &names).await;
    all.into_iter()
        .filter(|diff| !skipped.contains(&diff.file))
        .map(|diff| {
            let additions =
                diff.patch.lines().filter(|line| line.starts_with('+') && !line.starts_with("+++")).count() as i64;
            let deletions =
                diff.patch.lines().filter(|line| line.starts_with('-') && !line.starts_with("---")).count() as i64;
            opencode_api_types::FileDiffInfo {
                file: diff.file,
                patch: diff.patch,
                additions,
                deletions,
                status: diff.status,
                more: None,
            }
        })
        .collect()
}

struct ParsedDiff {
    file: String,
    patch: String,
    status: opencode_api_types::FileDiffInfoStatus,
}

fn parse_patch(text: &str) -> Vec<ParsedDiff> {
    let mut out: Vec<ParsedDiff> = Vec::new();
    let mut current: Option<ParsedDiff> = None;
    let mut saw_add = false;
    let mut saw_del = false;
    for line in text.lines() {
        if let Some(rest) = line.strip_prefix("diff --git ") {
            if let Some(done) = current.take() {
                out.push(done);
            }
            saw_add = false;
            saw_del = false;
            // `diff --git a/<path> b/<path>`
            let file = rest.rsplit(" b/").next().unwrap_or(rest).trim().to_owned();
            current = Some(ParsedDiff {
                file,
                patch: String::new(),
                status: opencode_api_types::FileDiffInfoStatus::Modified,
            });
            if let Some(done) = current.as_mut() {
                done.patch.push_str(line);
                done.patch.push('\n');
            }
            continue;
        }
        let Some(done) = current.as_mut() else { continue };
        if line.starts_with("new file") {
            done.status = opencode_api_types::FileDiffInfoStatus::Added;
        } else if line.starts_with("deleted file") {
            done.status = opencode_api_types::FileDiffInfoStatus::Deleted;
        }
        if line.starts_with('+') && !line.starts_with("+++") {
            saw_add = true;
        }
        if line.starts_with('-') && !line.starts_with("---") {
            saw_del = true;
        }
        done.patch.push_str(line);
        done.patch.push('\n');
    }
    if let Some(done) = current.take() {
        out.push(done);
    }
    let _ = (saw_add, saw_del);
    out
}

/// Restore `files` (relative paths) from their trees (`Snapshot.restore`).
pub(super) async fn restore(root: &str, project_id: &str, files: &[(String, String)]) -> error::Result<()> {
    let Some(repo) = shadow_repo(root, project_id).await else {
        return Ok(());
    };
    for (file, tree) in files {
        let absolute = repo.source_worktree.join(file);
        if !absolute.starts_with(&repo.source_worktree) {
            continue;
        }
        // `git restore --source <tree> --worktree -- <path>`; absent path deletes.
        let present = git(
            &repo.source_worktree,
            Some(&repo.shadow_dir),
            Some(&repo.source_worktree),
            &["cat-file", "-e", &format!("{tree}:{file}")],
        )
        .await
        .is_some();
        if present {
            let _ = git(
                &repo.source_worktree,
                Some(&repo.shadow_dir),
                Some(&repo.source_worktree),
                &["restore", "--source", tree, "--worktree", "--", file],
            )
            .await;
        } else {
            let _ = tokio::fs::remove_file(&absolute).await;
        }
    }
    Ok(())
}
