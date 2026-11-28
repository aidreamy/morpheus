//! Measure a complete desktop form task with the production computer tools.
//!
//! Run with `cargo run -p morpheus-tools --example computer-benchmark -- 3 350 75`.
//! Arguments are samples per scenario, simulated model delay in milliseconds,
//! and simulated approval delay in milliseconds. The example launches itself
//! under Xvfb with a private session bus. Install Xvfb, xauth, dbus-run-session,
//! and Python 3 with GTK 3/PyGObject to run it. Output is JSON Lines.
//! Pass `--observations` for observation binding or `--recovery` for
//! bounded recovery and effect verification scenarios. `--regressions`
//! checks stale target, focus, cancellation and outcome errors. Use
//! `--sequence` to verify a mixed operation in one tool call.
//! Use `--polish` for input, app resolution and capture regressions.
//! Use `--routines [samples model_ms approval_ms]` to replay persisted routines.
//!
//! The scripted planner makes its next decision after observing a tool result.
//! It supplies targets identified in the test observations, giving a
//! reproducible measure of UI drift and the cost of extra rounds. The
//! known-path reference uses today's tools with a preconfigured sequence
//! to model a single routine selection.

use std::{
    io::{BufRead, BufReader, Write},
    path::Path,
    process::{Child, ChildStdin, ChildStdout, Command, ExitCode, Stdio},
    time::{Duration, Instant},
};

use morpheus_tools::computer::{
    self, ActAction, Computer, ComputerAct, ComputerControl, ComputerScreenshot, ComputerSnapshot,
    ComputerWait, ObservedElement, ObservedPoint, ObservedPointer, SnapshotFormat, WaitState,
};
use serde::{Deserialize, Serialize};
use serde_json::json;

mod polish;
mod regressions;
mod routines;
mod sequences;
use xa11y::{App, AppExt, Point};

const ADD: &str = "button[name='Add server']";
const ACTIONS: &str = "button[name='Actions']";
const NAME: &str = "text_field[name='Server name']";
const ENDPOINT: &str = "text_field[name='Endpoint']";
const SAVE: &str = "button[name='Save server']";
const EXPECTED_ENDPOINT: &str = "https://example.invalid/mcp";
const TIMEOUT_MS: u64 = 300;

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

fn main() -> Result<ExitCode> {
    let mut args = std::env::args().skip(1).peekable();
    if args.next_if_eq("--isolated-display").is_none() {
        let mut desktop = Command::new("xvfb-run")
            .args(["-a", "-s", "-screen 0 900x600x24 -nolisten tcp"])
            .args(["dbus-run-session", "--"])
            .arg(std::env::current_exe()?)
            .arg("--isolated-display")
            .args(args)
            .env_remove("WAYLAND_DISPLAY")
            .env("XDG_SESSION_TYPE", "x11")
            .env("GDK_BACKEND", "x11")
            .env("NO_AT_BRIDGE", "0")
            .stdout(Stdio::piped())
            .spawn()?;
        // Session bus services can also write to stdout. Keep stdout
        // usable as a JSON Lines input and route their diagnostics away.
        let output = desktop.stdout.take().expect("piped stdout");
        for line in BufReader::new(output).lines() {
            let line = line?;
            if serde_json::from_str::<serde_json::Value>(&line).is_ok() {
                println!("{line}");
            } else {
                eprintln!("{line}");
            }
        }
        return Ok(if desktop.wait()?.success() {
            ExitCode::SUCCESS
        } else {
            ExitCode::FAILURE
        });
    }

    if args.next_if_eq("--observations").is_some() {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()?
            .block_on(test_observations())?;
        return Ok(ExitCode::SUCCESS);
    }

    if args.next_if_eq("--recovery").is_some() {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()?
            .block_on(test_recovery())?;
        return Ok(ExitCode::SUCCESS);
    }

    if args.next_if_eq("--regressions").is_some() {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()?
            .block_on(regressions::run())?;
        return Ok(ExitCode::SUCCESS);
    }

    if args.next_if_eq("--sequence").is_some() {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()?
            .block_on(sequences::run())?;
        return Ok(ExitCode::SUCCESS);
    }

    if args.next_if_eq("--polish").is_some() {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()?
            .block_on(polish::run())?;
        return Ok(ExitCode::SUCCESS);
    }

    let routine_replay = args.next_if_eq("--routines").is_some();
    let samples = args.next().map_or(Ok(3), |value| value.parse::<usize>())?;
    let model_ms = args.next().map_or(Ok(350), |value| value.parse::<u64>())?;
    let approval_ms = args.next().map_or(Ok(75), |value| value.parse::<u64>())?;
    if samples == 0 || args.next().is_some() {
        return Err("expected a positive sample count, model delay, and approval delay".into());
    }

    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?
        .block_on(async {
            if routine_replay {
                routines::run(samples, model_ms, approval_ms).await
            } else {
                run(samples, model_ms, approval_ms).await
            }
        })?;
    Ok(ExitCode::SUCCESS)
}

