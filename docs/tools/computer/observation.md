# Observed targets and guarded actions

Snapshot and screenshot results hand back **session-scoped references** to the
UI they captured. An action can then target the observed element or image point
instead of a coordinate copied by hand. This binds the action to the live
window: the target is resolved again before input is sent, and stale or
ambiguous contexts are rejected.

## Reference shapes

| Reference | Fields | Produced by |
| --- | --- | --- |
| `ObservedElement` | `observation_id`, `element_id` | Snapshot lines (element reference) and annotated screenshot legend rows. |
| `ObservedPoint` | `observation_id`, `image_x`, `image_y` | A plain screenshot (the delivered image is scoped to the window or surface captured). |

Pass `observed` to [`act`](act.md) or the `observed` pointer fields to
[`control`](control.md). The tool resolves the element's **current** bounds at
dispatch time, so a window that moved or a widget that was recreated does not
leave a stale click.

### Lifetime and scope

- References belong to one computer session. Recent observations keep up to
  12 entries and 48 MB of image data; older ones are dropped.
- Using an expired reference, or one from another session, returns an error
  telling you to take a fresh snapshot or screenshot.
- An `element_id` must come from the same observation. An ID absent from that
  snapshot is rejected.
- `ObservedElement` is for tree observations. Plain screenshot points use
  `ObservedPoint` with `image_x`/`image_y` from the delivered image.

## Revalidation before input

Observed targets are checked against the live window:

- The window must still exist and the selector root must still match the
  observed window.
- A target missing from the current window, or matching ambiguously, is
  rejected before dispatch.
- A screenshot point is rechecked against the live window. If the region can
  no longer be verified, the input is not sent and `rejected` explains why,
  with `crop` carrying a fresh image of the target area for the next decision.
- Guarded typing checks that the expected element actually holds focus
  before entering text.
- On X11, pointer ownership is verified to be native before input.

## Guarded semantic actions (`computer_act`)

An observed `computer_act` step accepts a `guard` object:

| Field | Type | Meaning |
| --- | --- | --- |
| `precondition` | `UiCondition` | Required state before any input and again before the primary action. |
| `expect` | `UiCondition[]` | Up to four alternative outcomes that confirm the action. Include a durable outcome (such as a new record) when a toast may disappear. |
| `reopen` | `ReopenTarget` | A known reversible opener from the same observation: `element_id` (distinct from the primary target) and `action` (`press`, `expand` or `show_menu`). |

A `UiCondition` has a unique `selector` (no alternatives or `nth`), an optional
`scope` observed element, and either a `state` or an exact `value` (not both).

A guarded action can recover a missing element through the `reopen` opener and
verify guarded actions against the observed window. The timeout for a guarded
action is capped at 10 seconds (default 3000 ms on the step). Recovery input
stays under the existing Build mode permission checks.

### Guarded outcomes

Every guarded step reports a status:

| Status | Meaning |
| --- | --- |
| `not_dispatched` | Input was not sent. |
| `dispatched` | Input was sent; its outcome was not confirmed. |
| `confirmed` | The expected condition was observed. |
| `already_satisfied` | The expected outcome was already true before input. |
| `uncertain` | A mutating step was sent but its result could not be verified. Read the current UI before repeating it. |

`GuardedStep` also carries the step number, `detail`, an optional fresh
`snapshot`, and `reopen_attempted` when recovery input was tried. A pending
semantic input is stopped when a computer action is canceled.

## Permissions

Observed targets use the existing desktop permission checks:

- Build mode approves element-form actions per call, naming their root.
- Coordinate-form steps and plain screenshot points stay denied in Build
  mode, because the approval dialog can move the pointer between measure and
  click.
- Guards and recovery follow the same checks.
- `Ask` rejects input; `Yolo` and `Command` dispatch without a dialog.

## See also

[`snapshot`](snapshot.md) · [`screenshot`](screenshot.md) ·
[`act`](act.md) · [`control`](control.md) ·
[`sequence` and routines](sequence.md)
