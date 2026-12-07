use std::{
    fs::{self, OpenOptions, Permissions, TryLockError},
    io::{self, Write},
    path::{Path, PathBuf},
};

use morpheus::github::{
    GitHubClient, Repository,
    dashboard::{Practice, SourceProblem, history::HistoryStore},
};
use tokio::sync::oneshot;

use super::{HistoryProblem, Loaded, Problem, read_token};

pub(super) async fn load(
    cwd: PathBuf,
    configured: String,
    publish_cache: oneshot::Sender<Loaded>,
) -> Result<Loaded, Problem> {
    let root = git_value(&cwd, &["rev-parse", "--show-toplevel"])
        .await
        .map(PathBuf::from);
    let origin = match &root {
        Some(root) => git_value(root, &["config", "--local", "--get", "remote.origin.url"])
            .await
            .and_then(|remote| parse_remote(&remote)),
        None => None,
    };
    let repository = if configured.is_empty() {
        origin.clone().ok_or(Problem::new(
            "No repository selected",
            "Set a GitHub repository in /settings → Integrations or configure a GitHub origin.",
        ))?
    } else {
        Repository::from_slug(&configured).map_err(|_| {
            Problem::new(
                "Invalid GitHub repository",
                "Enter owner/repository in /settings → Integrations.",
            )
        })?
    };
    let data_dir = morpheus::setup::data_dir_override();
    let cached_repository = repository.clone();
    let cached_dir = data_dir.clone();
    match tokio::task::spawn_blocking(move || {
        HistoryStore::new(&cached_dir).cached_public(&cached_repository)
    })
    .await
    {
        Ok(Ok(Some(cached))) => {
            let _ = publish_cache.send(Loaded {
                repository_id: cached.repository_id,
                snapshot: cached.snapshot,
                rule_root: None,
                history: cached.months,
                cached: true,
                private: false,
                history_problem: None,
            });
        }
        Ok(Ok(None)) => {}
        Ok(Err(error)) => log::warn!("Could not read issues history: {error}"),
        Err(error) => log::warn!("Issues history read interrupted: {error}"),
    }
    let matching_root = root.filter(|_| {
        origin.as_ref().is_some_and(|origin| {
            origin.owner().eq_ignore_ascii_case(repository.owner())
                && origin.name().eq_ignore_ascii_case(repository.name())
        })
    });
    let rule_root = match matching_root {
        Some(root) => git_value(&root, &["rev-parse", "--absolute-git-dir"])
            .await
            .map(|git_dir| {
                RuleTarget::new(
                    root,
                    PathBuf::from(git_dir).join("morpheus-issues-agents.lock"),
                )
            }),
        None => None,
    };
    let token = tokio::task::spawn_blocking(read_token).await.ok().flatten();
    let problem = |error| Problem::from(SourceProblem::from_request(&error, token.is_some()));
    let client = GitHubClient::new(token.as_deref()).map_err(problem)?;
    let metadata = client
        .repository_metadata(&repository)
        .await
        .map_err(problem)?;
    let snapshot = client
        .dashboard(&repository, chrono::Utc::now())
        .await
        .map_err(problem)?;
    let confirmed = match client.repository_metadata(&repository).await {
        Ok(confirmed) => confirmed,
        Err(error) => {
            let problem = problem(error);
            if problem.hide_private {
                return Err(problem);
            }
            return Ok(Loaded {
                repository_id: metadata.id,
                snapshot,
                rule_root,
                history: Vec::new(),
                cached: false,
                private: true,
                history_problem: Some(HistoryProblem::RepositoryUnverified),
            });
        }
    };
    if metadata.id != confirmed.id {
        return Err(Problem {
            hide_private: true,
            ..Problem::new(
                "Repository changed during refresh",
                "Refresh to read the current repository.",
            )
        });
    }
    let private = metadata.private || confirmed.private;
    // An issues-only token can collect a useful current sample, but private
    // history also contains counts derived from previous PR reviews.
    let may_read_history = !private
        || snapshot.reviews.checked > 0
        || client.check_pull_request_access(&repository).await.is_ok();
    let (snapshot, history, history_problem) = tokio::task::spawn_blocking(move || {
        let store = HistoryStore::new(&data_dir);
        let (history, problem) = match store.record(metadata.id, private, &snapshot) {
            Ok(history) => (history, None),
            Err(error) => {
                log::warn!("Could not save issues history: {error}");
                let history = store
                    .measured_history(metadata.id, private)
                    .unwrap_or_default();
                (history, Some(HistoryProblem::SaveFailed))
            }
        };
        if may_read_history {
            (snapshot, history, problem)
        } else {
            (
                snapshot,
                Vec::new(),
                Some(HistoryProblem::PrivateAccessUnverified),
            )
        }
    })
    .await
    .map_err(|_| Problem::new("Refresh interrupted", "Try refreshing again."))?;
    Ok(Loaded {
        repository_id: metadata.id,
        snapshot,
        rule_root,
        history,
        cached: false,
        private,
        history_problem,
    })
}