struct Fixture {
    child: Child,
    stdin: ChildStdin,
    stdout: BufReader<ChildStdout>,
}

#[derive(Deserialize)]
struct FixtureState {
    opened: usize,
    reopened: usize,
    cover_clicked: usize,
    add_center: Option<[i32; 2]>,
    saved: Vec<RecordedSave>,
}

#[derive(Deserialize, PartialEq, Eq, Hash)]
struct RecordedSave {
    document: String,
    name: String,
    endpoint: String,
}

impl Fixture {
    fn start() -> Result<Self> {
        let path =
            Path::new(env!("CARGO_MANIFEST_DIR")).join("examples/computer/benchmark_fixture.py");
        let mut child = Command::new("python3")
            .arg(path)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()?;
        let mut fixture = Self {
            stdin: child.stdin.take().expect("piped stdin"),
            stdout: BufReader::new(child.stdout.take().expect("piped stdout")),
            child,
        };
        fixture.read_reply()?;
        // Let GTK register its tree with AT-SPI before capturing the warmup.
        App::by_pid(fixture.child.id(), Duration::from_secs(3))?;
        Ok(fixture)
    }

    fn command(&mut self, command: &str) -> Result<FixtureState> {
        writeln!(self.stdin, "{command}")?;
        self.stdin.flush()?;
        self.read_reply()
    }

    fn read_reply(&mut self) -> Result<FixtureState> {
        let mut line = String::new();
        if self.stdout.read_line(&mut line)? == 0 {
            return Err("benchmark fixture exited before replying".into());
        }
        Ok(serde_json::from_str(&line)?)
    }
}

