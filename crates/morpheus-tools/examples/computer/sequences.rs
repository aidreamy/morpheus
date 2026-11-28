use std::sync::Arc;

use super::*;
use computer::{ComputerSequence, GuardedStatus};

pub(super) async fn run() -> Result<()> {
    let mut fixture = Fixture::start()?;
    let computer = Arc::new(Computer::new());
    let pid = fixture.child.id();
    for (scenario, mutation, stopped_at, saves) in [
        ("mixed-form-in-one-call", "state", None, 1),
        ("mixed-form-reopens-menu", "close_menu", None, 1),
        (
            "unexpected-existing-dialog",
            "open_other_dialog",
            Some(2),
            0,
        ),
        (
            "changed-document-stops-modal-transition",
            "switch_document_on_open",
            Some(3),
            0,
        ),
        ("verified-save-survives-later-timeout", "state", Some(12), 1),
    ] {
        fixture.command("reset")?;
        wait_for_gtk_frame().await;
        let [anchor] = recovery_targets(&computer, pid, ["Actions"]).await?;
        fixture.command(mutation)?;
        wait_for_gtk_frame().await;
        let mut input = draft(&anchor)?;
        if stopped_at == Some(12) {
            input.timeout_ms = Some(1600);
            input.steps.push(serde_json::from_value(json!({
                "kind":"wait", "selector":"button[name='Nonexistent result']"
            }))?);
        }
        let result = computer.sequence(&input).await?;
        let final_state = fixture.command("state")?;
        println!(
            "{}",
            json!({
                "scenario":scenario, "saves":final_state.saved.len(), "result":result
            })
        );
        assert_eq!(result.stopped_at, stopped_at, "{scenario}: {result:?}");
        assert_eq!(final_state.saved.len(), saves, "{scenario}");
        assert!(result.cleanup_errors.is_empty(), "{scenario}");
        if saves != 0 {
            let saved = &final_state.saved[0];
            assert_eq!(saved.document, "A");
            assert_eq!(saved.name, "audit");
            assert_eq!(saved.endpoint, EXPECTED_ENDPOINT);
            assert_eq!(
                result.steps[10].status,
                GuardedStatus::Confirmed,
                "{scenario}"
            );
        }
        if mutation == "close_menu" {
            assert_eq!(final_state.reopened, 1);
            assert!(result.steps[1].reopen_attempted);
        }
        assert!(result.snapshot.is_some(), "{scenario}");
    }

    fixture.command("reset")?;
    wait_for_gtk_frame().await;
    let _ = open_recovery_form(&computer, pid).await?;
    let [anchor] = recovery_targets(&computer, pid, ["Server name"]).await?;
    let wrong_focus: ComputerSequence = serde_json::from_value(json!({
        "observed": reference(&anchor),
        "steps": [
            {"kind":"act", "action":"focus", "selector":NAME},
            {"kind":"wait", "selector":NAME, "state":"focused"},
            {"kind":"text", "selector":ENDPOINT, "text":"should not be sent"}
        ]
    }))?;
    let result = computer.sequence(&wrong_focus).await?;
    println!(
        "{}",
        json!({"scenario":"mixed-keyboard-rejects-wrong-focus","result":result})
    );
    assert_eq!(result.stopped_at, Some(3));
    assert_eq!(result.steps[2].status, GuardedStatus::NotDispatched);
    let app = App::by_pid(pid, Duration::ZERO)?;
    assert_eq!(app.locator(NAME).element()?.value.as_deref(), Some("audit"));
    assert_eq!(
        app.locator(ENDPOINT)
            .element()?
            .value
            .as_deref()
            .unwrap_or(""),
        ""
    );

    #[cfg(target_os = "linux")]
    cancellation(&computer, &mut fixture, anchor).await?;
    Ok(())
}

