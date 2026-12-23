use std::{
    io::{self, Write},
    path::{Path, PathBuf},
};

use super::{GitHubReport, Loaded, ReportKind, report_text};

pub fn export_report(report: &GitHubReport) -> io::Result<PathBuf> {
    let name = format!("github-report-{}-{}", report.number(), report.id());
    save_markdown(&std::env::current_dir()?, &name, |file| {
        write_report(file, report, "#")
    })
}

pub fn export_issues(data: &Loaded) -> io::Result<PathBuf> {
    export_issues_to(&std::env::current_dir()?, data)
}

fn export_issues_to(directory: &Path, data: &Loaded) -> io::Result<PathBuf> {
    let inbox = data.snapshot.inbox.as_ref().ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::NotFound,
            "No open report snapshot is available.",
        )
    })?;
    let (mut issues, mut feedback): (Vec<_>, Vec<_>) = inbox
        .reports
        .iter()
        .partition(|report| report.kind() == ReportKind::Issue);
    issues.sort_by_key(|report| report.number());
    feedback.sort_by_key(|report| (report.number(), report.id()));
    let repository = &data.snapshot.repository;
    save_markdown(directory, "github-issues", |file| {
        writeln!(
            file,
            "# Open reports · {}/{}\n",
            repository.owner(),
            repository.name()
        )?;
        writeln!(
            file,
            "{}\n\nCollected at {} UTC.\n",
            inbox.status(),
            data.snapshot.updated.format("%Y-%m-%d %H:%M:%S")
        )?;
        if let Some(problem) = inbox.problem() {
            writeln!(file, "> Partial report collection. {problem}\n")?;
        }
        if !issues.is_empty() {
            writeln!(file, "## GitHub issues\n")?;
            for report in issues {
                write_report(file, report, "###")?;
            }
        }
        if !feedback.is_empty() {
            writeln!(file, "## Pull request feedback\n")?;
            for reports in feedback.chunk_by(|left, right| left.number() == right.number()) {
                writeln!(file, "### Pull request #{}\n", reports[0].number())?;
                for report in reports {
                    write_report(file, report, "####")?;
                }
            }
        }
        Ok(())
    })
}

fn write_report(file: &mut impl Write, report: &GitHubReport, heading: &str) -> io::Result<()> {
    let title = markdown_label(report.title());
    writeln!(file, "{heading} {} · {title}\n", report.source_label())?;
    writeln!(file, "GitHub · <{}>  ", report.source_url())?;
    writeln!(
        file,
        "Author · {}",
        markdown_label(&report.inbox_entry().author)
    )?;
    if let Some(location) = report.location() {
        write!(file, "\nFile · {}", markdown_label(&location.path))?;
        if let Some(line) = location.line.or(location.original_line) {
            write!(file, ":{line}")?;
        }
        writeln!(file)?;
    }
    match report.body() {
        Some(body) => {
            // Keep the source readable in Markdown viewers without interpreting its HTML
            // or allowing a fence in the report to consume the next report.
            let longest_run = body.split(|ch| ch != '~').map(str::len).max().unwrap_or(0);
            let fence = "~".repeat(3.max(longest_run + 1));
            writeln!(file, "\n{fence}markdown\n{body}")?;
            writeln!(file, "{fence}\n")
        }
        None => writeln!(file, "\nNo report body.\n"),
    }
}

fn markdown_label(text: &str) -> String {
    let mut label = String::new();
    for ch in report_text(text).chars() {
        if matches!(
            ch,
            '\\' | '`' | '*' | '_' | '[' | ']' | '<' | '>' | '&' | '#' | '~'
        ) {
            label.push('\\');
        }
        label.push(if ch == '\n' { ' ' } else { ch });
    }
    label
}