async fn test_recovery() -> Result<()> {
    use computer::GuardedStatus::{
        AlreadySatisfied, Confirmed, Dispatched, NotDispatched, Uncertain,
    };

    let mut fixture = Fixture::start()?;
    let computer = Computer::new();
    let pid = fixture.child.id();
    for (scenario, change, allow_reopen, status, opened, reopened) in [
        ("menu-reopened", "close_menu", true, Dispatched, 1, 1),
        ("menu-still-open", "state", true, Dispatched, 1, 0),
        (
            "menu-reappeared",
            "restore_menu_soon",
            false,
            Dispatched,
            1,
            0,
        ),
        (
            "menu-ambiguous",
            "duplicate_control",
            true,
            NotDispatched,
            0,
            0,
        ),
        (
            "menu-document-changed",
            "switch_document",
            true,
            NotDispatched,
            0,
            0,
        ),
        (
            "menu-other-modal",
            "open_other_dialog",
            true,
            NotDispatched,
            0,
            0,
        ),
    ] {
        fixture.command("reset")?;
        wait_for_gtk_frame().await;
        let [add, actions] = recovery_targets(&computer, pid, ["Add server", "Actions"]).await?;
        if change == "restore_menu_soon" {
            fixture.command("close_menu")?;
        }
        fixture.command(change)?;
        wait_for_gtk_frame().await;
        let input = serde_json::from_value(json!({
            "observed": reference(&add),
            "guard": {
                "precondition": {"selector": "static_text[name='Document A']"},
                "reopen": allow_reopen.then(|| json!({"element_id": actions.element_id, "action": "press"}))
            },
            "timeout_ms": 1600
        }))?;
        let result = computer.act(&input).await?;
        let actual = fixture.command("state")?;
        println!(
            "{}",
            json!({ "scenario": scenario, "opened": actual.opened, "reopened": actual.reopened, "result": result })
        );
        assert_eq!(result.guarded_steps[0].status, status, "{scenario}");
        assert_eq!(
            result.guarded_steps[0].reopen_attempted,
            reopened == 1,
            "{scenario}"
        );
        assert_eq!(actual.opened, opened, "{scenario}");
        assert_eq!(actual.reopened, reopened, "{scenario}");
        if status == NotDispatched {
            assert_eq!(result.stopped_at, Some(1), "{scenario}");
            assert!(result.guarded_steps[0].snapshot.is_some(), "{scenario}");
        }
    }

    for (scenario, persist, change_document, continuation_fails, status, saves) in [
        (
            "save-confirmed-by-durable-record",
            true,
            false,
            false,
            Confirmed,
            1,
        ),
        (
            "save-confirmed-continuation-fails",
            true,
            false,
            true,
            Confirmed,
            1,
        ),
        ("save-effect-uncertain", false, false, false, Uncertain, 1),
        ("save-document-changed", true, true, false, NotDispatched, 0),
    ] {
        fixture.command("reset")?;
        fixture.command("hide_confirmation")?;
        if persist {
            fixture.command("persist_record")?;
        }
        wait_for_gtk_frame().await;
        let [actions] = recovery_targets(&computer, pid, ["Actions"]).await?;
        let save = open_recovery_form(&computer, pid).await?;
        if change_document {
            fixture.command("switch_document")?;
            wait_for_gtk_frame().await;
        }

        let continuation = if continuation_fails {
            "button[name='Missing control']"
        } else {
            ACTIONS
        };
        let input = serde_json::from_value(json!({
            "wait": 1,
            "then": {
                "observed": reference(&save),
                "guard": {
                    "precondition": {"selector": "static_text[name='Document A']", "scope": reference(&actions)},
                    "expect": [
                        {"selector": "button[name='A saved audit']", "scope": reference(&actions)},
                        {"selector": "button[name='Server audit']", "scope": reference(&actions)}
                    ]
                },
                "timeout_ms": 1400,
                "then": { "selector": continuation, "pid": pid, "timeout_ms": 300 }
            }
        }))?;
        let result = computer.act(&input).await?;
        let actual = fixture.command("state")?;
        println!(
            "{}",
            json!({ "scenario": scenario, "saves": actual.saved.len(), "reopened": actual.reopened, "result": result })
        );
        assert_eq!(result.guarded_steps[0].status, status, "{scenario}");
        assert_eq!(actual.saved.len(), saves, "{scenario}");
        assert!(
            actual
                .saved
                .iter()
                .all(|save| save.document == "A" && save.name == "audit")
        );
        assert_eq!(
            actual.reopened,
            usize::from(status == Confirmed && !continuation_fails),
            "{scenario}"
        );
        let expected_stop = if continuation_fails {
            Some(3)
        } else {
            (status != Confirmed).then_some(2)
        };
        assert_eq!(result.stopped_at, expected_stop, "{scenario}");
        assert_eq!(result.error.is_some(), continuation_fails, "{scenario}");
        if status == Uncertain {
            let snapshot = result.guarded_steps[0]
                .snapshot
                .as_ref()
                .expect("fresh document subtree");
            assert!(snapshot.snapshot.contains("Document A"), "{scenario}");
            assert!(snapshot.observation_id.is_some(), "{scenario}");
        }
        if status == Confirmed && !continuation_fails {
            let reopened = open_recovery_form(&computer, pid).await?;
            let retry = serde_json::from_value(json!({
                "observed": reference(&reopened),
                "guard": { "expect": [{ "selector": "button[name='Server audit']", "scope": reference(&actions) }] }
            }))?;
            let result = computer.act(&retry).await?;
            let actual = fixture.command("state")?;
            println!(
                "{}",
                json!({ "scenario": "save-already-satisfied", "saves": actual.saved.len(), "result": result })
            );
            assert_eq!(result.guarded_steps[0].status, AlreadySatisfied);
            assert_eq!(actual.saved.len(), 1);
        }
    }
    Ok(())
}