fn draft(anchor: &ObservedElement) -> Result<ComputerSequence> {
    Ok(serde_json::from_value(json!({
        "observed": reference(anchor),
        "snapshot_depth": 7,
        "steps": [
            {"kind":"wait","selector":"static_text[name='Document A']"},
            {"kind":"act","selector":ADD,"reopen":{"element_id":anchor.element_id,"action":"press"}},
            {"kind":"enter_dialog","selector":"dialog[name='Add server']"},
            {"kind":"act","selector":NAME,"action":"focus"},
            {"kind":"wait","selector":NAME,"state":"focused"},
            {"kind":"text","selector":NAME,"text":"audit"},
            {"kind":"pointer","selector":ENDPOINT},
            {"kind":"text","selector":ENDPOINT,"text":EXPECTED_ENDPOINT},
            {"kind":"act","selector":SAVE},
            {"kind":"leave_dialog"},
            {"kind":"wait","selector":"button[name='A saved audit']"}
        ]
    }))?)
}

#[cfg(target_os = "linux")]
async fn cancellation(
    computer: &Arc<Computer>,
    fixture: &mut Fixture,
    anchor: ObservedElement,
) -> Result<()> {
    let separate_session = Computer::new();
    let [save] = recovery_targets(&separate_session, fixture.child.id(), ["Save server"]).await?;
    let input = serde_json::from_value(json!({
        "observed": reference(&anchor),
        "timeout_ms": 3500,
        "steps": [
            {"kind":"key_down", "selector":NAME, "key":"shift"},
            {"kind":"pointer", "selector":NAME, "action":"down"},
            {"kind":"wait", "selector":"button[name='Never appears']"}
        ]
    }))?;
    let worker = computer.clone();
    let sequence = tokio::spawn(async move { worker.sequence(&input).await });
    wait_for_input((true, true)).await?;
    let queued = tokio::spawn(async move {
        separate_session
            .act(&ComputerAct {
                observed: Some(save),
                ..Default::default()
            })
            .await
    });
    tokio::time::sleep(Duration::from_millis(110)).await;
    let before = fixture.command("state")?.saved.len();
    queued.abort();
    assert!(queued.await.unwrap_err().is_cancelled());
    sequence.abort();
    assert!(sequence.await.unwrap_err().is_cancelled());
    wait_for_input((false, false)).await?;
    let fresh = fixture.command("state")?.saved.len();
    println!(
        "{}",
        json!({"scenario":"cancel-releases-input-and-blocks-queued-action","saved_before":before,"saved_after":fresh,"held":held_input()?})
    );
    assert_eq!(before, 0);
    assert_eq!(fresh, 0);
    Ok(())
}

#[cfg(target_os = "linux")]
pub(super) async fn wait_for_input(expected: (bool, bool)) -> Result<()> {
    let started = Instant::now();
    loop {
        let actual = held_input()?;
        if actual == expected {
            return Ok(());
        }
        if started.elapsed() > Duration::from_secs(2) {
            return Err(
                format!("expected native key/button state {expected:?}, got {actual:?}").into(),
            );
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
}

#[cfg(target_os = "linux")]
pub(super) fn held_input() -> Result<(bool, bool)> {
    use x11rb::{
        connection::Connection,
        protocol::xproto::{ConnectionExt, KeyButMask},
    };
    let (connection, screen) = x11rb::connect(None)?;
    let setup = connection.setup();
    let mapping = connection
        .get_keyboard_mapping(setup.min_keycode, setup.max_keycode - setup.min_keycode + 1)?
        .reply()?;
    let shift = mapping
        .keysyms
        .chunks_exact(mapping.keysyms_per_keycode as usize)
        .position(|keys| keys.contains(&0xffe1))
        .ok_or("no X11 Shift key")?
        + setup.min_keycode as usize;
    let keys = connection.query_keymap()?.reply()?.keys;
    let pointer = connection
        .query_pointer(setup.roots[screen].root)?
        .reply()?;
    Ok((
        keys[shift / 8] & (1 << (shift % 8)) != 0,
        pointer.mask.contains(KeyButMask::BUTTON1),
    ))
}
