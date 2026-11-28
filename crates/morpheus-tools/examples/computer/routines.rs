use super::*;
use computer::ComputerRoutineList;

fn definition() -> serde_json::Value {
    json!({
        "id":"add-mcp-server", "purpose":"Add an MCP server to the active settings",
        "window":"window[name='Computer benchmark']",
        "entry":"static_text[name='Document A']",
        "parameters":{"name":"text","endpoint":"url"}, "timeout_ms":1800,
        "navigation":[{"step":1,"selector":ACTIONS,"action":"press"}],
        "steps":[
            {"kind":"act","selector":ADD},
            {"kind":"enter_dialog","selector":"dialog[name='Add server']"},
            {"kind":"act","selector":NAME,"action":"set_value","value":"{{name}}"},
            {"kind":"act","selector":ENDPOINT,"action":"set_value","value":"{{endpoint}}"},
            {"kind":"wait","selector":NAME,"value":"{{name}}"},
            {"kind":"wait","selector":ENDPOINT,"value":"{{endpoint}}"},
            {"kind":"act","selector":SAVE},
            {"kind":"leave_dialog"},
            {"kind":"wait","selector":"button[name='A saved {{name}}']"}
        ]
    })
}

async fn invoke(
    computer: &Computer,
    name: &str,
    endpoint: &str,
) -> Result<computer::RoutineOutput> {
    Ok(computer
        .routine(serde_json::from_value(json!({
            "operation":"run", "id":"add-mcp-server",
            "parameters":{"name":name,"endpoint":endpoint}
        }))?)
        .await?)
}