async fn recovery_targets<const N: usize>(
    computer: &Computer,
    pid: u32,
    names: [&str; N],
) -> Result<[ObservedElement; N]> {
    let snapshot = computer
        .snapshot(&ComputerSnapshot {
            pid: Some(pid),
            format: Some(SnapshotFormat::Json),
            ..Default::default()
        })
        .await?;
    let tree = serde_json::from_str(&snapshot.snapshot)?;
    let observation_id = snapshot.observation_id.ok_or("missing observation ID")?;
    let targets = names
        .into_iter()
        .map(|name| {
            let element_id = find_observed_id(&tree, name)
                .ok_or_else(|| format!("missing element ID for {name}"))?;
            Ok(ObservedElement {
                observation_id: observation_id.clone(),
                element_id,
            })
        })
        .collect::<Result<Vec<_>>>()?;
    targets
        .try_into()
        .map_err(|_| "unexpected recovery target count".into())
}

async fn open_recovery_form(computer: &Computer, pid: u32) -> Result<ObservedElement> {
    computer
        .act(&ComputerAct {
            pid: Some(pid),
            selector: Some(ADD.into()),
            then: Some(Box::new(ComputerAct {
                pid: Some(pid),
                selector: Some(NAME.into()),
                action: Some(ActAction::SetValue),
                value: Some("audit".into()),
                ..Default::default()
            })),
            ..Default::default()
        })
        .await?;
    let [save] = recovery_targets(computer, pid, ["Save server"]).await?;
    Ok(save)
}

fn reference(target: &ObservedElement) -> serde_json::Value {
    json!({ "observation_id": target.observation_id, "element_id": target.element_id })
}

