//! Persist verified desktop workflows as typed, window-scoped routines.

mod catalog;
mod template;

use std::{
    path::PathBuf,
    sync::{Arc, Mutex, atomic::AtomicBool},
    time::{Duration, Instant},
};

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use xa11y::{App, AppExt, Element, Role};
use xa11y_core::selector::matches_simple;

use super::{
    GuardedStatus, ObservedElement, SequenceOutput, SequenceStep, execution,
    observation::{Frame, Observations, Scope},
    recovery::{Budget, scoped_element},
    sequence::{WindowScope, run_steps},
    wait::condition_met,
};

pub use catalog::{RoutineSummary, Verification};
pub use template::{ParameterKind, Parameters, RoutineDefinition, RoutineOpener};

use catalog::{Application, Catalog, SavedRoutine};
use template::Plan;

const TOOL: &str = "computer_routine";
const CHECKPOINT_LIFETIME: Duration = Duration::from_secs(300);

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(tag = "operation", rename_all = "snake_case", deny_unknown_fields)]
pub enum ComputerRoutine {
    Learn {
        observed: ObservedElement,
        definition: RoutineDefinition,
        parameters: Parameters,
        /// The application version, if known. Otherwise it is recorded as unavailable.
        app_version: Option<String>,
    },
    Run {
        id: String,
        parameters: Parameters,
    },
    Repair {
        /// Resume token returned by a stopped routine in this computer session.
        resume: String,
        /// Replace the unfinished suffix, beginning at stopped_at.
        steps: Vec<SequenceStep>,
        /// Reversible openers in the replacement suffix, using original step numbers.
        #[serde(default)]
        navigation: Vec<RoutineOpener>,
        app_version: Option<String>,
    },
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ComputerRoutineList {
    /// Optional exact application name, compared case insensitively.
    pub app: Option<String>,
}

#[derive(Debug, Serialize)]
pub struct RoutineOutput {
    pub id: String,
    pub verified: bool,
    pub already_satisfied: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub saved_revision: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub catalog_error: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub resume: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sequence: Option<SequenceOutput>,
}

pub(super) fn description() -> Value {
    json!({
        "name": TOOL,
        "description": concat!(
            "Run a verified desktop routine by ID with typed parameters. Find IDs with ",
            "computer_routine_list, even before an app opens. Run resolves the running app and ",
            "current window and verifies the live result in one call. Learn runs an observed ",
            "window-scoped template once and stores it only after a new result is verified. ",
            "Use {{name}} for task values in text, values and quoted selector labels. Use only ",
            "reusable UI labels in the template. Keep private inputs out of model-visible calls. ",
            "If a stopped call returns a resume token, repair can replace the unfinished suffix ",
            "in the same live context. The replacement is written only after verification."
        ),
        "inputSchema": input_schema(),
    })
}

fn input_schema() -> Value {
    let mut schema = Value::from(schemars::schema_for!(ComputerRoutine));
    let Some(variants) = schema["oneOf"].as_array() else {
        return schema;
    };

    // The native connector strips oneOf. Expose the fields at the root too,
    // and keep the variants for operation-specific validation in the extractor.
    let mut properties = Map::new();
    let mut operations = Vec::with_capacity(variants.len());
    for fields in variants
        .iter()
        .filter_map(|variant| variant["properties"].as_object())
    {
        if let Some(operation) = fields.get("operation").and_then(|field| field.get("const")) {
            operations.push(operation.clone());
        }
        for (name, field) in fields {
            properties
                .entry(name.clone())
                .or_insert_with(|| field.clone());
        }
    }
    properties.insert(
        "operation".into(),
        json!({
            "type": "string",
            "enum": operations,
            "description": "For learn, provide observed, definition, and parameters. For run, provide id and parameters. For repair, provide resume and steps."
        }),
    );
    schema["type"] = json!("object");
    schema["properties"] = Value::Object(properties);
    schema["required"] = json!(["operation"]);
    schema["additionalProperties"] = json!(false);
    schema
}

pub(super) fn list_description() -> Value {
    json!({
        "name": "computer_routine_list",
        "description": "List available desktop routine IDs, apps, purposes, entry checks and parameter types. The catalog is available while applications are closed.",
        "inputSchema": schemars::schema_for!(ComputerRoutineList),
    })
}

#[derive(Clone)]
pub(super) struct Routines {
    catalog: Catalog,
    checkpoint: Arc<Mutex<Option<Checkpoint>>>,
}

impl Default for Routines {
    fn default() -> Self {
        Self {
            catalog: Catalog::local(),
            checkpoint: Arc::default(),
        }
    }
}

impl Routines {
    pub(super) fn at(path: PathBuf) -> Self {
        Self {
            catalog: Catalog::at(path),
            checkpoint: Arc::default(),
        }
    }

