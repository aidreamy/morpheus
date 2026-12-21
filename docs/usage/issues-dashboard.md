# Read the Issues dashboard

[Issues walkthrough](issues.md) · [Terminal UI](tui.md) · [Desktop GUI](gui.md)

Open `/issues` from a project chat. On the desktop, you can also choose
**Issues** from the `F10` menu. The dashboard defaults to the GitHub
`origin` of the main agent’s checkout and shows the last 30 calendar days
of activity in UTC.

Start with **Open reports** to browse open issues and published feedback on
open pull requests, including older reports. Open a row to read the original
text and the CodeRabbit prompt when present. Use **All reports** in the
terminal or **Show more reports** on the desktop to see more entries.

## Read activity and findings

The repository, date range and coverage are listed above the cards. The
coverage counters show how many recent pull requests and issue histories
were checked. An underscore marks an unmeasured value. Use **Refresh**
to fetch a new snapshot. Saved public counts can appear while GitHub
responds.

| Card | What it shows | Action |
| --- | --- | --- |
| **Recurring practices** | Repeated matches for patterns you define in `.morpheus/practice-catalog.toml`. | **Preview rule** appears for practices with guidance for `AGENTS.md`. |
| **Regressions to cover** | Reports about behavior that used to work. | **Draft test** prepares a case to verify against the repository. |
| **Reopened issues** | Reopenings grouped by week. | **Draft validation** prepares a checklist for rechecking an earlier fix. |
| **Reports to clarify** | Open reports missing an expected result or, for bugs, steps to reproduce. | **Draft question** prepares a request for the missing information. |

Open a finding by its title to read the evidence. Select **!** in a card’s
header, or focus the card and press `Ctrl+H` to read its chart guide. In
the terminal, drag across text in the detail box and release to copy it.

A rule preview requires a checkout whose Git `origin` matches the repository
shown in Issues. Use **Apply rule** in the terminal or **Create AGENTS.md**
on the desktop to create a missing file. Use **Copy patch** to review a change
to an existing file.

> Keep **Recurring practices** disabled for public repositories and
> repositories that accept reports from untrusted contributors. Spam can
> distort findings and local history. See the
> [practice catalog guide](issue-practices.md#known-spam-limitation) for the
> limitation and how to keep this card disabled.

## Read monthly history

Choose **History** to see UTC monthly observations. Morpheus counts a practice
match or regression report when first observed. Reopenings are grouped by
their GitHub event date and represent observed minimums. The clarification
count shows the latest sample for each month. An underscore means unmeasured
and `≥` marks an observed minimum.

History records coverage alongside counts in `issues/github.sqlite3` under
the data directory printed by `morpheus paths`. It grows as you collect
data. A reopening can appear in a month before your first collection. The
database stores chart summaries, counts and keys for deduplicating
observations. Private history requires confirmed read access to issues and
pull requests.

## Development mock

Open a debug build with fixture data when checking the dashboard:

```sh
cargo run --bin morpheus -- --mock-issues
cargo run --features gui --bin morpheus-gui -- --mock-issues
```

Choose the command for your interface. The fixture includes the inbox, four
charts, findings and monthly history. Try opening a report, editing the
draft, or pressing **Refresh**. The mock reloads offline. A rule created
in the mock is written to a temporary `AGENTS.md`. Start the app
without the flag to use live GitHub data.
