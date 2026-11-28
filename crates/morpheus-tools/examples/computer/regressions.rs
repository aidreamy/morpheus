use std::{sync::Arc, time::Duration};

use super::*;
use computer::{ActGuard, GuardedStatus, UiCondition};

pub(super) async fn run() -> Result<()> {
    let mut fixture = Fixture::start()?;
    let computer = Arc::new(Computer::new());
    let pid = fixture.child.id();
    let mut failed = Vec::new();
    macro_rules! case {
        ($name:literal, $passed:expr, $actual:expr) => {{
            let passed = $passed;
            println!("{}", json!({"scenario": $name, "passed": passed, "actual": $actual}));
            if !passed {
                failed.push($name);
            }
        }};
    }

    reset(&mut fixture).await?;
    fixture.command("duplicate_control")?;
    let observed = observe(&computer, pid, "Add server", Some(ADD)).await?;
    fixture.command("drop_first_control")?;
    wait_for_gtk_frame().await;
    let result = computer.act(&press(observed)).await;
    let opened = fixture.command("state")?.opened;
    case!(
        "partial-observation-rejects-surviving-duplicate",
        result.is_err() && opened == 0,
        opened
    );

    reset(&mut fixture).await?;
    let observed = observe(&computer, pid, "Add server", Some(ADD)).await?;
    let result = computer.act(&press(observed)).await;
    let opened = fixture.command("state")?.opened;
    case!(
        "partial-observation-keeps-original-element",
        result.is_ok() && opened == 1,
        opened
    );

    reset(&mut fixture).await?;
    let observed = observe(&computer, pid, "Add server", None).await?;
    fixture.command("show_cover")?;
    wait_for_gtk_frame().await;
    let result = computer
        .control(&ComputerControl {
            observed: Some(ObservedPointer::Element(observed)),
            ..Default::default()
        })
        .await;
    let state = fixture.command("state")?;
    case!(
        "covered-element-rejects-pointer-input",
        result.is_err() && state.cover_clicked == 0 && state.opened == 0,
        state.cover_clicked
    );

    reset(&mut fixture).await?;
    let [x, y] = fixture
        .command("state")?
        .add_center
        .ok_or("no native Add position")?;
    let scale = xa11y::screenshot_region(xa11y::Rect {
        x,
        y,
        width: 1,
        height: 1,
    })?
    .scale;
    let observed = observe(&computer, pid, "Add server", None).await?;
    let result = computer
        .control(&ComputerControl {
            observed: Some(ObservedPointer::Element(observed)),
            ..Default::default()
        })
        .await;
    let opened = fixture.command("state")?.opened;
    case!(
        "element-pointer-requires-reliable-geometry",
        if scale == 1.0 {
            result.is_ok() && opened == 1
        } else {
            result.is_err() && opened == 0
        },
        json!({ "scale": scale, "opened": opened, "result": format!("{result:?}") })
    );

    reset(&mut fixture).await?;
    let [x, y] = fixture
        .command("state")?
        .add_center
        .ok_or("no native Add position")?;
    let image = computer
        .screenshot(&ComputerScreenshot {
            region: Some(vec![x - 32, y - 24, 64, 48]),
            ..Default::default()
        })
        .await?;
    let result = computer
        .control(&ComputerControl {
            observed: Some(ObservedPointer::Image(ObservedPoint {
                observation_id: image.observation_id.ok_or("missing image observation ID")?,
                image_x: image.width as i32 / 2,
                image_y: image.height as i32 / 2,
            })),
            ..Default::default()
        })
        .await;
    let opened = fixture.command("state")?.opened;
    case!(
        "verified-image-point-works-at-desktop-scale",
        result
            .as_ref()
            .is_ok_and(|output| output.rejected.is_none())
            && opened == 1,
        json!({ "scale": scale, "opened": opened, "result": format!("{result:?}") })
    );

    reset(&mut fixture).await?;
    let observed = observe(&computer, pid, "Add server", None).await?;
    fixture.command("close_menu")?;
    let worker = computer.clone();
    let task = tokio::spawn(async move {
        worker
            .act(&ComputerAct {
                guard: Some(guard(Vec::new())),
                timeout_ms: Some(2000),
                ..press(observed)
            })
            .await
    });
    tokio::time::sleep(Duration::from_millis(130)).await;
    task.abort();
    let canceled = task.await.is_err_and(|error| error.is_cancelled());
    fixture.command("recreate_control")?;
    tokio::time::sleep(Duration::from_millis(350)).await;
    let opened = fixture.command("state")?.opened;
    case!(
        "canceled-guard-never-presses-reappearing-target",
        canceled && opened == 0,
        opened
    );

    reset(&mut fixture).await?;
    fixture.command("close_menu")?;
    let worker = computer.clone();
    let task = tokio::spawn(async move {
        worker
            .act(&ComputerAct {
                pid: Some(pid),
                selector: Some(ADD.into()),
                timeout_ms: Some(2000),
                ..Default::default()
            })
            .await
    });
    tokio::time::sleep(Duration::from_millis(130)).await;
    task.abort();
    let canceled = task.await.is_err_and(|error| error.is_cancelled());
    fixture.command("recreate_control")?;
    tokio::time::sleep(Duration::from_millis(350)).await;
    let opened = fixture.command("state")?.opened;
    case!(
        "canceled-selector-never-presses-reappearing-target",
        canceled && opened == 0,
        opened
    );

    reset(&mut fixture).await?;
    let _ = open_recovery_form(&computer, pid).await?;
    let name = observe(&computer, pid, "Server name", None).await?;
    computer
        .act(&ComputerAct {
            action: Some(ActAction::Focus),
            ..press(name)
        })
        .await?;
    let endpoint = observe(&computer, pid, "Endpoint", None).await?;
    let text = Box::new(ComputerAct {
        text: Some("review-probe".into()),
        ..Default::default()
    });
    let input = ComputerAct {
        action: Some(ActAction::Focus),
        guard: Some(guard(vec![condition(ENDPOINT, None, WaitState::Visible)])),
        then: Some(text.clone()),
        ..press(endpoint.clone())
    };
    let result = computer.act(&input).await?;
    let snapshot = computer
        .snapshot(&ComputerSnapshot {
            pid: Some(pid),
            ..Default::default()
        })
        .await?;
    case!(
        "skipped-focus-blocks-global-typing",
        result.stopped_at == Some(2) && !snapshot.snapshot.contains("review-probe"),
        result
    );
    let result = computer
        .act(&ComputerAct {
            guard: Some(guard(vec![condition(ENDPOINT, None, WaitState::Focused)])),
            then: Some(text),
            ..input
        })
        .await?;
    let value = App::by_pid(pid, Duration::ZERO)?
        .locator(ENDPOINT)
        .element()?
        .value
        .clone();
    case!(
        "verified-focus-allows-typing",
        result.stopped_at.is_none() && value.as_deref() == Some("review-probe"),
        result
    );

    reset(&mut fixture).await?;
    let save = open_recovery_form(&computer, pid).await?;
    let result = computer
        .act(&ComputerAct {
            guard: Some(guard(vec![condition(
                "dialog[name='Add server']",
                None,
                WaitState::Detached,
            )])),
            ..press(save)
        })
        .await?;
    let saved = fixture.command("state")?.saved.len();
    case!(
        "detached-condition-can-see-dialog-root",
        result.guarded_steps[0].status == GuardedStatus::Confirmed && saved == 1,
        result
    );

    reset(&mut fixture).await?;
    fixture.command("hide_confirmation")?;
    fixture.command("persist_record")?;
    let main = observe(&computer, pid, "Actions", None).await?;
    let save = open_recovery_form(&computer, pid).await?;
    let durable = condition(
        "button[name='Server audit']",
        Some(main),
        WaitState::Visible,
    );
    let mut input = ComputerAct {
        guard: Some(guard(vec![
            durable.clone(),
            condition(
                "static_text[name='Saved successfully']",
                None,
                WaitState::Visible,
            ),
        ])),
        ..press(save)
    };
    let result = computer.act(&input).await?;
    let saved = fixture.command("state")?.saved.len();
    case!(
        "closing-transient-scope-allows-durable-confirmation",
        result.guarded_steps[0].status == GuardedStatus::Confirmed && saved == 1,
        result
    );
    tokio::time::sleep(Duration::from_millis(250)).await;
    input.guard.as_mut().unwrap().expect = vec![durable];
    let result = computer.act(&input).await?;
    let saved = fixture.command("state")?.saved.len();
    case!(
        "closed-save-dialog-can-reconcile-existing-record",
        result.guarded_steps[0].status == GuardedStatus::AlreadySatisfied && saved == 1,
        result
    );

    reset(&mut fixture).await?;
    fixture.command("enable_status")?;
    let main = observe(&computer, pid, "Actions", None).await?;
    let save = open_recovery_form(&computer, pid).await?;
    let result = computer
        .act(&ComputerAct {
            guard: Some(guard(vec![condition(
                "static_text[name='Saved']",
                Some(main),
                WaitState::Visible,
            )])),
            ..press(save)
        })
        .await?;
    let saved = fixture.command("state")?.saved.len();
    case!(
        "expected-label-change-can-confirm-the-effect",
        result.guarded_steps[0].status == GuardedStatus::Confirmed && saved == 1,
        result
    );

    reset(&mut fixture).await?;
    fixture.command("enable_status")?;
    fixture.command("switch_document_on_save")?;
    let main = observe(&computer, pid, "Actions", None).await?;
    let save = open_recovery_form(&computer, pid).await?;
    let result = computer
        .act(&ComputerAct {
            guard: Some(guard(vec![condition(
                "static_text[name='Saved']",
                Some(main),
                WaitState::Visible,
            )])),
            then: Some(Box::new(ComputerAct {
                pid: Some(pid),
                selector: Some(ACTIONS.into()),
                ..Default::default()
            })),
            ..press(save)
        })
        .await?;
    let state = fixture.command("state")?;
    case!(
        "expected-label-change-does-not-hide-document-drift",
        result.guarded_steps[0].status == GuardedStatus::Uncertain
            && result.stopped_at == Some(1)
            && state.saved.len() == 1
            && state.reopened == 0,
        result
    );

    if failed.is_empty() {
        Ok(())
    } else {
        Err(format!("regressions failed: {}", failed.join(", ")).into())
    }
}

