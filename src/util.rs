use std::{
    fs::{self, read_dir},
    io,
    path::{Path, PathBuf},
    process::Command,
};

use crate::{
    error::PjiError,
    repo::{GitProtocol, GitURI},
};

pub(crate) fn expand_git_shorthand(
    input: &str,
    default_host: &str,
    default_protocol: &GitProtocol,
) -> String {
    let trimmed = input.trim();
    if trimmed.contains("://") || trimmed.starts_with("git@") {
        return trimmed.to_string();
    }

    let cleaned = trimmed.trim_matches('/');
    let parts: Vec<&str> = cleaned.split('/').collect();
    if parts.len() >= 2 && parts.iter().all(|part| is_valid_path_segment(part)) {
        let host = default_host.trim().trim_end_matches('/');
        let repo_path = if cleaned.ends_with(".git") {
            cleaned.to_string()
        } else {
            format!("{cleaned}.git")
        };
        return match default_protocol {
            GitProtocol::Ssh => format!("git@{host}:{repo_path}"),
            GitProtocol::Https => format!("https://{host}/{repo_path}"),
        };
    }

    trimmed.to_string()
}

pub(crate) fn parse_git_url(url: &str) -> Option<GitURI> {
    let trimmed = url.trim();
    parse_scp_ssh_git_url(trimmed)
        .or_else(|| parse_scheme_ssh_git_url(trimmed))
        .or_else(|| parse_http_git_url(trimmed))
}

fn parse_scp_ssh_git_url(url: &str) -> Option<GitURI> {
    let rest = url.strip_prefix("git@")?;
    let (hostname, path) = rest.split_once(':')?;
    if hostname.is_empty() || hostname.contains('/') {
        return None;
    }
    let (user, repo) = split_repo_path(hostname, path)?;

    Some(GitURI {
        hostname: hostname.to_string(),
        user: user.to_string(),
        repo: repo.to_string(),
        protocol: GitProtocol::Ssh,
        uri: url.to_string(),
    })
}

fn parse_scheme_ssh_git_url(url: &str) -> Option<GitURI> {
    let rest = url.strip_prefix("ssh://")?;
    let (authority, path) = rest.split_once('/')?;
    let host_port = authority
        .rsplit_once('@')
        .map(|(_, host)| host)
        .unwrap_or(authority);
    let hostname = host_port
        .split_once(':')
        .map(|(host, _)| host)
        .unwrap_or(host_port);
    if hostname.is_empty() {
        return None;
    }
    let (user, repo) = split_repo_path(hostname, path)?;

    Some(GitURI {
        hostname: hostname.to_string(),
        user: user.to_string(),
        repo: repo.to_string(),
        protocol: GitProtocol::Ssh,
        uri: url.to_string(),
    })
}

fn parse_http_git_url(url: &str) -> Option<GitURI> {
    let rest = url
        .strip_prefix("https://")
        .or_else(|| url.strip_prefix("http://"))?;
    let (authority, path) = rest.split_once('/')?;
    let host_port = authority
        .rsplit_once('@')
        .map(|(_, host)| host)
        .unwrap_or(authority);
    let hostname = host_port
        .split_once(':')
        .map(|(host, _)| host)
        .unwrap_or(host_port);
    if hostname.is_empty() {
        return None;
    }
    let (user, repo) = split_repo_path(hostname, path)?;

    Some(GitURI {
        hostname: hostname.to_string(),
        user: user.to_string(),
        repo: repo.to_string(),
        protocol: GitProtocol::Https,
        uri: url.to_string(),
    })
}

fn is_valid_path_segment(segment: &str) -> bool {
    !segment.is_empty() && segment != "." && segment != ".."
}

