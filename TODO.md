# Issues triage and delegation

## Tasks

- [x] Collect the inbox from GitHub.
  - [x] Discover open issues and pull requests without the metrics date filter.
  - [x] Show published PR conversation comments, submitted reviews and inline findings. Keep file locations and publisher identities from GitHub.
  - [x] Reuse PR reads for the historical sample where possible. Distinguish partial coverage from an empty inbox.
- [x] Expose reports in both interfaces.
  - [x] Put the list above the metric cards. Show the author, source number and title on each row.
  - [x] Open the selected report to read its text and see its source. Let the operator edit a local delegation draft and return to the source.
  - [x] Run the existing report checks before dispatching the draft. Show approval or error status beside the draft.
- [x] Explain the metric cards in both interfaces.
  - [x] Put a themed `!` button in each card header. Open the focused card's help with `Ctrl+H` and document that shortcut in both guides.
  - [x] Explain what the chart counts, how to read it and what its action prepares.
- [x] Verify collection and handoff with GitHub and model fixtures.
- [x] Verify focus, editing and narrow terminal layouts with terminal fixtures. Check desktop compilation.
- [x] Have an independent reviewer check the change against the guarantees and address the findings.

## Acceptance guarantees

| Scenario | Expected behavior |
| --- | --- |
| Open issues and PRs, including ones older than the dashboard window | Reports appear even when all four metrics are zero. Each row identifies its publisher and issue or PR. A CodeRabbit inline finding or review opens its published body, including any agent prompt it contains. |
| Multiple reports, a second API page or an interrupted PR collection | Published records stay distinct by source ID. Draft reviews stay hidden. A partial collection shows its coverage and any GitHub error. |
| Edit a report, then continue | The original remains readable. The local draft can be edited or discarded. The review shows the text being sent. The draft and report identity are bound to the same review. |
| CodeRabbit is outside the allowlist | Its reports appear after collection. A clean report requires manual approval after review. A clean approved source follows the configured policy. Explicit prompt injection in the draft blocks delivery. |
| Refresh, change repositories or change the report during review | Loading, unavailable and empty states stay distinct. Review and dispatch preserve the existing live checkout, provenance, policy and session checks. Changed source content requires a fresh review. |
| Focus a card by clicking or using Tab, then press Ctrl+H | The matching help opens. The `!` button opens the same help with readable contrast. Escape returns to the dashboard. Each help explains the chart and its action in a short paragraph. |
| Left-click outside an Issues overlay in the terminal | The overlay closes. The click is consumed before reaching the dashboard, header or sidebar. |

## Practical checks

1. Open the debug fixture with `cargo run --bin morpheus -- --mock-issues` or
   `cargo run --features gui --bin morpheus-gui -- --mock-issues`. Open a human
   report and a CodeRabbit report. Check the author prefix and the original
   text. Save a multiline edit, then reopen the editor and cancel a new edit.
2. Use a narrow window and a light theme. Move focus to each card with Tab
   and open its help with Ctrl+H. Compare with the `!` button and press Escape
   to return. Browse reports beyond the first visible rows.
3. In a live checkout, open `/issues` with CodeRabbit outside the allowlist.
   Open a CodeRabbit prompt, edit a narrow assignment, and choose **Review &
   send** in an idle Ask session. Confirm the edited text and source IDs before
   approval. The approval starts one Ask turn for the selected report.
4. Repeat the check with a known allowlisted source and with a report that
   changes between review and approval. The first follows the configured
   policy. The second prompts for a fresh review before any turn starts.

## References

- [GitHub REST issue discovery](https://docs.github.com/en/rest/issues/issues?apiVersion=2026-03-10#list-repository-issues)
- [GitHub REST review discovery](https://docs.github.com/en/rest/pulls/reviews?apiVersion=2026-03-10#list-reviews-for-a-pull-request)
- [CodeRabbit agent prompts](https://www.coderabbit.ai/blog/fix-all-issues-with-ai-agents-a-quality-of-life-improvement)
