use std::{
    fs::OpenOptions,
    io::{self, Read, Write},
    path::{Path, PathBuf},
};

use crate::github::{
    GitHubClient, GitHubClientError, GitHubReport, Repository,
    dashboard::{
        CATALOG_FILE, Practice, PracticeCatalog, SampleCoverage, SourceProblem,
        history::HistoryStore,
    },
};
use tokio::sync::oneshot;

#[cfg(test)]
use std::fs;

use super::{GITHUB_TOKEN_KEY, HistoryProblem, InitialIssues, Loaded, Problem, ReportSource};

async fn read_token() -> Result<Option<String>, Problem> {
    match crate::github::oauth::access_token().await {
        Ok(Some(token)) => return Ok(Some(token)),
        Ok(None) => {}
        Err(error) => {
            use crate::github::oauth::OAuthError;
            let (title, next_step) = match error {
                OAuthError::Reconnect => (
                    "GitHub account needs attention",
                    "Reconnect your account in /settings → Integrations.",
                ),
                OAuthError::Keyring => (
                    "GitHub account credentials are unavailable",
                    "Check the OS keyring and refresh Issues.",
                ),
                _ => (
                    "GitHub sign-in unavailable",
                    "Wait a moment and refresh Issues.",
                ),
            };
            return Err(Problem {
                hide_private: true,
                ..Problem::new(title, next_step)
            });
        }
    }
    if let Some(token) = env_token(GITHUB_TOKEN_KEY) {
        return Ok(Some(token));
    }
    let saved = tokio::task::spawn_blocking(|| {
        keyring::Entry::new(crate::KEYRING_SERVICE, GITHUB_TOKEN_KEY)
            .ok()?
            .get_password()
            .ok()
    })
    .await
    .ok()
    .flatten();
    Ok(saved.or_else(|| ["GH_TOKEN", "GITHUB_TOKEN"].into_iter().find_map(env_token)))
}

fn env_token(name: &str) -> Option<String> {
    std::env::var(name)
        .ok()
        .filter(|value| !value.trim().is_empty())
}

pub async fn verified_rule_root(cwd: &Path, repository: &Repository) -> Result<PathBuf, Problem> {
    let root = git_value(cwd, &["rev-parse", "--show-toplevel"])
        .await
        .map(PathBuf::from)
        .ok_or_else(repository_changed)?;
    check_origin(&root, repository).await?;
    Ok(root)
}

pub(super) async fn verify_report_checkout(source: &ReportSource) -> Result<(), Problem> {
    let root = verified_rule_root(&source.cwd, &source.repository).await?;
    if root != source.root {
        return Err(repository_changed());
    }
    Ok(())
}

async fn check_origin(cwd: &Path, repository: &Repository) -> Result<(), Problem> {
    let origin = git_value(cwd, &["remote", "get-url", "origin"])
        .await
        .and_then(|remote| parse_remote(&remote));
    if origin
        .as_ref()
        .is_none_or(|origin| !same_repository(origin, repository))
    {
        return Err(repository_changed());
    }
    Ok(())
}

pub(super) async fn load_report(
    source: &ReportSource,
) -> Result<(GitHubClient, GitHubReport), Problem> {
    verify_report_checkout(source).await?;
    let token = read_token().await?;
    let problem = |error| source_problem(error, token.is_some());
    let client = GitHubClient::new(token.as_deref()).map_err(problem)?;
    let metadata = client
        .repository_metadata(&source.repository)
        .await
        .map_err(problem)?;
    if metadata.id != source.repository_id {
        return Err(repository_changed());
    }
    let report = client
        .report(&source.repository, source.repository_id, source.reference)
        .await
        .map_err(problem)?
        .ok_or(Problem::new(
            "Report no longer available",
            "Refresh Issues to see current sources.",
        ))?;
    Ok((client, report))
}