fn split_repo_path<'a>(hostname: &str, path: &'a str) -> Option<(&'a str, &'a str)> {
    let path = path.trim_end_matches('/');
    let (owner_path, raw_repo) = path.rsplit_once('/')?;
    let has_subgroups = owner_path.contains('/');
    // GitHub repositories always live at `owner/repo`, so deeper paths like
    // `https://github.com/owner/repo/issues` are web URLs rather than git remotes.
    if has_subgroups && hostname.eq_ignore_ascii_case("github.com") {
        return None;
    }

    let repo = raw_repo.strip_suffix(".git").unwrap_or(raw_repo);
    if !is_valid_path_segment(repo) {
        return None;
    }
    if !owner_path.split('/').all(is_valid_path_segment) {
        return None;
    }
    Some((owner_path, repo))
}

pub(crate) fn try_get_repo_from_dir(dir: &PathBuf) -> Result<Option<String>, PjiError> {
    let command = format!("git -C {} config --get remote.origin.url", dir.display());
    let output = Command::new("git")
        .arg("-C")
        .arg(dir)
        .arg("config")
        .arg("--get")
        .arg("remote.origin.url")
        .output()?;

    if output.status.success() {
        let url = String::from_utf8_lossy(&output.stdout).trim().to_string();
        if url.is_empty() {
            return Err(PjiError::EmptyGitOutput { command });
        }
        return Ok(Some(url));
    }

    let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
    if stderr.is_empty() {
        return Ok(None);
    }

    Err(PjiError::GitCommand { command, stderr })
}