pub(super) async fn run(samples: usize, model_ms: u64, approval_ms: u64) -> Result<()> {
    let catalog = tempfile::tempdir()?;
    let path = catalog.path().to_path_buf();
    let trainer = Computer::with_routine_catalog(path.clone());
    let mut fixture = Fixture::start()?;
    let pid = fixture.child.id();
    let [anchor] = recovery_targets(&trainer, pid, ["Actions"]).await?;
    let result = trainer
        .routine(serde_json::from_value(json!({
            "operation":"learn", "observed":reference(&anchor),
            "definition":definition(), "app_version":"1.0",
            "parameters":{"name":"sample-canary","endpoint":"https://fixture.invalid/sample-canary"}
        }))?)
        .await?;
    assert_eq!(result.saved_revision, Some(1), "{result:?}");
    assert_eq!(fixture.command("state")?.saved.len(), 1);
    let saved = std::fs::read_to_string(path.join("add-mcp-server.json"))?;
    assert!(!saved.contains("sample-canary") && !saved.contains(&anchor.observation_id));
    println!(
        "{}",
        json!({"scenario":"routine-learn","verified":true,"revision":1})
    );
    drop(fixture);
    drop(trainer);

    let runner = Computer::with_routine_catalog(path.clone());
    let catalog_entries = runner
        .routine_list(ComputerRoutineList { app: None })
        .await?;
    assert_eq!(catalog_entries.len(), 1);
    assert_eq!(
        catalog_entries[0].verified_on.app_version.as_deref(),
        Some("1.0")
    );
    println!(
        "{}",
        json!({"scenario":"routine-catalog-app-closed","entries":catalog_entries})
    );

    let mut fixture = Fixture::start()?;
    let endpoint = "https://fixture.invalid/new-location";
    for scenario in [
        "routine-stable",
        "routine-menu-closed",
        "routine-wrong-entry",
    ] {
        for trial in 0..=samples {
            fixture.command("reset")?;
            match scenario {
                "routine-menu-closed" => {
                    fixture.command("close_menu")?;
                }
                "routine-wrong-entry" => {
                    fixture.command("switch_document")?;
                }
                _ => {}
            }
            wait_for_gtk_frame().await;
            let name = format!("sessão-{trial}");
            let start = Instant::now();
            tokio::time::sleep(Duration::from_millis(model_ms)).await;
            tokio::time::sleep(Duration::from_millis(approval_ms)).await;
            let dispatch = Instant::now();
            let result = invoke(&runner, &name, endpoint).await;
            let dispatch_ms = dispatch.elapsed().as_millis();
            let elapsed_ms = start.elapsed().as_millis();
            let state = fixture.command("state")?;
            let success = scenario != "routine-wrong-entry";
            assert_eq!(
                result.as_ref().is_ok_and(|result| result.verified),
                success,
                "{result:?}"
            );
            assert_eq!(state.saved.len(), usize::from(success));
            if success {
                assert_eq!(
                    (
                        &state.saved[0].name[..],
                        &state.saved[0].endpoint[..],
                        &state.saved[0].document[..]
                    ),
                    (&name[..], endpoint, "A")
                );
                let duplicate = invoke(&runner, &name, endpoint).await?;
                assert!(
                    duplicate.already_satisfied && duplicate.sequence.is_none(),
                    "{duplicate:?}"
                );
                assert_eq!(fixture.command("state")?.saved.len(), 1);
            }
            let recovered = result
                .ok()
                .and_then(|result| result.sequence)
                .is_some_and(|sequence| sequence.steps.iter().any(|step| step.reopen_attempted));
            assert_eq!(recovered, scenario == "routine-menu-closed");
            if trial > 0 {
                println!(
                    "{}",
                    json!({
                        "scenario":scenario,"trial":trial,"model_rounds":1,"tool_calls":1,
                        "verified":success,"wrong_or_duplicate_saves":0,
                        "local_recovery":recovered,"tool_ms":dispatch_ms,"elapsed_ms":elapsed_ms
                    })
                );
            }
        }
    }

    fixture.command("reset")?;
    fixture.command("rename_endpoint")?;
    let stopped = invoke(&runner, "reparo", endpoint).await?;
    assert_eq!(
        stopped.sequence.as_ref().unwrap().stopped_at,
        Some(4),
        "{stopped:?}"
    );
    assert_eq!(fixture.command("state")?.opened, 1);
    assert_eq!(fixture.command("state")?.saved.len(), 0);
    assert_eq!(stopped.saved_revision, None);
    let resume = stopped.resume.as_deref().expect("safe resume token");
    let mut steps = definition()["steps"].as_array().unwrap()[3..].to_vec();
    steps[0]["selector"] = json!("text_field[name='Server URL']");
    steps[2]["selector"] = steps[0]["selector"].clone();
    let repaired = runner
        .routine(serde_json::from_value(json!({
            "operation":"repair", "resume":resume,"steps":steps,"app_version":"2.0"
        }))?)
        .await?;
    assert_eq!(repaired.saved_revision, Some(2), "{repaired:?}");
    assert_eq!(repaired.sequence.as_ref().unwrap().steps[0].step, 4);
    let state = fixture.command("state")?;
    assert_eq!((state.opened, state.saved.len()), (1, 1));
    assert_eq!(state.saved[0].name, "reparo");
    println!(
        "{}",
        json!({"scenario":"routine-repair","stopped_at":4,"resumed_at":4,"opens":1,"saves":1,"revision":2})
    );

    fixture.command("reset")?;
    fixture.command("rename_endpoint")?;
    let rerun = invoke(
        &Computer::with_routine_catalog(path.clone()),
        "novo",
        endpoint,
    )
    .await?;
    assert!(rerun.verified, "{rerun:?}");
    assert_eq!(fixture.command("state")?.saved.len(), 1);
    println!(
        "{}",
        json!({"scenario":"routine-repaired-catalog-new-session","verified":true})
    );
    fixture.command("reset")?;
    fixture.command("rename_endpoint")?;
    fixture.command("hide_confirmation")?;
    let queued = runner
        .prepare_routine(serde_json::from_value(json!({
            "operation":"run","id":"add-mcp-server",
            "parameters":{"name":"gravado","endpoint":endpoint}
        }))?)
        .await?;
    let completed = invoke(&runner, "gravado", endpoint).await?;
    let sequence = completed.sequence.as_ref().unwrap();
    assert_eq!(sequence.stopped_at, Some(9));
    assert_eq!(fixture.command("state")?.saved.len(), 1);
    let repeated = invoke(&runner, "gravado", endpoint).await.unwrap_err();
    assert!(repeated.to_string().contains("previous call"), "{repeated}");
    assert_eq!(fixture.command("state")?.saved.len(), 1);
    let queued_error = runner.run_prepared_routine(queued).await.unwrap_err();
    assert!(queued_error.contains("previous call"), "{queued_error}");
    assert_eq!(fixture.command("state")?.saved.len(), 1);
    fixture.command("show_confirmation")?;
    let last = definition()["steps"]
        .as_array()
        .unwrap()
        .last()
        .unwrap()
        .clone();
    let verified = runner
        .routine(serde_json::from_value(json!({
            "operation":"repair", "resume":completed.resume, "steps":[last]
        }))?)
        .await?;
    assert_eq!(verified.saved_revision, Some(3), "{verified:?}");
    assert_eq!(verified.sequence.as_ref().unwrap().steps.len(), 1);
    assert_eq!(fixture.command("state")?.saved.len(), 1);
    println!(
        "{}",
        json!({"scenario":"routine-success-check-resumed-without-resaving","saves":1,"resumed_at":9})
    );

    fixture.command("reset")?;
    let stopped = invoke(&runner, "interrompido", endpoint).await?;
    assert_eq!(stopped.sequence.as_ref().unwrap().stopped_at, Some(4));
    let another_session = Computer::with_routine_catalog(path);
    another_session
        .control(&ComputerControl {
            action: Some(computer::PointerAction::Move),
            x: Some(0),
            y: Some(0),
            ..Default::default()
        })
        .await?;
    let stale = runner.routine(serde_json::from_value(json!({
        "operation":"repair", "resume":stopped.resume, "steps":definition()["steps"].as_array().unwrap()[3..]
    }))?).await.unwrap_err();
    assert!(stale.contains("desktop input changed"), "{stale}");
    assert_eq!(fixture.command("state")?.saved.len(), 0);
    println!(
        "{}",
        json!({"scenario":"routine-stale-checkpoint-refused","saves":0})
    );
    Ok(())
}