async fn reset(fixture: &mut Fixture) -> Result<()> {
    fixture.command("reset")?;
    wait_for_gtk_frame().await;
    Ok(())
}

async fn observe(
    computer: &Computer,
    pid: u32,
    name: &str,
    selector: Option<&str>,
) -> Result<ObservedElement> {
    let output = computer
        .snapshot(&ComputerSnapshot {
            pid: Some(pid),
            format: Some(SnapshotFormat::Json),
            selector: selector.map(str::to_string),
            ..Default::default()
        })
        .await?;
    let tree = serde_json::from_str(&output.snapshot)?;
    Ok(ObservedElement {
        observation_id: output.observation_id.ok_or("missing observation ID")?,
        element_id: find_observed_id(&tree, name)
            .ok_or_else(|| format!("missing ID for {name}"))?,
    })
}

fn press(observed: ObservedElement) -> ComputerAct {
    ComputerAct {
        observed: Some(observed),
        ..Default::default()
    }
}

fn condition(selector: &str, scope: Option<ObservedElement>, state: WaitState) -> UiCondition {
    UiCondition {
        selector: selector.into(),
        scope,
        state: Some(state),
        value: None,
    }
}

fn guard(expect: Vec<UiCondition>) -> ActGuard {
    ActGuard {
        precondition: None,
        expect,
        reopen: None,
    }
}