pub(crate) fn list_dir(dir: &PathBuf) -> io::Result<Vec<PathBuf>> {
    let mut dirs = vec![];
    for entry in read_dir(dir)? {
        let entry = entry?;
        let path = entry.path();
        if path.is_dir() {
            dirs.push(path);
        }
    }
    Ok(dirs)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum RemoveDirOutcome {
    Removed,
    NotFound,
    Kept,
}

/// Remove `dir` if it is an empty real directory (not a symlink).
///
/// Treats a directory containing only a regular `.DS_Store` file as empty so
/// macOS Finder metadata does not keep otherwise empty group folders alive.
pub(crate) fn try_remove_empty_dir(dir: &Path) -> RemoveDirOutcome {
    let meta = match fs::symlink_metadata(dir) {
        Ok(meta) => meta,
        Err(err) if err.kind() == io::ErrorKind::NotFound => return RemoveDirOutcome::NotFound,
        Err(_) => return RemoveDirOutcome::Kept,
    };
    if meta.file_type().is_symlink() || !meta.file_type().is_dir() {
        return RemoveDirOutcome::Kept;
    }

    match fs::remove_dir(dir) {
        Ok(()) => return RemoveDirOutcome::Removed,
        Err(err) if err.kind() == io::ErrorKind::NotFound => return RemoveDirOutcome::NotFound,
        Err(_) => {}
    }

    let Ok(entries) = fs::read_dir(dir) else {
        return RemoveDirOutcome::Kept;
    };

    let mut ds_store_path = None;
    for entry in entries {
        let Ok(entry) = entry else {
            return RemoveDirOutcome::Kept;
        };
        let is_ds_store_file = entry.file_name() == ".DS_Store"
            && entry.file_type().map(|ft| ft.is_file()).unwrap_or(false);
        if is_ds_store_file && ds_store_path.is_none() {
            ds_store_path = Some(entry.path());
        } else {
            return RemoveDirOutcome::Kept;
        }
    }

    if let Some(ds_store) = ds_store_path {
        if fs::remove_file(&ds_store).is_err() {
            return RemoveDirOutcome::Kept;
        }
    }

    match fs::remove_dir(dir) {
        Ok(()) => RemoveDirOutcome::Removed,
        Err(err) if err.kind() == io::ErrorKind::NotFound => RemoveDirOutcome::NotFound,
        Err(_) => RemoveDirOutcome::Kept,
    }
}

/// Remove empty ancestor directories strictly between `dir` and `stop_at`.
///
/// Walks upward from `dir.parent()` toward `stop_at`, never removing `stop_at`
/// itself, and stops as soon as a non-empty or non-removable directory is hit.
/// Returns removed directory paths from deepest to shallowest.
pub(crate) fn prune_empty_parent_dirs(dir: &Path, stop_at: &Path) -> Vec<PathBuf> {
    let mut removed = Vec::new();
    let mut current = dir.parent();

    while let Some(path) = current {
        if path == stop_at || !path.starts_with(stop_at) {
            break;
        }

        match try_remove_empty_dir(path) {
            RemoveDirOutcome::Removed => {
                removed.push(path.to_path_buf());
                current = path.parent();
            }
            RemoveDirOutcome::NotFound => {
                current = path.parent();
            }
            RemoveDirOutcome::Kept => break,
        }
    }

    removed
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_ssh_and_https_with_or_without_git_suffix() {
        for url in [
            "git@github.com:zhanba/pji.git",
            "git@github.com:zhanba/pji",
            "ssh://git@github.com/zhanba/pji.git",
            "ssh://git@github.com:22/zhanba/pji",
            "https://github.com/zhanba/pji.git",
            "https://github.com/zhanba/pji",
            "https://github.com/zhanba/pji/",
        ] {
            let parsed = parse_git_url(url).unwrap_or_else(|| panic!("failed to parse {url}"));
            assert_eq!(parsed.hostname, "github.com");
            assert_eq!(parsed.user, "zhanba");
            assert_eq!(parsed.repo, "pji");
        }
    }

    #[test]
    fn parses_gitlab_subgroups_and_expands_shorthand() {
        let parsed = parse_git_url("git@gitlab.com:org/team/sub/service.git").unwrap();
        assert_eq!(parsed.hostname, "gitlab.com");
        assert_eq!(parsed.user, "org/team/sub");
        assert_eq!(parsed.repo, "service");

        let https = parse_git_url("https://gitlab.company.com/org/team/service").unwrap();
        assert_eq!(https.hostname, "gitlab.company.com");
        assert_eq!(https.user, "org/team");
        assert_eq!(https.repo, "service");

        assert_eq!(
            expand_git_shorthand("zhanba/pji", "github.com", &GitProtocol::Ssh),
            "git@github.com:zhanba/pji.git"
        );
        assert_eq!(
            expand_git_shorthand("zhanba/pji", "github.com", &GitProtocol::Https),
            "https://github.com/zhanba/pji.git"
        );
        assert_eq!(
            expand_git_shorthand("org/team/app", "gitlab.com", &GitProtocol::Ssh),
            "git@gitlab.com:org/team/app.git"
        );
    }

    #[test]
    fn rejects_invalid_or_deep_urls() {
        assert!(parse_git_url("https://github.com/zhanba/pji/issues").is_none());
        assert!(parse_git_url("https://gitlab.com/org/../pji.git").is_none());
        assert!(parse_git_url("https:///zhanba/pji.git").is_none());
        assert!(parse_git_url("git@:zhanba/pji.git").is_none());
        assert!(parse_git_url("not-a-url").is_none());
    }

    fn unique_temp_dir(label: &str) -> PathBuf {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!(
            "pji-util-test-{label}-{}-{nanos}",
            std::process::id()
        ));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn prunes_empty_group_dir_but_keeps_non_empty_host_and_root() {
        let root = unique_temp_dir("empty-group");
        let empty_group = root.join("github.com/empty-org");
        let sibling_repo = root.join("github.com/other-org/keep-me");
        fs::create_dir_all(&empty_group).unwrap();
        fs::create_dir_all(&sibling_repo).unwrap();

        let removed = prune_empty_parent_dirs(&empty_group.join("deleted-repo"), &root);

        assert_eq!(removed, vec![empty_group.clone()]);
        assert!(!empty_group.exists());
        assert!(root.join("github.com").exists());
        assert!(sibling_repo.exists());
        assert!(root.exists());

        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn prunes_nested_subgroups_and_host_without_removing_root() {
        let root = unique_temp_dir("nested-subgroups");
        let sub = root.join("gitlab.com/org/team/sub");
        fs::create_dir_all(&sub).unwrap();

        let removed = prune_empty_parent_dirs(&sub.join("service"), &root);

        assert_eq!(
            removed,
            vec![
                root.join("gitlab.com/org/team/sub"),
                root.join("gitlab.com/org/team"),
                root.join("gitlab.com/org"),
                root.join("gitlab.com"),
            ]
        );
        assert!(!root.join("gitlab.com").exists());
        assert!(root.exists());

        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn keeps_group_dir_when_another_repo_or_file_remains() {
        let root = unique_temp_dir("keep-non-empty");
        let group = root.join("github.com/acme");
        fs::create_dir_all(&group).unwrap();
        let notes = group.join("notes.txt");
        fs::write(&notes, "keep").unwrap();

        let removed = prune_empty_parent_dirs(&group.join("deleted-repo"), &root);

        assert!(removed.is_empty());
        assert!(group.exists());
        assert!(notes.exists());

        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn removes_group_dir_containing_only_ds_store_but_preserves_ds_store_when_non_empty() {
        let root = unique_temp_dir("ds-store");
        let empty_group = root.join("github.com/empty-org");
        let busy_group = root.join("github.com/busy-org");
        fs::create_dir_all(&empty_group).unwrap();
        fs::create_dir_all(&busy_group).unwrap();
        fs::write(empty_group.join(".DS_Store"), b"finder").unwrap();
        fs::write(busy_group.join(".DS_Store"), b"finder").unwrap();
        fs::write(busy_group.join("keep.txt"), b"data").unwrap();

        let removed_empty = prune_empty_parent_dirs(&empty_group.join("repo"), &root);
        assert_eq!(removed_empty, vec![empty_group.clone()]);
        assert!(!empty_group.exists());

        let removed_busy = prune_empty_parent_dirs(&busy_group.join("repo"), &root);
        assert!(removed_busy.is_empty());
        assert!(busy_group.join(".DS_Store").exists());
        assert!(busy_group.join("keep.txt").exists());

        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn does_not_delete_directory_named_ds_store_or_paths_outside_root() {
        let root = unique_temp_dir("safety");
        let group = root.join("github.com/org");
        fs::create_dir_all(group.join(".DS_Store")).unwrap();

        let removed = prune_empty_parent_dirs(&group.join("repo"), &root);
        assert!(removed.is_empty());
        assert!(group.join(".DS_Store").is_dir());

        let outside = unique_temp_dir("outside");
        let outside_sub = outside.join("child");
        fs::create_dir_all(&outside_sub).unwrap();
        let removed_outside = prune_empty_parent_dirs(&outside_sub.join("repo"), &root);
        assert!(removed_outside.is_empty());
        assert!(outside_sub.exists());

        fs::remove_dir_all(&root).unwrap();
        fs::remove_dir_all(&outside).unwrap();
    }

    #[test]
    fn continues_past_missing_subgroup_to_clean_empty_ancestor() {
        let root = unique_temp_dir("missing-mid");
        let org = root.join("gitlab.com/org");
        fs::create_dir_all(&org).unwrap();

        // `team` was already removed externally, leaving `org` and `gitlab.com` empty.
        let removed = prune_empty_parent_dirs(&org.join("team/service"), &root);

        assert_eq!(removed, vec![org.clone(), root.join("gitlab.com")]);
        assert!(!org.exists());
        assert!(!root.join("gitlab.com").exists());
        assert!(root.exists());

        fs::remove_dir_all(&root).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn does_not_remove_symlinked_parent_directories() {
        use std::os::unix::fs::symlink;

        let root = unique_temp_dir("symlink");
        let real_target = unique_temp_dir("symlink-target");
        let host = root.join("github.com");
        fs::create_dir_all(&host).unwrap();
        let link_group = host.join("linked-org");
        symlink(&real_target, &link_group).unwrap();

        let removed = prune_empty_parent_dirs(&link_group.join("repo"), &root);

        assert!(removed.is_empty());
        assert!(fs::symlink_metadata(&link_group).is_ok());
        assert!(real_target.exists());

        fs::remove_dir_all(&root).unwrap();
        fs::remove_dir_all(&real_target).unwrap();
    }
}