pub(super) fn same_repository(a: &Repository, b: &Repository) -> bool {
    a.owner().eq_ignore_ascii_case(b.owner()) && a.name().eq_ignore_ascii_case(b.name())
}

pub async fn load(
    cwd: PathBuf,
    configured: String,
    publish_initial: oneshot::Sender<InitialIssues>,
) -> Result<Loaded, Problem> {
    let root = git_value(&cwd, &["rev-parse", "--show-toplevel"])
        .await
        .map(PathBuf::from);
    let origin = match &root {
        Some(root) => git_value(root, &["remote", "get-url", "origin"])
            .await
            .and_then(|remote| parse_remote(&remote)),
        None => None,
    };
    let repository = if configured.is_empty() {
        origin.clone().ok_or(Problem::invalid_source(
            "No repository selected",
            "Set a GitHub repository in /settings → Integrations or configure a GitHub origin.",
        ))?
    } else {
        Repository::from_slug(&configured).map_err(|_| {
            Problem::invalid_source(
                "Invalid GitHub repository",
                "Enter owner/repository in /settings → Integrations.",
            )
        })?
    };
    let data_dir = crate::setup::data_dir_override();
    let project = root.as_deref().unwrap_or(&cwd).to_owned();
    let catalog_dir = data_dir.clone();
    let catalog = tokio::task::spawn_blocking(move || {
        let home = morpheus_tools::skills::home_dir().map(PathBuf::from);
        load_practice_catalog(&project, home.as_deref(), &catalog_dir)
    })
    .await
    .unwrap_or_else(|_| PracticeCatalog::unavailable("Practice catalog read interrupted.".into()));
    let cached_repository = repository.clone();
    let cached_dir = data_dir.clone();
    let cached_catalog = catalog.clone();
    let cached = match tokio::task::spawn_blocking(move || {
        HistoryStore::new(&cached_dir).cached_public(&cached_repository, &cached_catalog)
    })
    .await
    {
        Ok(Ok(cached)) => cached.map(|cached| Loaded {
            repository_id: cached.repository_id,
            snapshot: cached.snapshot,
            rule_root: None,
            history: cached.months,
            cached: true,
            private: false,
            history_problem: None,
        }),
        Ok(Err(error)) => {
            log::warn!("Could not read issues history: {error}");
            None
        }
        Err(error) => {
            log::warn!("Issues history read interrupted: {error}");
            None
        }
    };
    let _ = publish_initial.send(InitialIssues {
        repository: repository.clone(),
        catalog: catalog.clone(),
        cached,
    });
    let rule_root = root.filter(|_| {
        origin
            .as_ref()
            .is_some_and(|origin| same_repository(origin, &repository))
    });
    let token = read_token().await?;
    let problem = |error| source_problem(error, token.is_some());
    let client = GitHubClient::new(token.as_deref())
        .map_err(problem)?
        .with_read_retries();
    let metadata = client
        .repository_metadata(&repository)
        .await
        .map_err(problem)?;
    let snapshot = client
        .dashboard_with_catalog(&repository, metadata.id, chrono::Utc::now(), catalog)
        .await
        .map_err(problem)?;
    let confirmed = match client.repository_metadata(&repository).await {
        Ok(confirmed) => confirmed,
        Err(error) => {
            let rate_limited = matches!(error, GitHubClientError::RateLimited);
            let problem = problem(error);
            // The first metadata read already bound the sample to this
            // repository. Quota exhaustion allows a read-only snapshot.
            if problem.hide_private && !rate_limited {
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
        return Err(repository_changed());
    }
    let private = metadata.private || confirmed.private;
    // An issues-only token can collect a useful current sample, but private
    // history also contains counts derived from previous PR reviews.
    let may_read_history =
        !private || can_read_private_history(&client, metadata.id, &snapshot.reviews).await;
    let (snapshot, history, history_problem) = tokio::task::spawn_blocking(move || {
        let store = HistoryStore::new(&data_dir);
        let (history, problem) = match store.record(metadata.id, private, &snapshot) {
            Ok(history) => (history, None),
            Err(error) => {
                log::warn!("Could not save issues history: {error}");
                let history = store
                    .measured_history(metadata.id, private, &snapshot.practice_catalog)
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

fn repository_changed() -> Problem {
    Problem::invalid_source(
        "GitHub repository changed",
        "Refresh Issues to verify the current repository.",
    )
}

fn source_problem(error: GitHubClientError, authenticated: bool) -> Problem {
    match error {
        GitHubClientError::RepositoryUnverified => repository_changed(),
        error => Problem::from(SourceProblem::from_request(&error, authenticated)),
    }
}

async fn can_read_private_history(
    client: &GitHubClient,
    repository_id: std::num::NonZeroU64,
    reviews: &SampleCoverage,
) -> bool {
    // The sample and the probe both use the ID-scoped API. A later failure
    // overrides an earlier success in the same sample.
    reviews.error.is_none()
        && (reviews.checked > 0
            || client
                .check_pull_request_access(repository_id)
                .await
                .is_ok())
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

const MAX_AGENTS_BYTES: usize = 1024 * 1024;
const MAX_CATALOG_BYTES: usize = 1024 * 1024;

fn load_practice_catalog(project: &Path, home: Option<&Path>, data_dir: &Path) -> PracticeCatalog {
    let locations = std::iter::once(project.join(".morpheus").join(CATALOG_FILE))
        .chain(home.map(|home| home.join(".agents").join(".morpheus").join(CATALOG_FILE)))
        .chain(std::iter::once(data_dir.join(CATALOG_FILE)));
    for path in locations {
        let result = match read_local_file(
            &path,
            MAX_CATALOG_BYTES,
            "The catalog must be a regular file up to 1 MiB.",
        ) {
            Ok(Some(bytes)) => std::str::from_utf8(&bytes)
                .map_err(|error| format!("The catalog must use UTF-8. {error}"))
                .and_then(PracticeCatalog::from_toml),
            Ok(None) => continue,
            Err(error) => Err(error.to_string()),
        };
        return result.unwrap_or_else(|error| {
            PracticeCatalog::unavailable(format!(
                "Could not load practice catalog {}. {error}",
                path.display()
            ))
        });
    }
    PracticeCatalog::default()
}

#[derive(Clone)]
pub struct RulePreview {
    pub path: PathBuf,
    pub addition: String,
    original: Option<Vec<u8>>,
}

impl RulePreview {
    pub fn read(root: &Path, practice: &Practice) -> io::Result<Option<Self>> {
        if !practice.has_rule() {
            return Ok(None);
        }
        let path = root.join("AGENTS.md");
        let current = read_agents(&path)?;
        let marker = format!("<!-- morpheus-issue-practice:{} -->", practice.rule_id);
        let original = current;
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
        let mut addition = format!(
            "{prefix}{marker}{newline}## {}{newline}{newline}",
            practice.title
        );
        if !practice.guidance.is_empty() {
            addition.push_str(&format!(
                "- When implementing: {}{newline}",
                practice.guidance
            ));
        }
        if !practice.review.is_empty() {
            addition.push_str(&format!("- Before finishing: {}{newline}", practice.review));
        }
        check_rule_size(original.as_deref(), &addition)?;
        Ok(Some(Self {
            path,
            addition,
            original,
        }))
    }

    pub fn apply(&self) -> io::Result<()> {
        if !self.creates_file() {
            return Err(io::Error::other(
                "Use Copy patch for an existing AGENTS.md.",
            ));
        }
        check_rule_size(None, &self.addition)?;
        let root = self
            .path
            .parent()
            .ok_or_else(|| io::Error::other("Project directory unavailable"))?;
        let mut update = tempfile::NamedTempFile::new_in(root)?;
        update.write_all(self.addition.as_bytes())?;
        update.as_file().sync_all()?;
        update.persist_noclobber(&self.path)?;
        Ok(())
    }

    pub fn patch(&self) -> io::Result<String> {
        use std::fmt::Write as _;

        let bytes = self
            .original
            .as_ref()
            .ok_or_else(|| io::Error::other("No existing AGENTS.md"))?;
        let old = std::str::from_utf8(bytes)
            .map_err(|_| io::Error::other("AGENTS.md must use UTF-8 to generate a patch."))?;
        let old_count = old.split_inclusive('\n').count();
        let context = old.split_inclusive('\n').rev().take(3).collect::<Vec<_>>();
        let mut patch = String::from("--- a/AGENTS.md\n+++ b/AGENTS.md\n");

        // The hunk preserves CRLF and the last line if it had no newline.
        let (context, old_tail, new_tail) = if !old.is_empty() && !old.ends_with('\n') {
            (
                &context[1..],
                Some(context[0]),
                format!("{}{}", context[0], self.addition),
            )
        } else {
            (context.as_slice(), None, self.addition.clone())
        };
        let old_lines = context.len() + usize::from(old_tail.is_some());
        let new_lines = context.len() + new_tail.split_inclusive('\n').count();
        let start = old_count - old_lines;
        let _ = writeln!(
            patch,
            "@@ -{},{} +{},{} @@",
            start + usize::from(old_lines > 0),
            old_lines,
            start + 1,
            new_lines
        );
        for line in context.iter().rev() {
            let _ = write!(patch, " {line}");
        }
        if let Some(line) = old_tail {
            let _ = writeln!(patch, "-{line}\n\\ No newline at end of file");
        }
        for line in new_tail.split_inclusive('\n') {
            let _ = write!(patch, "+{line}");
        }
        Ok(patch)
    }

    pub fn creates_file(&self) -> bool {
        self.original.is_none()
    }
}

fn check_rule_size(original: Option<&[u8]>, addition: &str) -> io::Result<()> {
    if original
        .map_or(0, <[u8]>::len)
        .saturating_add(addition.len())
        > MAX_AGENTS_BYTES
    {
        return Err(io::Error::other(
            "The rule would increase AGENTS.md beyond 1 MiB.",
        ));
    }
    Ok(())
}

fn read_agents(path: &Path) -> io::Result<Option<Vec<u8>>> {
    read_local_file(
        path,
        MAX_AGENTS_BYTES,
        "AGENTS.md must be a regular file up to 1 MiB.",
    )
}

fn read_local_file(
    path: &Path,
    limit: usize,
    invalid_message: &'static str,
) -> io::Result<Option<Vec<u8>>> {
    let invalid = || io::Error::other(invalid_message);
    let mut options = OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        const FILE_FLAG_OPEN_REPARSE_POINT: u32 = 0x0020_0000;
        options.custom_flags(FILE_FLAG_OPEN_REPARSE_POINT);
    }
    let file = match options.open(path) {
        Ok(file) => file,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error),
    };
    let metadata = file.metadata()?;
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;
        if metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
            return Err(invalid());
        }
    }
    if !metadata.is_file() || metadata.len() > limit as u64 {
        return Err(invalid());
    }
    let mut bytes = Vec::new();
    file.take(limit as u64 + 1).read_to_end(&mut bytes)?;
    if bytes.len() > limit {
        return Err(invalid());
    }
    Ok(Some(bytes))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn practice_catalog_uses_one_file_in_project_home_and_data_order() {
        let root = tempfile::tempdir().unwrap();
        let project = root.path().join("project");
        let other_project = root.path().join("other");
        let home = root.path().join("home");
        let data = root.path().join("data");
        let project_catalog = project.join(".morpheus").join(CATALOG_FILE);
        let home_catalog = home.join(".agents/.morpheus").join(CATALOG_FILE);
        for path in [
            project_catalog.parent().unwrap(),
            &other_project,
            home_catalog.parent().unwrap(),
            &data,
        ] {
            fs::create_dir_all(path).unwrap();
        }
        let definition = |title: &str| {
            format!(
                r#"
[[practices]]
id = "fallback"
title = {title:?}
phrases = ["report"]
guidance = "Document it."
"#
            )
        };
        let load = |path: &Path| load_practice_catalog(path, Some(&home), &data);
        let revision = |title| PracticeCatalog::from_toml(&definition(title)).unwrap();
        assert!(load(&project).notice().unwrap().contains(CATALOG_FILE));

        fs::write(data.join(CATALOG_FILE), definition("Data")).unwrap();
        assert_eq!(load(&project).revision(), revision("Data").revision());
        fs::write(&home_catalog, definition("Home")).unwrap();
        assert_eq!(load(&project).revision(), revision("Home").revision());
        fs::write(&project_catalog, definition("Project")).unwrap();
        assert_eq!(load(&project).revision(), revision("Project").revision());
        assert_eq!(load(&other_project).revision(), revision("Home").revision());

        fs::write(&project_catalog, "practices = []").unwrap();
        assert_eq!(
            load(&project).notice(),
            Some("The practice catalog is empty.")
        );
        fs::write(&project_catalog, "[[practices]").unwrap();
        let invalid = load(&project);
        assert!(invalid.revision().is_none());
        let notice = invalid.notice().unwrap();
        assert!(notice.contains(CATALOG_FILE));
        assert!(notice.contains("parse error"));

        fs::write(&project_catalog, [0xff]).unwrap();
        let invalid = load(&project);
        assert!(invalid.revision().is_none());
        assert!(invalid.notice().unwrap().contains("UTF-8"));
    }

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
    #[tokio::test]
    async fn origin_uses_gits_effective_fetch_url() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path();
        for args in [
            &["init", "-q"][..],
            &[
                "config",
                "--local",
                "url.https://github.com/.insteadOf",
                "gh:",
            ],
            &["remote", "add", "origin", "gh:owner/repo.git"],
        ] {
            assert!(
                std::process::Command::new("git")
                    .current_dir(path)
                    .args(args)
                    .status()
                    .unwrap()
                    .success()
            );
        }
        let remote = git_value(path, &["remote", "get-url", "origin"])
            .await
            .unwrap();
        assert_eq!(
            parse_remote(&remote),
            Some(Repository::from_slug("owner/repo").unwrap())
        );
    }

    #[tokio::test]
    async fn rule_root_rejects_a_changed_origin_in_the_same_checkout() {
        let directory = tempfile::tempdir().unwrap();
        let root = directory.path().canonicalize().unwrap();
        for args in [
            &["init", "-q"][..],
            &["remote", "add", "origin", "git@github.com:owner/repo.git"],
        ] {
            assert!(
                std::process::Command::new("git")
                    .current_dir(&root)
                    .args(args)
                    .status()
                    .unwrap()
                    .success()
            );
        }
        let repository = Repository::from_slug("owner/repo").unwrap();
        assert_eq!(verified_rule_root(&root, &repository).await.unwrap(), root);
        assert!(
            std::process::Command::new("git")
                .current_dir(&root)
                .args([
                    "remote",
                    "set-url",
                    "origin",
                    "https://github.com/owner/other"
                ])
                .status()
                .unwrap()
                .success()
        );
        assert!(
            verified_rule_root(&root, &repository)
                .await
                .unwrap_err()
                .hide_private
        );
    }

    #[tokio::test]
    async fn a_later_denial_overrides_a_partial_success_for_private_history() {
        let client = GitHubClient::new(None).unwrap();
        let repository_id = 42.try_into().unwrap();
        let mut sample = SampleCoverage {
            checked: 1,
            candidates: 2,
            error: None,
        };
        assert!(can_read_private_history(&client, repository_id, &sample).await);
        sample.error = Some(SourceProblem::AccessDenied);
        assert!(!can_read_private_history(&client, repository_id, &sample).await);
    }
}

#[cfg(test)]
mod rule_write_tests {
    use super::*;

    #[cfg(debug_assertions)]
    #[test]
    fn existing_rules_offer_an_applicable_patch_and_never_replace_an_independent_edit() {
        let (snapshot, _) = crate::github::dashboard::mock::sample();
        let crate::github::dashboard::RowAction::Rule(practice) =
            &snapshot.panels[0].rows[0].action
        else {
            panic!("expected a fixture rule");
        };
        for original in ["# Rules\r\n\r\nKeep this.\r\n", "# Rules\nKeep this.", ""] {
            let directory = tempfile::tempdir().unwrap();
            let path = directory.path().join("AGENTS.md");
            fs::write(&path, original).unwrap();
            let preview = RulePreview::read(directory.path(), practice)
                .unwrap()
                .unwrap();
            let patch = directory.path().join("guidance.patch");
            fs::write(&patch, preview.patch().unwrap()).unwrap();
            let output = std::process::Command::new("git")
                .current_dir(directory.path())
                .args(["apply", "--whitespace=nowarn"])
                .arg(patch)
                .output()
                .unwrap();
            assert!(
                output.status.success(),
                "{}",
                String::from_utf8_lossy(&output.stderr)
            );
            assert_eq!(
                fs::read(&path).unwrap(),
                [original.as_bytes(), preview.addition.as_bytes()].concat()
            );
            fs::write(&path, "Independent edit").unwrap();
            assert!(preview.apply().is_err());
            assert_eq!(fs::read_to_string(&path).unwrap(), "Independent edit");
        }
    }

    #[test]
    fn read_and_preview_enforce_the_same_one_mib_limit() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("AGENTS.md");
        let bytes = vec![b'x'; MAX_AGENTS_BYTES];
        fs::write(&path, &bytes).unwrap();
        assert_eq!(read_agents(&path).unwrap().unwrap().len(), MAX_AGENTS_BYTES);
        assert!(check_rule_size(Some(&bytes[..MAX_AGENTS_BYTES - 1]), "x").is_ok());
        assert!(check_rule_size(Some(&bytes), "x").is_err());

        let mut file = OpenOptions::new().append(true).open(&path).unwrap();
        file.write_all(b"x").unwrap();
        assert!(read_agents(&path).is_err());
        assert!(read_agents(directory.path()).is_err());
    }

    #[test]
    fn create_never_overwrites_a_file_created_after_preparing() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("AGENTS.md");
        let preview = RulePreview {
            path: path.clone(),
            addition: "## Rule\n".into(),
            original: None,
        };
        fs::write(&path, b"Independent changes\n").unwrap();
        assert!(preview.apply().is_err());
        assert_eq!(fs::read(&path).unwrap(), b"Independent changes\n");
        fs::remove_file(&path).unwrap();
        preview.apply().unwrap();
        assert_eq!(fs::read(&path).unwrap(), b"## Rule\n");
    }

    #[test]
    fn concurrent_creators_cannot_overwrite_the_winner() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("AGENTS.md");
        let write = |addition: &str| {
            RulePreview {
                path: path.clone(),
                addition: addition.into(),
                original: None,
            }
            .apply()
        };
        let (first, second) = std::thread::scope(|scope| {
            let first = scope.spawn(|| write("## First rule\n"));
            let second = scope.spawn(|| write("## Second rule\n"));
            (first.join().unwrap(), second.join().unwrap())
        });
        assert_ne!(first.is_ok(), second.is_ok());
        let winner = if first.is_ok() {
            "## First rule\n"
        } else {
            "## Second rule\n"
        };
        assert_eq!(fs::read_to_string(path).unwrap(), winner);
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