async fn git_value(cwd: &Path, args: &[&str]) -> Option<String> {
    let output = tokio::process::Command::new("git")
        .current_dir(cwd)
        .args(args)
        .kill_on_drop(true)
        .output()
        .await
        .ok()?;
    output.status.success().then_some(())?;
    Some(String::from_utf8(output.stdout).ok()?.trim_end().to_owned())
}

fn parse_remote(remote: &str) -> Option<Repository> {
    if let Some(path) = remote.strip_prefix("git@github.com:") {
        return Repository::from_slug(path.strip_suffix(".git").unwrap_or(path)).ok();
    }
    let url = url::Url::parse(remote).ok()?;
    if !matches!(url.scheme(), "https" | "ssh")
        || url.host_str() != Some("github.com")
        || url.query().is_some()
        || url.fragment().is_some()
    {
        return None;
    }
    let path = url.path().strip_prefix('/')?;
    let path = path.strip_suffix('/').unwrap_or(path);
    Repository::from_slug(path.strip_suffix(".git").unwrap_or(path)).ok()
}

pub(super) struct RuleTarget {
    root: PathBuf,
    lock: PathBuf,
}

impl RuleTarget {
    pub(super) fn new(root: PathBuf, lock: PathBuf) -> Self {
        Self { root, lock }
    }
}

pub(super) struct RulePreview {
    pub path: PathBuf,
    pub addition: String,
    original: Option<Vec<u8>>,
    lock: PathBuf,
}

impl RulePreview {
    pub fn read(target: &RuleTarget, practice: &Practice) -> io::Result<Option<Self>> {
        let path = target.root.join("AGENTS.md");
        let current = read_agents(&path)?;
        let marker = format!("<!-- morpheus-issue-practice:{} -->", practice.rule_id);
        let original = current.map(|(bytes, _)| bytes);
        if original.as_ref().is_some_and(|bytes| {
            bytes
                .windows(marker.len())
                .any(|window| window == marker.as_bytes())
        }) {
            return Ok(None);
        }
        let newline = if original
            .as_ref()
            .is_some_and(|bytes| bytes.windows(2).any(|window| window == b"\r\n"))
        {
            "\r\n"
        } else {
            "\n"
        };
        let prefix = match original.as_deref() {
            None | Some([]) => "",
            Some(bytes) if bytes.ends_with(format!("{newline}{newline}").as_bytes()) => "",
            Some(bytes) if bytes.ends_with(b"\n") => newline,
            Some(_) => {
                if newline == "\n" {
                    "\n\n"
                } else {
                    "\r\n\r\n"
                }
            }
        };
        let addition = format!(
            "{prefix}{marker}{newline}## {}{newline}{newline}- When implementing: {}{newline}- Before finishing: {}{newline}",
            practice.title, practice.guidance, practice.review
        );
        Ok(Some(Self {
            path,
            addition,
            original,
            lock: target.lock.clone(),
        }))
    }

