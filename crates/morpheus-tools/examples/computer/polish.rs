use super::*;

pub(super) async fn run() -> Result<()> {
    let mut fixture = Fixture::start()?;
    let pid = fixture.child.id();
    let computer = Computer::new();
    let app = App::by_pid(pid, Duration::ZERO)?;
    let reply = computer
        .snapshot(&ComputerSnapshot {
            name: Some(app.name.to_uppercase()),
            ..Default::default()
        })
        .await?;
    assert_eq!(reply.app, app.name);
    let moved = computer
        .control(&ComputerControl {
            app: Some(app.name.to_uppercase()),
            selector: Some(ACTIONS.into()),
            action: Some(computer::PointerAction::Move),
            ..Default::default()
        })
        .await?;
    assert!(moved.sent.contains(&app.name), "{}", moved.sent);
    let error = computer
        .screenshot(&ComputerScreenshot {
            app: Some("app-that-is-not-running".into()),
            selector: Some("window".into()),
            timeout_ms: Some(0),
            ..Default::default()
        })
        .await
        .unwrap_err();
    assert!(
        error.contains("`app`") && !error.contains("`name`"),
        "{error}"
    );
    println!(
        "{}",
        json!({"scenario":"normalized-app-selection","app":reply.app})
    );

    let layout = computer
        .screenshot(&ComputerScreenshot {
            pid: Some(pid),
            annotate: true,
            window: Some("window[name='Computer benchmark']".into()),
            selector: Some(ADD.into()),
            ..Default::default()
        })
        .await?;
    let bounds = app
        .locator("window")
        .element()?
        .bounds
        .ok_or("no window bounds")?;
    assert_eq!(layout.desktop_origin, (bounds.x, bounds.y));
    assert_eq!((layout.width, layout.height), (bounds.width, bounds.height));
    assert!(layout.observation_id.is_some() && !layout.images.is_empty());
    assert!(layout.legend.iter().any(|entry| entry.element_id.is_some()));
    println!(
        "{}",
        json!({"scenario":"annotated-window-capture","width":layout.width,"height":layout.height})
    );

    #[cfg(target_os = "linux")]
    {
        keyboard_layout(&computer, &mut fixture).await?;
        drag_interruptions(&mut fixture).await?;
    }
    Ok(())
}

#[cfg(target_os = "linux")]
async fn keyboard_layout(computer: &Computer, fixture: &mut Fixture) -> Result<()> {
    let set_layout = |layout| -> Result<()> {
        if Command::new("setxkbmap")
            .args(["-layout", layout])
            .status()?
            .success()
        {
            Ok(())
        } else {
            Err(format!("could not set layout {layout}").into())
        }
    };
    set_layout("us")?;
    let pid = fixture.child.id();
    let _ = open_recovery_form(computer, pid).await?;
    let [anchor] = recovery_targets(computer, pid, ["Server name"]).await?;
    let app = App::by_pid(pid, Duration::ZERO)?;
    let text_action = |text| {
        serde_json::from_value(json!({
            "observed":reference(&anchor), "steps":[
                {"kind":"act","action":"set_value","value":"base","selector":NAME},
                {"kind":"act","action":"focus","selector":NAME},
                {"kind":"wait","state":"focused","selector":NAME},
                {"kind":"text","selector":NAME,"text":text}
            ]
        }))
    };
    let invalid = computer.sequence(&text_action("ab🙂")?).await?;
    assert_eq!(invalid.stopped_at, Some(4), "{invalid:?}");
    assert_eq!(
        invalid.steps[3].status,
        computer::GuardedStatus::NotDispatched
    );
    assert_eq!(app.locator(NAME).element()?.value.as_deref(), Some("base"));
    let before = computer.sequence(&text_action("été")?).await?;
    assert_eq!(before.stopped_at, Some(4), "{before:?}");
    assert_eq!(app.locator(NAME).element()?.value.as_deref(), Some("base"));
    set_layout("fr")?;
    let accented = computer.sequence(&text_action("été")?).await?;
    assert_eq!(accented.stopped_at, None, "{accented:?}");
    let element = app.locator(NAME).element()?;
    let value = element.value.as_deref().unwrap_or_default();
    assert!(
        value.len() > "base".len() && value.contains("été"),
        "{value}"
    );
    set_layout("us")?;
    println!(
        "{}",
        json!({"scenario":"keyboard-preflight-and-live-layout","rejected_without_partial_edit":true,"accented_text_verified":true})
    );
    Ok(())
}

#[cfg(target_os = "linux")]
async fn drag_interruptions(fixture: &mut Fixture) -> Result<()> {
    use std::sync::Arc;
    use x11rb::{connection::Connection, protocol::xproto::ConnectionExt};
    fixture.command("reset")?;
    let (conn, screen) = x11rb::connect(None)?;
    let root = conn.setup().roots[screen].root;
    let computer = Arc::new(Computer::new());
    let input = ComputerControl {
        action: Some(computer::PointerAction::Drag),
        x: Some(20),
        y: Some(380),
        x2: Some(560),
        y2: Some(380),
        duration_ms: Some(800),
        held: Some(vec!["shift".into()]),
        ..Default::default()
    };
    let mut worker = computer.clone();
    let replay = input.clone();
    let drag = tokio::spawn(async move { worker.control(&replay).await });
    sequences::wait_for_input((true, true)).await?;
    let start = Instant::now();
    let intermediate = loop {
        let pointer = conn.query_pointer(root)?.reply()?;
        if pointer.root_x > 20 && pointer.root_x < 560 {
            break pointer.root_x;
        }
        if start.elapsed() > Duration::from_millis(700) {
            return Err("drag skipped the intermediate pointer positions".into());
        }
        tokio::time::sleep(Duration::from_millis(8)).await;
    };
    conn.warp_pointer(x11rb::NONE, root, 0, 0, 0, 0, 850, 500)?
        .check()?;
    let error = drag.await?.unwrap_err();
    assert!(error.contains("outside the drag path"), "{error}");
    sequences::wait_for_input((false, false)).await?;

    worker = computer.clone();
    let cancelled = tokio::spawn(async move { worker.control(&input).await });
    sequences::wait_for_input((true, true)).await?;
    cancelled.abort();
    assert!(cancelled.await.unwrap_err().is_cancelled());
    sequences::wait_for_input((false, false)).await?;
    assert_eq!(fixture.command("state")?.saved.len(), 0);
    println!(
        "{}",
        json!({"scenario":"drag-smooth-and-interruptible","intermediate_x":intermediate,"released_on_pointer_move":true,"released_on_cancellation":true})
    );
    Ok(())
}