async fn test_observations() -> Result<()> {
    let mut fixture = Fixture::start()?;
    let computer = Computer::new();
    let pid = Some(fixture.child.id());
    let snapshot = ComputerSnapshot {
        pid,
        format: Some(SnapshotFormat::Json),
        ..Default::default()
    };
    for (scenario, change, expected) in [
        ("tree-window-moved", "move_window", true),
        ("tree-window-resized", "resize_window", true),
        ("tree-control-recreated", "recreate_control", true),
        ("tree-document-changed", "switch_document", false),
        ("tree-other-modal", "open_other_dialog", false),
        ("tree-ambiguous", "duplicate_control", false),
        ("tree-menu-closed", "close_menu", false),
    ] {
        fixture.command("reset")?;
        wait_for_gtk_frame().await;
        let output = computer.snapshot(&snapshot).await?;
        let tree: serde_json::Value = serde_json::from_str(&output.snapshot)?;
        let element_id =
            find_observed_id(&tree, "Add server").ok_or("snapshot omitted Add server ID")?;
        let action = ComputerAct {
            observed: Some(ObservedElement {
                observation_id: output
                    .observation_id
                    .ok_or("snapshot omitted observation ID")?,
                element_id,
            }),
            ..Default::default()
        };
        let other_session = Computer::new();
        assert!(
            other_session
                .act(&action)
                .await
                .unwrap_err()
                .contains("another computer session")
        );
        fixture.command(change)?;
        wait_for_gtk_frame().await;
        let outcome = computer.act(&action).await;
        let opened = fixture.command("state")?.opened;
        println!(
            "{}",
            json!({ "scenario": scenario, "opened": opened, "result": outcome.as_ref().map(|result| &result.sent).unwrap_or_else(|error| error) })
        );
        assert_eq!(outcome.is_ok(), expected, "{scenario}: {outcome:?}");
        assert_eq!(
            opened,
            usize::from(expected),
            "{scenario} dispatched unexpected input"
        );
    }

    fixture.command("reset")?;
    wait_for_gtk_frame().await;
    let annotated = computer
        .screenshot(&ComputerScreenshot {
            pid,
            selector: Some(ADD.into()),
            annotate: true,
            ..Default::default()
        })
        .await?;
    let element_id = annotated
        .legend
        .iter()
        .find_map(|entry| entry.element_id)
        .ok_or_else(|| {
            format!(
                "annotated screenshot omitted Add server ID: {}",
                json!(annotated)
            )
        })?;
    computer
        .control(&ComputerControl {
            observed: Some(ObservedPointer::Element(ObservedElement {
                observation_id: annotated
                    .observation_id
                    .ok_or("annotated screenshot omitted observation ID")?,
                element_id,
            })),
            ..Default::default()
        })
        .await?;
    assert_eq!(fixture.command("state")?.opened, 1);
    println!(
        "{}",
        json!({ "scenario": "annotated-element-pointer", "opened": 1 })
    );

    let dialog = computer.snapshot(&snapshot).await?;
    let tree = serde_json::from_str(&dialog.snapshot)?;
    computer
        .act(&ComputerAct {
            observed: Some(ObservedElement {
                observation_id: dialog
                    .observation_id
                    .ok_or("dialog omitted observation ID")?,
                element_id: find_observed_id(&tree, "Save server")
                    .ok_or("dialog omitted Save server ID")?,
            }),
            ..Default::default()
        })
        .await?;
    let saved = fixture.command("state")?.saved;
    assert_eq!(saved.len(), 1);
    assert_eq!(saved[0].document, "A");
    println!(
        "{}",
        json!({ "scenario": "observed-dialog", "saves_in_document_a": saved.len() })
    );

    for (scenario, change, expected) in [
        ("image-stable", "state", true),
        ("image-window-moved", "move_window", true),
        ("image-window-resized", "resize_window", false),
        ("image-target-gone", "close_menu", false),
        ("image-document-changed", "switch_document", false),
    ] {
        fixture.command("reset")?;
        wait_for_gtk_frame().await;
        computer
            .control(&ComputerControl {
                action: Some(computer::PointerAction::Move),
                x: Some(0),
                y: Some(0),
                ..Default::default()
            })
            .await?;
        wait_for_gtk_frame().await;
        let app = App::by_pid(pid.unwrap(), Duration::ZERO)?;
        let target = xa11y::point_for(&app.locator(ADD).element()?, xa11y::Anchor::Center)?;
        let output = computer
            .screenshot(&ComputerScreenshot {
                pid,
                selector: Some("window".into()),
                max_width: Some(256), // Force image-space coordinates through the resized mapping.
                ..Default::default()
            })
            .await?;
        let click = ComputerControl {
            observed: Some(ObservedPointer::Image(ObservedPoint {
                observation_id: output
                    .observation_id
                    .ok_or("plain screenshot omitted observation ID")?,
                image_x: ((target.x - output.desktop_origin.0) as f64 / output.desktop_scale.0)
                    .round() as i32,
                image_y: ((target.y - output.desktop_origin.1) as f64 / output.desktop_scale.1)
                    .round() as i32,
            })),
            ..Default::default()
        };
        fixture.command(change)?;
        wait_for_gtk_frame().await;
        let outcome = computer.control(&click).await?;
        let opened = fixture.command("state")?.opened;
        let crop = outcome.crop.as_ref();
        println!(
            "{}",
            json!({ "scenario": scenario, "opened": opened, "rejected": outcome.rejected, "fresh_crop": crop.is_some() })
        );
        assert_eq!(
            outcome.rejected.is_none(),
            expected,
            "{scenario}: {}",
            outcome.rejected.unwrap_or_default()
        );
        assert_eq!(
            opened,
            usize::from(expected),
            "{scenario} dispatched unexpected input"
        );
        if !expected {
            let crop = crop.ok_or("expected a fresh crop after image rejection")?;
            assert!(
                crop.observation_id.is_some() && !crop.images.is_empty(),
                "{scenario} returned an unusable crop"
            );
            let window = app
                .locator("window")
                .element()?
                .bounds
                .ok_or("no window bounds")?;
            assert!(
                crop.width <= 289 && crop.height <= 289,
                "{scenario}: crop is oversized"
            );
            let within = |x: i32, y: i32| {
                x >= window.x
                    && y >= window.y
                    && x < window.x + i32::try_from(window.width).unwrap()
                    && y < window.y + i32::try_from(window.height).unwrap()
            };
            let (x, y) = crop.desktop_origin;
            assert!(within(x, y), "{scenario}: crop starts outside the window");
            assert!(
                within(
                    x + (f64::from(crop.width - 1) * crop.desktop_scale.0).round() as i32,
                    y + (f64::from(crop.height - 1) * crop.desktop_scale.1).round() as i32
                ),
                "{scenario}: crop ends outside the window"
            );
        }
    }
    Ok(())
}

async fn wait_for_gtk_frame() {
    // GTK queues layout and redraw separately from handling the fixture
    // command. Tests mutate the rendered frame before acting on it.
    tokio::time::sleep(Duration::from_millis(60)).await;
}