    pub fn apply(&self) -> io::Result<()> {
        // Lock a stable Git metadata path because the settings file is
        // replaced atomically. Independent Morpheus writers share this lock.
        let lock = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(&self.lock)?;
        match lock.try_lock() {
            Ok(()) => {}
            Err(TryLockError::WouldBlock) => {
                return Err(io::Error::other(
                    "Another Morpheus instance is saving AGENTS.md. Try again.",
                ));
            }
            Err(TryLockError::Error(error)) => return Err(error),
        }
        let current = read_agents(&self.path)?;
        if current.as_ref().map(|(bytes, _)| bytes) != self.original.as_ref() {
            return Err(io::Error::other(
                "AGENTS.md changed. Reopen the preview before applying.",
            ));
        }
        let root = self
            .path
            .parent()
            .ok_or_else(|| io::Error::other("Project directory unavailable"))?;
        let mut update = tempfile::NamedTempFile::new_in(root)?;
        if let Some((bytes, permissions)) = current {
            update.write_all(&bytes)?;
            update.as_file().set_permissions(permissions)?;
        }
        update.write_all(self.addition.as_bytes())?;
        update.as_file().sync_all()?;
        if self.original.is_none() {
            update.persist_noclobber(&self.path)?;
        } else {
            let latest = read_agents(&self.path)?;
            if latest.as_ref().map(|(bytes, _)| bytes) != self.original.as_ref() {
                return Err(io::Error::other(
                    "AGENTS.md changed. Reopen the preview before applying.",
                ));
            }
            update.persist(&self.path)?;
        }
        Ok(())
    }

    pub fn creates_file(&self) -> bool {
        self.original.is_none()
    }
}

fn read_agents(path: &Path) -> io::Result<Option<(Vec<u8>, Permissions)>> {
    match fs::symlink_metadata(path) {
        Ok(metadata) if metadata.is_file() && metadata.len() <= 1024 * 1024 => {
            Ok(Some((fs::read(path)?, metadata.permissions())))
        }
        Ok(_) => Err(io::Error::other(
            "AGENTS.md must be a regular file up to 1 MiB.",
        )),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn origin_accepts_github_transports_and_rejects_foreign_hosts() {
        for url in [
            "git@github.com:owner/repo.git",
            "https://github.com/owner/repo",
            "ssh://git@github.com/owner/repo.git",
        ] {
            assert_eq!(
                parse_remote(url).unwrap(),
                Repository::from_slug("owner/repo").unwrap()
            );
        }
        assert!(parse_remote("https://github.com.example.com/owner/repo").is_none());
        assert!(parse_remote("https://github.com/owner/repo/extra").is_none());
    }
}

#[cfg(test)]
mod rule_write_tests {
    use super::*;

    #[test]
    fn apply_preserves_existing_bytes_and_rejects_a_stale_preview() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("AGENTS.md");
        let original = b"# Project rules\r\n\r\nKeep this exactly.\r\n";
        fs::write(&path, original).unwrap();
        let preview = RulePreview {
            path: path.clone(),
            addition: "\r\n## Handle errors\r\n\r\n- Verify failure paths.\r\n".into(),
            original: Some(original.to_vec()),
            lock: directory.path().join("rules.lock"),
        };
        preview.apply().unwrap();
        let saved = fs::read(&path).unwrap();
        assert_eq!(
            saved,
            [original.as_slice(), preview.addition.as_bytes()].concat()
        );
        assert!(preview.apply().is_err());
        assert_eq!(fs::read(&path).unwrap(), saved);
    }

    #[test]
    fn create_never_overwrites_a_file_created_after_preparing() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("AGENTS.md");
        let preview = RulePreview {
            path: path.clone(),
            addition: "## Rule\n".into(),
            original: None,
            lock: directory.path().join("rules.lock"),
        };
        fs::write(&path, b"Independent changes\n").unwrap();
        assert!(preview.apply().is_err());
        assert_eq!(fs::read(&path).unwrap(), b"Independent changes\n");
        fs::remove_file(&path).unwrap();
        preview.apply().unwrap();
        assert_eq!(fs::read(&path).unwrap(), b"## Rule\n");
    }

    #[test]
    fn another_morpheus_writer_cannot_apply_while_the_lock_is_held() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("AGENTS.md");
        let lock = directory.path().join("rules.lock");
        let holder = fs::File::create(&lock).unwrap();
        holder.try_lock().unwrap();
        let preview = RulePreview {
            path: path.clone(),
            addition: "## Rule\n".into(),
            original: None,
            lock,
        };
        assert!(preview.apply().is_err());
        assert!(!path.exists());
        drop(holder);
        preview.apply().unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn refuses_agents_symlinks() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("AGENTS.md");
        let other = directory.path().join("outside.md");
        fs::write(&other, "Outside").unwrap();
        std::os::unix::fs::symlink(&other, &path).unwrap();
        assert!(read_agents(&path).is_err());
        assert_eq!(fs::read_to_string(other).unwrap(), "Outside");
    }
}
