# `sequence` and routines - window-scoped workflows

These tools run several desktop steps in one call:

- `computer_sequence` runs a bounded sequence of mixed desk steps inside one
  observed window.
- `computer_routine` learns, runs and repairs a saved **routine**: a
  versioned, parameterized template for a reusable UI workflow.
- `computer_routine_list` lists the saved routines without opening any
  application.

All three use the observed references and guarded outcomes described in
[observed targets](observation.md).

---

## `computer_sequence`

```
Computer::sequence(&self, input: &ComputerSequence) -> Result<SequenceOutput, String>
```

A sequence starts from an `observed` reference to the window that owns it. Its
selectors are relative to the **active window** and must match uniquely.

| Field | Meaning |
| --- | --- |
| `observed` | Reference in the window that owns the sequence. Required. |
| `steps` | Between 1 and 24 steps. Required. |
| `timeout_ms` | Shared deadline for the whole sequence. Default 10 000; range 1–30 000. |
| `snapshot_depth` | Include a fuller snapshot on success or interruption. At most 12. |

### Step kinds

Every step has a `kind`:

| `kind` | What it does |
| --- | --- |
| `act` | Semantic action on `selector` (default `press`), with optional `value`, `numeric_value`, `range`, and an optional `reopen` observed opener. Use `set_value` to replace an editable field. |
| `pointer` | Verified pointer action on `selector`: `action`, `dx`, `dy`. |
| `pointer_up` | Releases the pointer. |
| `key` | Taps `key` while `selector` holds focus. |
| `key_down` / `key_up` | Presses and releases a key across steps. `key_up` needs no selector. |
| `text` | Types `text` into `selector`. |
| `wait` | Waits for `selector` to reach `state` or `value`. |
| `enter_dialog` | Binds a newly opened modal by `selector` after a guarded opener. |
| `leave_dialog` | Waits for that modal to close, then resumes in the original window. |

### Dialog transitions

After a step that can open a modal, use `enter_dialog` with the modal's unique
selector, then act inside it. Use `leave_dialog` after dismissing it and verify
the durable outcome with a `wait` step in the original window.

### Receipts and interruption

- The output lists every step with its guarded status. A `stopped_at` value
  marks the step where execution stopped and preserves earlier receipts.
- A mutating step can report `uncertain` after dispatch. Read the result
  before repeating it.
- On interruption, a bounded fresh snapshot is included when the window can
  still be identified; raise `snapshot_depth` for a fuller one.
- Key and button holds belong to the call and are released when it ends.

---

## `computer_routine_list`

```
Computer::routine_list(&self, input: ComputerRoutineList) -> Result<Vec<RoutineSummary>, String>
```

Lists saved routines. The catalog works while applications are closed.

| Field | Meaning |
| --- | --- |
| `app` | Optional exact application name, compared case-insensitively. |

Each summary contains `id`, `app`, `purpose`, `entry` (the visible entry
check), `parameters` (name → `text`, `integer` or `url`), `revision` and
`verified_on` (`platform`, `app_version`, `locale`).

The catalog is stored under the local data directory for Morpheus in
`computer/routines/<id>.json`.

---

## `computer_routine`

```
Computer::routine(&self, input: ComputerRoutine) -> Result<RoutineOutput, String>
```

One tool with three operations, selected by `operation`:

### `learn`

Runs an observed window-scoped template once and saves it **only after a new
result is verified**.

| Field | Meaning |
| --- | --- |
| `observed` | Reference to the application window to record. Required. |
| `definition` | The routine template. Required. |
| `parameters` | Values bound to the template parameters. Required. |
| `app_version` | Application version, kept with the verification record. |

A `definition` has:

| Field | Meaning |
| --- | --- |
| `id` | Catalog ID: lowercase letters, digits and hyphens. |
| `purpose` | Short reusable description (up to 240 characters). |
| `window` | Single selector for the top-level window, with no task-specific values. |
| `entry` | Visible UI marker inside that window required before input. |
| `parameters` | Declared parameters (`text`, `integer`, `url`), up to 16. |
| `steps` | `computer_sequence` steps. Start in the main window and end there with a `wait` that verifies the durable result. |
| `navigation` | Optional reversible menu/panel openers (`step`, `selector`, `action`: `press`, `expand` or `show_menu`). |
| `timeout_ms` | Deadline for the routine, including scoped waits. |

Use `{{name}}` for task values in step text, values and quoted selector
labels. Keep private inputs out of model-visible calls and use only reusable
UI labels in the template. Saved routines refuse raw pointer-down/up gestures,
`perform_action` and numeric ranges.

### `run`

| Field | Meaning |
| --- | --- |
| `id` | Routine ID from `computer_routine_list`. |
| `parameters` | Exactly the declared parameters. |

Run resolves the running application and current window, checks the entry
conditions and runs the routine in one call. If the final outcome is already
satisfied, it returns `verified` and `already_satisfied` without sending
input. The routine must have been verified on the current platform. A
duplicate call is blocked while a stopped call's checkpoint blocks replay.

### `repair`

If a stopped call returns a `resume` token, repair can replace the unfinished
suffix in the same live context.

| Field | Meaning |
| --- | --- |
| `resume` | Resume token returned by the stopped routine. Checkpoints expire after 300 seconds. |
| `steps` | Replacement suffix, beginning at `stopped_at`. Must keep the original final outcome step. |
| `navigation` | Reversible openers in the replacement suffix, using original step numbers. |
| `app_version` | Application version, if known. |

Repair preserves already dispatched actions. The replacement is saved only
after verification. If desktop input changed since the stop, or the last
verified condition changed, repair rejects the token and asks for a fresh
inspection.

### Output

`RoutineOutput` contains `id`, `verified`, `already_satisfied`, an optional
`saved_revision`, an optional `catalog_error`, an optional `resume` token, and
the `sequence` output when steps ran.

---

## Permissions

| Tool | Ask | Build | Yolo / Command |
| --- | --- | --- | --- |
| `computer_sequence` | Denied | Approved per call; the approval names the resolved window and any observed openers. Coordinate steps are denied. | Allowed |
| `computer_routine` | Denied | Approved per call with the resolved plan (parameters already bound). | Allowed |
| `computer_routine_list` | Allowed | Allowed | Allowed |

## See also

[`observation`](observation.md) for observed references and guards ·
[`act`](act.md) · [`control`](control.md) · [`wait`](wait.md)