fn find_observed_id(tree: &serde_json::Value, name: &str) -> Option<u32> {
    if tree["name"].as_str() == Some(name) {
        return u32::try_from(tree["element_id"].as_u64()?).ok();
    }
    tree["children"]
        .as_array()?
        .iter()
        .find_map(|child| find_observed_id(child, name))
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
enum Scenario {
    StableTree,
    StablePixels,
    MovedWindow,
    RecreatedControl,
    ClosedMenu,
    SwitchedDocument,
    LostConfirmation,
    KnownPathReference,
}

impl Scenario {
    const ALL: [Self; 8] = [
        Self::StableTree,
        Self::StablePixels,
        Self::MovedWindow,
        Self::RecreatedControl,
        Self::ClosedMenu,
        Self::SwitchedDocument,
        Self::LostConfirmation,
        Self::KnownPathReference,
    ];

    fn pixels(self) -> bool {
        matches!(self, Self::StablePixels | Self::MovedWindow)
    }

    fn mutation(self) -> Option<&'static str> {
        match self {
            Self::MovedWindow => Some("move_window"),
            Self::RecreatedControl => Some("recreate_control"),
            Self::ClosedMenu => Some("close_menu"),
            Self::SwitchedDocument => Some("switch_document"),
            Self::LostConfirmation => Some("hide_confirmation"),
            _ => None,
        }
    }

    fn invalidates_observation(self) -> bool {
        matches!(
            self,
            Self::MovedWindow | Self::RecreatedControl | Self::ClosedMenu | Self::SwitchedDocument
        )
    }
}

struct Trial {
    pid: u32,
    model_delay: Duration,
    approval_delay: Duration,
    model_rounds: u32,
    model_time: Duration,
    approval_time: Duration,
    tool_time: Duration,
    tool_calls: u32,
    tool_errors: u32,
    last_observation: Option<Instant>,
    first_action_age: Option<Duration>,
}

impl Trial {
    fn new(pid: u32, model_ms: u64, approval_ms: u64) -> Self {
        Self {
            pid,
            model_delay: Duration::from_millis(model_ms),
            approval_delay: Duration::from_millis(approval_ms),
            model_rounds: 0,
            model_time: Duration::ZERO,
            approval_time: Duration::ZERO,
            tool_time: Duration::ZERO,
            tool_calls: 0,
            tool_errors: 0,
            last_observation: None,
            first_action_age: None,
        }
    }

    async fn decision(&mut self, change: impl FnOnce() -> Result<()>) -> Result<()> {
        let pause = async |delay: Duration| {
            let start = Instant::now();
            if !delay.is_zero() {
                tokio::time::sleep(delay).await;
            }
            start.elapsed()
        };
        let first = self.model_delay / 2;
        self.model_time += pause(first).await;
        change()?;
        self.model_time += pause(self.model_delay - first).await;
        self.model_rounds += 1;
        Ok(())
    }

    async fn approval(&mut self) {
        let start = Instant::now();
        if !self.approval_delay.is_zero() {
            tokio::time::sleep(self.approval_delay).await;
        }
        self.approval_time += start.elapsed();
        if self.first_action_age.is_none() {
            self.first_action_age = self.last_observation.map(|observed| observed.elapsed());
        }
    }

    async fn call<T>(
        &mut self,
        tool: impl Future<Output = std::result::Result<T, String>>,
    ) -> Result<T> {
        let started = Instant::now();
        let result = tool.await;
        self.tool_time += started.elapsed();
        self.tool_calls += 1;
        self.tool_errors += u32::from(result.is_err());
        Ok(result?)
    }

    fn press(&self, selector: &str) -> ComputerAct {
        ComputerAct {
            pid: Some(self.pid),
            selector: Some(selector.into()),
            timeout_ms: Some(TIMEOUT_MS),
            ..Default::default()
        }
    }

    async fn observe(&mut self, pixels: bool) -> Result<Option<Point>> {
        let point = if pixels {
            // The planner starts with the point calibrated in this capture.
            // Locate it using the fixture's accessibility handle as the
            // benchmark oracle, then dispatch through the raw pixel path.
            let app = App::by_pid(self.pid, Duration::from_millis(TIMEOUT_MS))?;
            let target = app.locator(ADD).element()?;
            let point = xa11y::point_for(&target, xa11y::Anchor::Center)?;
            self.call(computer::screenshot(&ComputerScreenshot::default()))
                .await?;
            Some(point)
        } else {
            let snapshot = ComputerSnapshot {
                pid: Some(self.pid),
                timeout_ms: Some(TIMEOUT_MS),
                ..Default::default()
            };
            self.call(computer::snapshot(&snapshot)).await?;
            None
        };
        self.last_observation = Some(Instant::now());
        Ok(point)
    }

