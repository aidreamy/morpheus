# Define recurring practices in Issues

The **Recurring practices** card in `/issues` counts distinct text matches for
the practices you define. Open a finding to inspect its sources and preview
guidance for `AGENTS.md`.

## Known spam limitation

**We recommend keeping Recurring practices disabled for public repositories and
for any repository that accepts reports from untrusted contributors.**

This temporary implementation uses phrase matching on issues and published pull
request feedback. The dashboard and local **History** count those matches
without requiring verification or maintainer review. Spam can inflate the counts
and create misleading findings. Check the sources and the relevant code before
applying guidance to `AGENTS.md`.

The GitHub approval policy and allowlist govern **Review & send**. The dashboard
counts matches independently of report delegation. To disable the card for one
project, save `{"practices": []}` in the project's `.morpheus-issues.json` and
refresh. The empty project catalog takes precedence over a global catalog.

## Add a catalog to one project

Choose a project whose contributors you trust. Create `.morpheus-issues.json`
at the root of its Git checkout. You can open your Morpheus session in a
subdirectory of that checkout. Outside Git, Morpheus checks the session's
working directory.

For example, suppose the project's reviews use the phrase `retry without a limit`
for background jobs that can run indefinitely. Add a practice for that feedback.

```json
{
  "practices": [
    {
      "id": "bounded-retries",
      "title": "Retries without a limit",
      "phrases": ["retry without a limit", "unbounded retries"],
      "guidance": "Set a retry limit and stop when the operation is cancelled.",
      "review": "Check that repeated failures eventually return an error.",
      "impact": "A failing job can keep using workers after it should stop."
    }
  ]
}
```

Open `/issues` and choose **Refresh** after saving the file. Morpheus reads the
catalog again, collects recent GitHub activity, and checks the reports against
your phrases. A practice appears in **Findings** after two distinct matches in
the same sample. Open the finding to read the reports behind the count. You can
copy and adapt the example above. Normal sessions start with an empty catalog
until you provide a file.

## Choose where to keep the file

Morpheus looks for the same filename in this order. The first file it finds
supplies the whole catalog.

| Order | Location | Scope |
| --- | --- | --- |
| 1 | `.morpheus-issues.json` in the session's project root | That checkout |
| 2 | `~/.agents/.morpheus-issues.json` | Projects that have no local catalog |
| 3 | `.morpheus-issues.json` in the Morpheus data directory | Projects that have neither of the first two files |

The Morpheus data directory defaults to `~/.local/share/morpheus` on Linux and
uses the operating system's application data directory on Windows and macOS.
Run `morpheus paths` and look for `data` to see the exact path, including any
`MORPHEUS_DATA_DIR` override. On Windows, `~/.agents` is `.agents` under your
user home folder. [Morpheus storage paths](install.md#where-the-files-live)

Use project catalogs to enable the card only in trusted repositories and to
capture conventions specific to each codebase. A global catalog is useful when
your projects share review vocabulary. A project's own catalog takes precedence
and supplies all of its practices.

## Write and refine a practice

| Field | Required | Meaning |
| --- | --- | --- |
| `id` | Yes | A unique, stable identifier. Use lowercase ASCII letters, digits, hyphens, or underscores. Morpheus uses it to recognize a rule already in `AGENTS.md`. |
| `title` | Yes | The name shown in the chart and in the proposed rule. |
| `phrases` | Yes | An array of one or more literal phrases. A line matches when it contains any phrase in the array. Matching ignores case and uses the punctuation and spaces inside each phrase. |
| `guidance` | Yes | What the proposed rule tells an agent to do when implementing. |
| `review` | No | A concrete check to include under **Before finishing** in the proposed rule. |
| `impact` | No | A short explanation of the consequence, shown alongside the finding's sources. |

The file is standard JSON. Use double quotes and omit trailing commas. Keep
each individual text value to a single line. Characters such as `.` and `*` in
a phrase match themselves. The file must be a regular file up to 1 MiB.

Start with specific language taken from real reviews. A phrase such as `retry`
also matches neutral discussions of working retry code. Add an alternative when
you find a genuine report that reviewers describe differently. Keep an existing
ID when you edit its title or guidance. When you change its phrases, the chart
and history use the new definition, and older measurements with the previous
phrases stay out of that practice's count.

## Read the results and review a rule

The card counts matches in the dashboard's recent activity sample. The two
matches that make a finding visible can come from different issues or from
separate locations in the same pull request. A line that contains two phrases
from the same practice can contribute at most one match to that practice.

Choose **Preview rule** on a finding when the checkout's `origin` matches the
repository shown by `/issues`. The preview uses the `guidance` and `review` you
wrote. Choose **Apply rule** in the terminal or **Create AGENTS.md** on desktop
to create a missing file. For an existing `AGENTS.md`, choose **Copy patch** and
review and apply the patch in your checkout.

When the rule's ID is already present in `AGENTS.md`, Morpheus reports that the
rule is already installed. Edit that existing entry when you want to update its
guidance.

| What you see | What to check |
| --- | --- |
| Prompt to add a catalog | Check the filename and project root, or the global locations listed above. |
| The catalog is empty | Add a practice to the selected file. An empty project file takes precedence over global files. |
| Could not load the catalog | Read the displayed path and error, fix that file, and refresh. Morpheus keeps the other cards available while the practice catalog is invalid. |
| `0 repeated` | Check the GitHub sample and the wording of your phrases. The card needs two distinct matches for one practice in a single sample. |
| A finding has no rule preview | Check that the dashboard repository matches the checkout's Git `origin`. Saved charts show counts while a live refresh loads the sources. |