    pub(super) async fn list(&self, app: Option<String>) -> Result<Vec<RoutineSummary>, String> {
        let catalog = self.catalog.clone();
        execution::blocking("computer_routine_list", move |_| {
            catalog.list(app.as_deref())
        })
        .await
    }

    pub(super) async fn prepare(
        &self,
        input: ComputerRoutine,
        observations: Observations,
    ) -> Result<PreparedRoutine, String> {
        let routines = self.clone();
        execution::blocking(TOOL, move |_| {
            routines.prepare_blocking(input, &observations)
        })
        .await
    }

    fn prepare_blocking(
        &self,
        input: ComputerRoutine,
        observations: &Observations,
    ) -> Result<PreparedRoutine, String> {
        let (definition, parameters, origin) = match input {
            ComputerRoutine::Learn {
                observed,
                definition,
                parameters,
                app_version,
            } => {
                let version = validate_version(app_version)?;
                self.catalog.check_revision(&definition.id, None)?;
                let anchor = observations.bound(&observed)?;
                let Scope::App { name, .. } = anchor.frame().scope() else {
                    return Err("routines require an observed application window".into());
                };
                (
                    definition,
                    parameters,
                    Origin::Learn {
                        observed,
                        version,
                        app_name: name.clone(),
                    },
                )
            }
            ComputerRoutine::Run { id, parameters } => {
                let checkpoint = self
                    .checkpoint
                    .lock()
                    .map_err(|_| "routine checkpoint is unavailable")?;
                if let Some(saved) = checkpoint
                    .as_ref()
                    .filter(|saved| saved.blocks_replay(&id, &parameters))
                {
                    return Err(saved.replay_error());
                }
                let routine = self
                    .catalog
                    .load(&id)?
                    .ok_or_else(|| format!("unknown routine {id:?}"))?;
                (routine.definition.clone(), parameters, Origin::Run(routine))
            }
            ComputerRoutine::Repair {
                resume,
                steps,
                navigation,
                app_version,
            } => {
                let version = validate_version(app_version)?;
                let checkpoint = self
                    .checkpoint
                    .lock()
                    .map_err(|_| "routine checkpoint is unavailable")?;
                let saved = checkpoint
                    .as_ref()
                    .filter(|checkpoint| {
                        checkpoint.token == resume
                            && checkpoint.created.elapsed() < CHECKPOINT_LIFETIME
                    })
                    .ok_or(
                        "the routine checkpoint expired. Inspect the current UI before continuing.",
                    )?;
                let mut definition = saved.definition.clone();
                if serde_json::to_value(steps.last()).ok()
                    != serde_json::to_value(definition.steps.last()).ok()
                {
                    return Err("repair must preserve the original outcome check".into());
                }
                definition.steps.truncate(saved.next);
                definition.steps.extend(steps);
                definition
                    .navigation
                    .retain(|opener| opener.step <= saved.next);
                if definition.steps.len() <= saved.next
                    || navigation.iter().any(|opener| opener.step <= saved.next)
                {
                    return Err("repair must replace the unfinished suffix".into());
                }
                definition.navigation.extend(navigation);
                self.catalog
                    .check_revision(&definition.id, saved.revision)?;
                (
                    definition,
                    saved.parameters.clone(),
                    Origin::Repair {
                        token: resume,
                        version,
                        app: saved.app.clone(),
                        next: saved.next,
                    },
                )
            }
        };
        let plan = definition.bind(&parameters)?;
        Ok(PreparedRoutine {
            definition,
            parameters,
            plan,
            origin,
        })
    }

