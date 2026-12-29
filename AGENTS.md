# Agent instructions

## Building and testing on a memory-constrained machine

This repo's `.cargo/config.toml` caps build parallelism and test parallelism
(`jobs = 2`, `RUST_TEST_THREADS = 4`) because the dev machine has 13 GB of RAM
and freezes under a full `cargo test --workspace` at default parallelism. The
caps apply automatically to any `cargo` command run from inside the repo -
**use plain `cargo test` as you normally would; do not add `--test-threads`
or `-j` flags yourself**, they are already handled.

- Prefer scoped runs: `cargo test -p morpheus-tools --lib fs::` instead of the
  whole workspace when you only changed one module.
- Do NOT delete or override `.cargo/config.toml` and do NOT run cargo with
  `CARGO_BUILD_JOBS` / `RUST_TEST_THREADS` env overrides - a full-parallelism
  run OOM-kills the machine (verified: `rustc` gets SIGKILLed by the kernel).
- If the machine feels sluggish mid-build, it is swap pressure; wait instead
  of starting a second cargo process in parallel.

# UI feedback rule

Toasts only inform. Never use a toast to show a loading or progress state.
For a loading state, render a spinner in the component or screen that owns
the work. In the TUI, use the shared `SpinnerState` component; in the GUI,
use the shared spinner component (`src/gui/component/spinner.rs`).

# Component semantics

Put a command or feature where its meaning matches the screen it opens. Read
an existing route before wiring a command to it. The `router` route manages
model fallback chains only; never put stations, destinations, or other
selectable lists there. A station list is a picker, not fallback navigation:
reuse the existing model-picker/list component and show the configured
stations directly, as `/stations` does. When a plan names an area, verify that
the area's purpose matches the command; if the code's semantics conflict with
the named area, follow the semantics and report the mismatch. Never add a
silent fallback to the local station: an invalid or unavailable station must
fail explicitly.

# COMMIT INSTRUCTION.

Follow the project's commit conventional: `type(escopo)`

## Rules
- Use only valid scopes. Never invent or use non-existent scopes.
- Write the commit body in prose.
- Commits involving multiple tasks must be organized into separate paragraphs.
- Omit the scope from the header, keeping only the type, only when the
  change has two or more significant scopes, for example code from two
  unrelated areas.
- Documentation is not a second scope when it describes the work of the
  main scope. An ADR, a usage page or a changelog entry written for that
  work keeps the scope, as in `feat(server): ...`.
- Omit the scope when the documentation is a change of its own, such as a
  correction of a page from another area. Every such change drops the scope,
  and the header keeps only the type.
- Keep commits well-organied and properly formattted, avoiding excessively long lines.