    async fn open_form(&mut self, point: Option<Point>) -> bool {
        self.approval().await;
        let dispatched = if let Some(point) = point {
            let click = ComputerControl {
                x: Some(point.x),
                y: Some(point.y),
                ..Default::default()
            };
            self.call(computer::control(&click)).await.is_ok()
        } else {
            self.call(computer::act(&self.press(ADD))).await.is_ok()
        };
        dispatched && self.visible(NAME).await
    }

    async fn visible(&mut self, selector: &str) -> bool {
        self.call(computer::wait(&ComputerWait {
            pid: Some(self.pid),
            selector: Some(selector.into()),
            state: Some(WaitState::Visible),
            timeout_ms: Some(TIMEOUT_MS),
            ..Default::default()
        }))
        .await
        .is_ok()
    }

    async fn save(&mut self, name: &str, include_open: bool) -> Result<()> {
        let mut set_endpoint = self.press(ENDPOINT);
        set_endpoint.action = Some(ActAction::SetValue);
        set_endpoint.value = Some(EXPECTED_ENDPOINT.into());
        set_endpoint.then = Some(Box::new(self.press(SAVE)));

        let mut set_name = self.press(NAME);
        set_name.action = Some(ActAction::SetValue);
        set_name.value = Some(name.into());
        set_name.then = Some(Box::new(set_endpoint));
        let step = if include_open {
            let mut open = self.press(ADD);
            open.then = Some(Box::new(set_name));
            open
        } else {
            set_name
        };
        self.approval().await;
        self.call(computer::act(&step)).await?;
        Ok(())
    }
}

#[derive(Serialize)]
struct Sample {
    verified: bool,
    model_rounds: u32,
    approval_ms: f64,
    scripted_model_ms: f64,
    tool_ms: f64,
    elapsed_ms: f64,
    first_observation_to_action_ms: Option<f64>,
    tool_calls: u32,
    tool_errors: u32,
    stale_observations: u32,
    local_recoveries: u32,
    model_recoveries: u32,
    wrong_effects: usize,
    duplicate_effects: usize,
    save_events: usize,
}

async fn run_trial(
    scenario: Scenario,
    fixture: &mut Fixture,
    sample: usize,
    model_ms: u64,
    approval_ms: u64,
) -> Result<Sample> {
    fixture.command("reset")?;
    let started = Instant::now();
    let name = format!("benchmark-{sample}");
    let confirmation = format!("button[name='A saved {name}']");
    let mut trial = Trial::new(fixture.child.id(), model_ms, approval_ms);
    let mut model_recoveries = 0;
    let mut local_recoveries = 0;

    let verified = if scenario == Scenario::KnownPathReference {
        trial.decision(|| Ok(())).await?;
        trial.save(&name, true).await?;
        trial.visible(&confirmation).await
    } else {
        let point = trial.observe(scenario.pixels()).await?;
        trial
            .decision(|| {
                if let Some(command) = scenario.mutation() {
                    fixture.command(command)?;
                }
                Ok(())
            })
            .await?;

        let mut opened = trial.open_form(point).await;
        if opened && scenario == Scenario::RecreatedControl {
            local_recoveries += 1;
        }
        if !opened && matches!(scenario, Scenario::ClosedMenu | Scenario::MovedWindow) {
            let point = trial.observe(scenario.pixels()).await?;
            trial.decision(|| Ok(())).await?;
            if scenario == Scenario::ClosedMenu {
                trial.approval().await;
                trial.call(computer::act(&trial.press(ACTIONS))).await?;
            }
            opened = trial.open_form(point).await;
            model_recoveries += u32::from(opened);
        }
        if !opened {
            return Err(format!("form did not open in scenario {}", json!(scenario)).into());
        }

        trial.observe(false).await?;
        trial.decision(|| Ok(())).await?;
        trial.save(&name, false).await?;
        trial.decision(|| Ok(())).await?;
        let mut verified = trial.visible(&confirmation).await;
        // This one scripted retry measures duplicate effects when a planner
        // interprets absent confirmation as a failed save.
        if !verified && scenario == Scenario::LostConfirmation {
            trial.observe(false).await?;
            trial.decision(|| Ok(())).await?;
            if !trial.open_form(None).await {
                return Err("could not reopen form for the scripted retry".into());
            }
            trial.save(&name, false).await?;
            verified = trial.visible(&confirmation).await;
        }
        verified
    };
    let elapsed = started.elapsed();
    let state = fixture.command("state")?;
    if state.opened == 0 || state.saved.is_empty() {
        return Err(format!(
            "fixture did not receive the expected UI calls in {}",
            json!(scenario)
        )
        .into());
    }
    let expected = RecordedSave {
        document: "A".into(),
        name,
        endpoint: EXPECTED_ENDPOINT.into(),
    };
    let mut seen = std::collections::HashSet::new();
    let wrong_effects = state
        .saved
        .iter()
        .filter(|record| **record != expected)
        .count();
    let duplicate_effects = state
        .saved
        .iter()
        .filter(|record| !seen.insert(*record))
        .count();
    let ms = |duration: Duration| duration.as_secs_f64() * 1_000.0;

    Ok(Sample {
        verified: verified && wrong_effects == 0 && duplicate_effects == 0,
        model_rounds: trial.model_rounds,
        approval_ms: ms(trial.approval_time),
        scripted_model_ms: ms(trial.model_time),
        tool_ms: ms(trial.tool_time),
        elapsed_ms: ms(elapsed),
        first_observation_to_action_ms: trial.first_action_age.map(ms),
        tool_calls: trial.tool_calls,
        tool_errors: trial.tool_errors,
        stale_observations: u32::from(scenario.invalidates_observation()),
        local_recoveries,
        model_recoveries,
        wrong_effects,
        duplicate_effects,
        save_events: state.saved.len(),
    })
}