    pub(super) async fn execute(
        &self,
        prepared: PreparedRoutine,
        observations: Observations,
    ) -> Result<RoutineOutput, String> {
        let routines = self.clone();
        execution::blocking(TOOL, move |cancelled| {
            routines.execute_blocking(prepared, &observations, cancelled)
        })
        .await
    }

    fn execute_blocking(
        &self,
        prepared: PreparedRoutine,
        observations: &Observations,
        cancelled: &AtomicBool,
    ) -> Result<RoutineOutput, String> {
        let PreparedRoutine {
            definition,
            parameters,
            plan,
            origin,
        } = prepared;
        let budget = Budget::new(definition.timeout_ms.unwrap_or(10_000), cancelled);
        let lease = execution::acquire(cancelled, Some(budget.deadline()))?;
        let generation = lease.generation();
        let previous = self
            .checkpoint
            .lock()
            .map_err(|_| "routine checkpoint is unavailable")?
            .take();

        let (app, mut scope, start, revision, verification, write_catalog) = match origin {
            Origin::Learn {
                observed, version, ..
            } => {
                self.catalog.check_revision(&definition.id, None)?;
                let anchor = observations.bound(&observed)?;
                let app = window_app(anchor.frame())?;
                let scope = WindowScope::new((**anchor.frame()).clone());
                (app, scope, 0, None, verification(version), true)
            }
            Origin::Run(saved) => {
                if let Some(mut pending) =
                    previous.filter(|pending| pending.blocks_replay(&definition.id, &parameters))
                {
                    let error = pending.replay_error();
                    // This queued duplicate sent no input. Preserve its predecessor's
                    // checkpoint if no other desktop operation intervened.
                    if generation.wrapping_sub(1) == pending.generation {
                        pending.generation = generation;
                    }
                    *self
                        .checkpoint
                        .lock()
                        .map_err(|_| "routine checkpoint is unavailable")? = Some(pending);
                    return Err(error);
                }
                self.catalog
                    .check_revision(&definition.id, Some(saved.revision))?;
                if saved.verified_on.platform != std::env::consts::OS {
                    return Err("the routine has no verified template for this platform".into());
                }
                let scope = find_window(&saved.app, &plan, &budget)?;
                (
                    saved.app,
                    scope,
                    0,
                    Some(saved.revision),
                    verification(None),
                    false,
                )
            }
            Origin::Repair { token, version, .. } => {
                let saved = previous.filter(|saved| saved.token == token && generation.wrapping_sub(1) == saved.generation
                    && saved.created.elapsed() < CHECKPOINT_LIFETIME)
                    .ok_or("desktop input changed since the routine stopped. Inspect the UI before continuing.")?;
                self.catalog
                    .check_revision(&definition.id, saved.revision)?;
                let app = window_app(saved.scope.original())?;
                if app != saved.app {
                    return Err("the routine application changed since the interruption".into());
                }
                saved.scope.read_original()?;
                if let Some(index) = saved.next.checked_sub(1)
                    && matches!(plan.steps[index], SequenceStep::Wait { .. })
                    && !condition(&plan, index, saved.scope.active())?
                {
                    return Err(
                        "the last verified condition changed since the routine stopped".into(),
                    );
                }
                let verification = verification(version.or(saved.verified_on.app_version));
                (
                    app,
                    saved.scope,
                    saved.next,
                    saved.revision,
                    verification,
                    true,
                )
            }
        };
        let mut output = RoutineOutput {
            id: definition.id.clone(),
            verified: false,
            already_satisfied: false,
            saved_revision: None,
            catalog_error: None,
            resume: None,
            sequence: None,
        };
        if start == 0 {
            let window = scope.original().resolve()?;
            if !matches_simple(window.data(), &plan.window.segments[0].simple)
                || !entry_matches(&window, &plan, &definition)?
                || !scope.visible_dialogs()?.is_empty()
            {
                return Err("the live window does not meet the routine entry conditions".into());
            }
            if condition(&plan, plan.steps.len() - 1, scope.original())? {
                output.verified = true;
                output.already_satisfied = true;
                return Ok(output);
            }
        }
        let result = run_steps(
            &plan.steps,
            &plan.selectors,
            &plan.openers,
            &mut scope,
            start,
            None,
            observations,
            budget,
        )?;
        output.verified = result.stopped_at.is_none()
            && result.cleanup_errors.is_empty()
            && result
                .steps
                .last()
                .is_some_and(|step| step.status == GuardedStatus::Confirmed);
        if output.verified && write_catalog {
            execution::ensure_running(cancelled)?;
            if let Some(next_revision) = revision.unwrap_or(0).checked_add(1) {
                let mut entry = SavedRoutine::new(app, definition, verification);
                entry.revision = next_revision;
                match self.catalog.save(&entry, revision) {
                    Ok(()) => output.saved_revision = Some(entry.revision),
                    Err(error) => output.catalog_error = Some(error),
                }
            } else {
                output.catalog_error = Some("the routine revision limit was reached".into());
            }
        } else if let Some(stopped) = result.stopped_at
            && result.cleanup_errors.is_empty()
            && result.steps.last().is_some_and(|step| {
                step.status == GuardedStatus::NotDispatched && !step.reopen_attempted
            })
        {
            let token = format!("routine-{generation:x}");
            *self
                .checkpoint
                .lock()
                .map_err(|_| "routine checkpoint is unavailable")? = Some(Checkpoint {
                token: token.clone(),
                generation,
                definition,
                parameters,
                app,
                scope,
                next: stopped - 1,
                revision,
                verified_on: verification,
                created: Instant::now(),
            });
            output.resume = Some(token);
        }
        output.sequence = Some(result);
        Ok(output)
    }
}

struct Checkpoint {
    token: String,
    created: Instant,
    generation: u64,
    definition: RoutineDefinition,
    parameters: Parameters,
    app: Application,
    scope: WindowScope,
    next: usize,
    revision: Option<u32>,
    verified_on: Verification,
}

impl Checkpoint {
    fn blocks_replay(&self, id: &str, parameters: &Parameters) -> bool {
        self.definition.id == id
            && self.parameters == *parameters
            && self.next > 0
            && self.created.elapsed() < CHECKPOINT_LIFETIME
    }