fn save_markdown(
    directory: &Path,
    name: &str,
    write: impl FnOnce(&mut std::fs::File) -> io::Result<()>,
) -> io::Result<PathBuf> {
    let mut file = tempfile::NamedTempFile::new_in(directory)?;
    write(file.as_file_mut())?;
    let timestamp = chrono::Utc::now().format("%Y%m%d-%H%M%S%9fZ");
    let path = directory.join(format!("{name}-{timestamp}.md"));
    file.persist_noclobber(&path).map_err(|error| error.error)?;
    Ok(path)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::github::client::tests::sample_report;

    #[test]
    fn markdown_keeps_mixed_report_body_and_embedded_fences() {
        let mut report = sample_report();
        let body =
            "<details>\n<summary>Evidence</summary>\n\n~~~~rust\nfn example() {}\n~~~~\n</details>";
        report.body = Some(body.into());
        let directory = tempfile::tempdir().unwrap();
        let path = save_markdown(directory.path(), "github-report", |file| {
            write_report(file, &report, "#")
        })
        .unwrap();
        let markdown = std::fs::read_to_string(&path).unwrap();
        assert_eq!(path.extension().unwrap(), "md");
        assert!(markdown.contains(&report.source_url()));
        assert!(markdown.contains(&format!("\n~~~~~markdown\n{body}\n~~~~~\n")));
    }

    #[cfg(debug_assertions)]
    #[test]
    fn global_export_includes_all_reports_even_without_github_issues() {
        use crate::github::dashboard::{SourceProblem, mock};

        let (mut snapshot, history) = mock::sample();
        let inbox = snapshot.inbox.as_mut().unwrap();
        inbox.pulls.error = Some(SourceProblem::RateLimited);
        inbox.pulls.checked -= 1;
        let review = inbox
            .reports
            .iter()
            .find(|report| report.kind() == ReportKind::PullRequestReview)
            .unwrap()
            .clone();
        for (offset, kind) in [
            (1_000, ReportKind::PullRequestComment),
            (2_000, ReportKind::PullRequestReviewComment),
        ] {
            let mut report = review.clone();
            report.kind = kind;
            report.id = (review.id().get() + offset).try_into().unwrap();
            report.html_url.clear();
            report.body = Some(format!("Feedback from {kind:?}"));
            inbox.reports.push(report);
        }
        let mut expected: Vec<_> = inbox
            .reports
            .iter()
            .filter(|report| report.kind() == ReportKind::Issue)
            .map(GitHubReport::number)
            .collect();
        expected.sort();
        let mut data = Loaded {
            repository_id: std::num::NonZeroU64::MIN,
            snapshot,
            rule_root: None,
            history,
            cached: false,
            private: false,
            history_problem: None,
        };
        let directory = tempfile::tempdir().unwrap();
        let path = export_issues_to(directory.path(), &data).unwrap();
        let markdown = std::fs::read_to_string(path).unwrap();
        assert!(markdown.contains("> Partial report collection."));
        let numbers: Vec<std::num::NonZeroU64> = markdown
            .lines()
            .filter_map(|line| line.strip_prefix("### Issue #"))
            .map(|heading| heading.split_whitespace().next().unwrap().parse().unwrap())
            .collect();
        assert_eq!(expected, numbers);
        let inbox = data.snapshot.inbox.as_mut().unwrap();
        inbox
            .reports
            .retain(|report| report.kind() != ReportKind::Issue);
        let path = export_issues_to(directory.path(), &data).unwrap();
        let markdown = std::fs::read_to_string(path).unwrap();
        let inbox = data.snapshot.inbox.as_ref().unwrap();
        assert!(markdown.contains(&format!("0 issues, {} PR reports.", inbox.reports.len())));
        let group = format!("### Pull request #{}\n", review.number());
        assert_eq!(markdown.matches(&group).count(), 1);
        let (_, group) = markdown.split_once(&group).unwrap();
        let group = group.split("\n### Pull request #").next().unwrap();
        assert_eq!(group.matches("\n#### ").count(), 3);
        for report in &inbox.reports {
            assert!(markdown.contains(&report.source_url()));
            assert!(markdown.contains(report.body().unwrap()));
        }
    }
}
