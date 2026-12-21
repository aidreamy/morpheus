# Triage and delegate GitHub reports

Use `/issues` to review open GitHub issues and published pull request feedback.
You can send a report to a fresh Morpheus session, a new agent pane, or an
external agent running directly in the background. See
[Read the Issues dashboard](issues-dashboard.md) for the cards and history.

| Screen | What you do there |
| --- | --- |
| `/issues` | Read reports, edit a delegation draft, and review and send it. |
| `/settings` → **Integrations** | Configure the repository, GitHub account, approval policy, and where reports go. |
| Terminal `/router` → **Fallback Issues** | Set the harness priority list for **Auto**. A specific harness such as **Morpheus (default)** works directly from Integrations. |

## Send your first report

For the Morpheus example below, configure a provider and select a model first.
See the [usage quick start](README.md#quick-start).

1. **Open a checkout of the GitHub repository.** Switch to the chat whose
   checkout should receive the work. Its Git `origin` selects the dashboard
   repository by default. To pick a different repository for the dashboard,
   set **GitHub repository** under **Integrations** to `owner/repository`. To
   send a report, open Issues from a checkout whose `origin` matches that
   repository.
2. **Connect GitHub if needed.** Go to `/settings` → **Integrations** →
   **GitHub account**. Where browser sign-in is available, choose **Login**
   in the terminal or **Connect GitHub** on the desktop. You can also save
   an access token with read access to Issues and Pull requests. Public
   repositories can be browsed anonymously. See
   [GitHub account setup](setup.md#github) for credentials and account switching.
3. **Choose a destination, harness and mode.** In `/issues`, scroll below the
   dashboard to **Configure issue delegation** and choose **Open Issues
   settings**. In the terminal, `PageDown` brings that section into view.
   For a first run, choose **New background session**, **Morpheus (default)**,
   and **Build**. Leave **Always ask for GitHub approval** on to review each
   report before it is sent. If you want **Auto**, set up the
   [fallback chain](#choose-a-fallback-chain-with-auto) first.
4. **Review a report.** Return to `/issues` and open a row in **Open reports**.
   Use **All reports** in the terminal or **Show more reports** on the desktop
   to browse farther. Choose **Edit draft** if you want to change the text sent
   to the agent. The draft starts with the CodeRabbit prompt when available,
   or the report body. Save with `Ctrl+S` in the terminal or **Save draft**
   on the desktop. **Reset draft** restores the initial text. Choose
   **Review & send** when ready. From the evidence view of a metric finding,
   **Send to agent** starts the same review with the original source.
5. **Confirm and follow the work.** Check the report, its source chain, the
   resolved destination, and the harness and mode shown at review. Choose
   **Approve and send** when asked. Morpheus checks the live report and
   destination checkout before starting. If the source changed during review,
   refresh Issues and review the updated report. Use the destination table
   below to find the result.

## Choose a destination

| Issues destination | Compatible harnesses and where to follow the work |
| --- | --- |
| **New background session** | Morpheus or an installed external harness. Open the new entry in terminal session history or the new desktop tab. Your current chat stays selected. The turn output goes to the log shown after dispatch. |
| **New visible session** | Desktop only. Morpheus or an installed external harness. The new tab becomes the selected tab. |
| **New agent pane in this chat** | Morpheus or an installed external harness using its configured pane transport. Follow the fresh pane in the current chat’s Agents view and answer requests there. A pane created from Issues has an **I** flag. |
| **External agent in background** | An installed external ACP agent or native server. Morpheus runs it directly and shows the log path after dispatch. This destination supports **Build** and **Yolo**. In Build, requests that require approval are cancelled. Use a pane for interactive approval. |

**Build** is the default mode. Morpheus sessions and compatible panes also
offer **Ask** for investigation. External primary sessions use **Build** or
**Yolo**. **Yolo** applies the selected harness’s Yolo permissions to the
turn. The mode shown at review is used for the report.

Background logs are under `issues/logs/` in the data directory printed by
`morpheus paths`. The terminal runs one primary turn at a time. If a primary
turn is active, wait for it to finish before starting a new background
session, or choose a fresh pane or a direct external background run.

## Choose a fallback chain with Auto

Use **Auto (Router → Fallback Issues)** when you want Morpheus to pick a
harness from a priority list.

1. Open `/router` in the **terminal** and select the **Fallback Issues** tab.
   Click the tab title or use the left and right arrow keys. The desktop uses this
   saved chain when you select **Auto** in desktop settings.
2. In **Available Harnesses** on the left, add your preferred harness first.
   Click its row or select it with the up and down arrows and press `Enter`.
   Add the remaining harnesses in priority order. New entries append to the
   **Fallback Chain** on the right. Press `Tab` to move between columns.
3. To move a harness to the top, select it in **Available Harnesses**,
   type `1` and press `Enter`. To remove a harness, select it in
   **Fallback Chain** and press `Delete` or `Backspace`. Changes save as
   you edit the chain.
4. Return to `/settings` → **Integrations** and set **Issues harness** to
   **Auto (Router → Fallback Issues)**. Then reopen `/issues` and review a
   report to see the selected harness.

Morpheus uses the first installed entry compatible with the destination and
its saved transport. For example, a chain with Morpheus followed by OpenCode
can use Morpheus for **New background session** and skip to a compatible
OpenCode entry for **External agent in background**. If the chain is empty
or has no compatible entry, edit it in the terminal or select a specific
compatible harness in Integrations.

## Understand approval

With **Always ask for GitHub approval** on, you confirm every report. Turning
it off enables the **GitHub identities** allowlist. In that mode, automatic
delivery requires approved source identities and a clean report assessment.
Unverified or unapproved sources, suspicious content, and an unavailable
assessment require confirmation. An explicit prompt-injection finding blocks
delivery in that mode. Use **Copy source IDs** from review to copy verified
identities into the allowlist. See [GitHub approval settings](setup.md#github)
for the accepted ID formats and account rules.

A saved public snapshot can supply dashboard counts while a live collection
runs. Sending requires a fresh report from GitHub and a matching checkout.
If sending is unavailable after loading, check the checkout’s origin, the
GitHub account’s read access, and any error shown on the dashboard. Use
**Refresh** after correcting the problem.