    fn replay_error(&self) -> String {
        format!(
            "the previous call for {:?} has unfinished steps. Use repair with {:?} after verifying the UI.",
            self.definition.id, self.token
        )
    }
}

/// Immutable routine plan. The harness can approve this exact plan before running it.
pub struct PreparedRoutine {
    definition: RoutineDefinition,
    parameters: Parameters,
    plan: Plan,
    origin: Origin,
}

enum Origin {
    Learn {
        observed: ObservedElement,
        version: Option<String>,
        app_name: String,
    },
    Run(SavedRoutine),
    Repair {
        token: String,
        version: Option<String>,
        app: Application,
        next: usize,
    },
}

impl PreparedRoutine {
    pub fn approval_args(&self) -> Value {
        let (app, start) = match &self.origin {
            Origin::Learn { app_name, .. } => (app_name, 0),
            Origin::Run(saved) => (&saved.app.name, 0),
            Origin::Repair { app, next, .. } => (&app.name, *next),
        };
        json!({
            "id": self.definition.id, "purpose": self.definition.purpose,
            "app": app, "window": self.definition.window, "entry": self.definition.entry,
            "starting_at": start + 1, "steps": &self.plan.steps[start..],
            "reversible_navigation": self.definition.navigation.iter()
                .filter(|opener| opener.step > start).collect::<Vec<_>>(),
        })
    }
}

fn validate_version(version: Option<String>) -> Result<Option<String>, String> {
    if version
        .as_ref()
        .is_some_and(|s| s.is_empty() || s.len() > 64 || s.chars().any(char::is_control))
    {
        return Err("supply a short application version when known".into());
    }
    Ok(version)
}

fn verification(app_version: Option<String>) -> Verification {
    Verification {
        platform: std::env::consts::OS.into(),
        app_version,
        locale: ["LC_ALL", "LC_MESSAGES", "LANG"]
            .into_iter()
            .find_map(|key| std::env::var(key).ok().filter(|value| !value.is_empty())),
    }
}

fn executable(pid: u32) -> Option<PathBuf> {
    let pid = sysinfo::Pid::from_u32(pid);
    let mut system = sysinfo::System::new();
    system.refresh_processes_specifics(
        sysinfo::ProcessesToUpdate::Some(&[pid]),
        false,
        sysinfo::ProcessRefreshKind::nothing().with_exe(sysinfo::UpdateKind::Always),
    );
    system.process(pid)?.exe().map(PathBuf::from)
}

fn window_app(frame: &Frame) -> Result<Application, String> {
    let Scope::App { pid, name, .. } = frame.scope() else {
        return Err("routines require an observed application window".into());
    };
    let executable = executable(*pid).ok_or("the application executable could not be verified")?;
    Ok(Application {
        name: name.clone(),
        executable,
    })
}

fn find_window(app: &Application, plan: &Plan, budget: &Budget<'_>) -> Result<WindowScope, String> {
    loop {
        budget.ensure_time()?;
        let mut pids = std::collections::HashSet::new();
        let mut matching = App::list()
            .map_err(|error| format!("list applications for routine: {error}"))?
            .into_iter()
            .filter(|live| {
                live.name == app.name
                    && live.pid.is_some_and(|pid| {
                        pids.insert(pid) && executable(pid).as_ref() == Some(&app.executable)
                    })
            });
        if let Some(live) = matching.next() {
            if matching.next().is_some() {
                return Err("more than one running application matches the routine".into());
            }
            let scope =
                Scope::app(&live).ok_or("the routine application does not expose a process ID")?;
            let mut windows = live
                .windows()
                .map_err(|error| format!("list routine windows: {error}"))?
                .into_iter()
                .filter(|window| {
                    window.states.visible
                        && !window.states.modal
                        && window.role != Role::Dialog
                        && matches_simple(window.data(), &plan.window.segments[0].simple)
                });
            if let Some(window) = windows.next() {
                if windows.next().is_some() {
                    return Err("more than one window matches the routine entry selector".into());
                }
                let frame = Frame::new(scope, &window)
                    .ok_or("the routine window does not expose a verifiable identity")?;
                return Ok(WindowScope::new(frame));
            }
        }
        budget.pause().map_err(|_| {
            format!(
                "could not bind a live window for {:?}; open the app and retry",
                app.name
            )
        })?;
    }
}

fn entry_matches(
    window: &Element,
    plan: &Plan,
    definition: &RoutineDefinition,
) -> Result<bool, String> {
    Ok(scoped_element(window, &plan.entry, &definition.entry)?
        .is_some_and(|element| element.states.visible))
}

fn condition(plan: &Plan, index: usize, frame: &Frame) -> Result<bool, String> {
    let SequenceStep::Wait {
        selector,
        state,
        value,
    } = &plan.steps[index]
    else {
        unreachable!("only waits can verify a routine outcome");
    };
    let window = frame.read()?.ok_or("the routine window disappeared")?;
    frame.check_context(&window, &[])?;
    let parsed = plan.selectors[index]
        .as_ref()
        .expect("prepared condition selector");
    let element = scoped_element(&window, parsed, selector)?;
    Ok(condition_met(element.as_ref(), *state, value.as_deref()))
}