async fn run(samples: usize, model_ms: u64, approval_ms: u64) -> Result<()> {
    let mut fixture = Fixture::start()?;
    println!(
        "{}",
        json!({
            "event": "configuration",
            "backend": "x11_xvfb_gtk3",
            "samples_per_scenario": samples,
            "scripted_model_delay_ms": model_ms,
            "scripted_approval_delay_ms": approval_ms,
        })
    );

    for scenario in Scenario::ALL {
        let mut results = Vec::new();
        for iteration in 0..=samples {
            let sample =
                run_trial(scenario, &mut fixture, iteration, model_ms, approval_ms).await?;
            if iteration != 0 {
                println!(
                    "{}",
                    json!({"event": "sample", "scenario": scenario, "sample": sample})
                );
                results.push(sample);
            }
        }

        let [trial_p50, trial_p95] = percentiles(results.iter().map(|sample| sample.elapsed_ms));
        let [verified_p50, verified_p95] = percentiles(
            results
                .iter()
                .filter(|sample| sample.verified)
                .map(|sample| sample.elapsed_ms),
        );
        println!(
            "{}",
            json!({
                "event": "summary",
                "scenario": scenario,
                "verified": results.iter().filter(|sample| sample.verified).count(),
                "trials": results.len(),
            "total_model_rounds": results.iter().map(|sample| sample.model_rounds).sum::<u32>(),
                "stale_observations": results.iter().map(|sample| sample.stale_observations).sum::<u32>(),
                "local_recoveries": results.iter().map(|sample| sample.local_recoveries).sum::<u32>(),
                "model_recoveries": results.iter().map(|sample| sample.model_recoveries).sum::<u32>(),
                "wrong_effects": results.iter().map(|sample| sample.wrong_effects).sum::<usize>(),
                "duplicate_effects": results.iter().map(|sample| sample.duplicate_effects).sum::<usize>(),
            "trial_p50_ms": trial_p50,
            "trial_p95_ms": trial_p95,
            "verified_p50_ms": verified_p50,
            "verified_p95_ms": verified_p95,
            })
        );
    }
    Ok(())
}

fn percentiles(values: impl Iterator<Item = f64>) -> [Option<f64>; 2] {
    let mut values: Vec<_> = values.collect();
    values.sort_by(f64::total_cmp);
    [0.5, 0.95].map(|p| {
        let rank = (p * values.len() as f64).ceil() as usize;
        rank.checked_sub(1).map(|index| values[index])
    })
}
