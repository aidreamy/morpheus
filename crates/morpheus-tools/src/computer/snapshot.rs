//! `computer_snapshot` - capture an application's accessibility tree.
//!
//! Two renderings share one resolution path: the compact indented outline
//! (role, name, value and non-default state flags per line) and structured
//! JSON ([`StateNode`] serialized directly, states included). The tool
//! builds its own tree from `Element::children()` + `ElementData.states`
//! because xa11y's `TreeNode` carries no states.
//!
//! Resolution auto-waits: the application lookup and a `selector` match both
//! poll up to `timeout_ms`, so a snapshot taken while the interface is still
//! settling answers with the element instead of a miss.
use std::time::Duration;

use super::observation::{Frame, Observations, Scope, TreeCapture, actionable, parents};
use super::types::{ComputerSnapshot, ElementStates, SnapshotFormat, SnapshotOutput, StateNode};

/// Default auto-wait for the application to appear.
pub(crate) const DEFAULT_TIMEOUT_MS: u64 = 3000;
/// Default snapshot depth - deep enough for real dialogs, shallow enough
/// to keep the output inside a tool-result budget.
pub(crate) const DEFAULT_MAX_DEPTH: u32 = 12;
/// Hard depth cap: runaway web-embedded trees can be enormous.
const MAX_MAX_DEPTH: u32 = 40;
/// Hard node budget for a snapshot. Depth alone does not bound size: a
/// shallow-but-wide tree (huge list, text editor) can still hold millions
/// of elements.
const MAX_NODES: usize = 4000;

/// Capture the accessibility tree of one application.
///
/// Resolves the app by `name` or `pid` (exactly one required), optionally
/// narrows to the subtree matching `selector`, and renders the result as
/// either an indented outline or structured JSON.
///
/// # Errors
///
/// Returns `Err` for invalid input (name and pid both set or both missing,
/// `nth` set without `selector`, `nth` of 0), when the application is not
/// found within the timeout, when the selector does not match, when the
/// snapshot exceeds [`MAX_NODES`], or when the platform accessibility API
/// is unreachable.
pub async fn snapshot(input: &ComputerSnapshot) -> Result<SnapshotOutput, String> {
    snapshot_with(input, None).await
}

pub(super) async fn snapshot_with(
    input: &ComputerSnapshot,
    observations: Option<Observations>,
) -> Result<SnapshotOutput, String> {
    super::surface::validate_snapshot(input)?;
    if input.nth == Some(0) {
        return Err("computer_snapshot: `nth` is 1-based; use 1 for the first match".into());
    }
    if input.nth.is_some() && input.selector.is_none() {
        return Err("computer_snapshot: `nth` requires `selector`".into());
    }

    let input = input.clone();
    tokio::task::spawn_blocking(move || snapshot_blocking(&input, observations.as_ref()))
        .await
        .map_err(|e| format!("computer_snapshot: blocking task failed: {e}"))?
}

fn snapshot_blocking(
    input: &ComputerSnapshot,
    observations: Option<&Observations>,
) -> Result<SnapshotOutput, String> {
    let timeout = Duration::from_millis(input.timeout_ms.unwrap_or(DEFAULT_TIMEOUT_MS));
    let max_depth = Some(
        input
            .max_depth
            .unwrap_or(DEFAULT_MAX_DEPTH)
            .min(MAX_MAX_DEPTH) as usize,
    );
    let format = input.format.unwrap_or_default();
    if let Some(kind) = input.surface {
        let surface = super::surface::resolve(kind, timeout)
            .map_err(|e| format!("computer_snapshot: {e}"))?;
        let locator = input
            .selector
            .as_deref()
            .map(|selector| surface.locator(selector));
        return render_root(
            input,
            surface.as_element(),
            locator,
            max_depth,
            format,
            observations.zip(Some(Scope::Surface(kind))),
        );
    }

    let app = super::resolve_app(
        input.name.as_deref(),
        input.pid,
        timeout,
        "computer_snapshot",
    )?;
    let locator = input
        .selector
        .as_deref()
        .map(|selector| app.locator(selector));
    render_root(
        input,
        app.as_element(),
        locator,
        max_depth,
        format,
        observations.zip(Scope::app(&app)),
    )
}

#[cfg(test)]
pub(crate) fn snapshot_surface(
    input: &ComputerSnapshot,
    surface: xa11y::ShellSurface,
    max_depth: Option<usize>,
    format: SnapshotFormat,
) -> Result<SnapshotOutput, String> {
    let locator = input
        .selector
        .as_deref()
        .map(|selector| surface.locator(selector));
    render_root(
        input,
        surface.as_element(),
        locator,
        max_depth,
        format,
        None,
    )
}

fn render_root(
    input: &ComputerSnapshot,
    scope_root: xa11y::Element,
    locator: Option<xa11y::Locator>,
    max_depth: Option<usize>,
    format: SnapshotFormat,
    observation: Option<(&Observations, Scope)>,
) -> Result<SnapshotOutput, String> {
    let root = match locator {
        Some(locator) => locator
            .nth(input.nth.unwrap_or(1))
            .wait_attached(Duration::from_millis(
                input.timeout_ms.unwrap_or(DEFAULT_TIMEOUT_MS),
            ))
            .map_err(|e| super::errors::render("computer_snapshot", "resolve selector", &e))?,
        None => scope_root.clone(),
    };
    let mut capture = observation
        .as_ref()
        .map(|(_, scope)| TreeCapture::new(scope.clone(), &scope_root).covering(&root));
    let mut ancestry = if capture.is_some() {
        parents(&root)
    } else {
        Vec::new()
    };
    let mut budget = MAX_NODES + 1;
    let tree = build_state_tree(
        &root,
        max_depth,
        0,
        &mut ancestry,
        &mut capture,
        &mut budget,
    )?;
    let elements = checked_node_count(&tree)?;
    Ok(SnapshotOutput {
        app: scope_root.name.clone().unwrap_or_default(),
        pid: scope_root.pid,
        snapshot: render_tree(&format, &tree),
        elements,
        observation_id: observation
            .zip(capture)
            .and_then(|((store, _), capture)| store.tree(capture)),
    })
}

pub(super) fn recovery_snapshot(
    store: &Observations,
    frame: &Frame,
    window: &xa11y::Element,
    root: &xa11y::Element,
) -> Result<SnapshotOutput, String> {
    window_snapshot(store, frame, window, root, 3, 48)
}

pub(super) fn window_snapshot(
    store: &Observations,
    frame: &Frame,
    window: &xa11y::Element,
    root: &xa11y::Element,
    depth: usize,
    limit: usize,
) -> Result<SnapshotOutput, String> {
    let mut capture = Some(TreeCapture::for_window(frame.scope().clone(), window));
    let mut ancestry = parents(root);
    let mut budget = limit;
    let tree = build_state_tree(
        root,
        Some(depth),
        0,
        &mut ancestry,
        &mut capture,
        &mut budget,
    )?;
    Ok(SnapshotOutput {
        app: window.name.clone().unwrap_or_default(),
        pid: window.pid,
        elements: limit - budget,
        snapshot: render_tree(&SnapshotFormat::Tree, &tree),
        observation_id: capture.and_then(|tree| store.tree(tree)),
    })
}

/// Build the tool's own tree with states, mirroring xa11y's
/// `build_tree_node` depth semantics: `Some(d)` stops at depth `d`,
/// `None` traverses the full subtree.
///
/// States come from the same `ElementData` fetch that identifies the node -
/// one provider round trip per element, same as xa11y's stateless tree.
fn build_state_tree(
    element: &xa11y::Element,
    max_depth: Option<usize>,
    depth: usize,
    ancestry: &mut Vec<xa11y::Element>,
    capture: &mut Option<TreeCapture>,
    budget: &mut usize,
) -> Result<StateNode, String> {
    let data = element.data();
    ancestry.push(element.clone());
    let element_id = capture
        .as_mut()
        .and_then(|tree| tree.record(ancestry, actionable(data)));
    let states = ElementStates::from_state_set(&data.states);
    *budget -= 1;
    let mut children_not_read = max_depth.is_some_and(|d| depth >= d);
    let mut children = Vec::new();
    if !children_not_read {
        for child in element
            .children()
            .map_err(|e| super::errors::render("computer_snapshot", "read tree", &e))?
        {
            if *budget == 0 {
                children_not_read = true;
                break;
            }
            children.push(build_state_tree(
                &child,
                max_depth,
                depth + 1,
                ancestry,
                capture,
                budget,
            )?);
        }
    }
    ancestry.pop();
    Ok(StateNode {
        element_id,
        role: data.role.to_snake_case().to_string(),
        name: data.name.clone(),
        value: data.value.clone(),
        description: data.description.clone(),
        stable_id: data.stable_id.clone(),
        actions: data.actions.clone(),
        states,
        children_not_read,
        children,
    })
}

/// Serialize a [`StateNode`] in the requested format.
///
/// Both formats come from the same resolved tree, so the element count is
/// exact regardless of newlines inside names/values.
pub(crate) fn render_tree(format: &SnapshotFormat, tree: &StateNode) -> String {
    match format {
        SnapshotFormat::Json => serde_json::to_string_pretty(tree).unwrap_or_default(),
        SnapshotFormat::Tree => {
            let mut out = String::new();
            write_outline(tree, 0, &mut out);
            out
        }
    }
}

/// Indented one-line-per-element outline (role, name, value, non-default
/// states).
pub(crate) fn write_outline(node: &StateNode, depth: usize, out: &mut String) {
    let indent = "  ".repeat(depth);
    out.push_str(&indent);
    out.push_str(&node.role);
    if let Some(name) = node.name.as_deref().filter(|n| !n.is_empty()) {
        out.push_str(&format!(" name={}", escape_text(name)));
    }
    if let Some(value) = node.value.as_deref().filter(|v| !v.is_empty()) {
        out.push_str(&format!(" value={}", escape_text(value)));
    }
    if let Some(description) = node.description.as_deref().filter(|d| !d.is_empty()) {
        out.push_str(&format!(" description={}", escape_text(description)));
    }
    if let Some(id) = node.stable_id.as_deref().filter(|i| !i.is_empty()) {
        out.push_str(&format!(" stable_id={}", escape_text(id)));
    }
    if let Some(id) = node.element_id {
        out.push_str(&format!(" element_id={id}"));
    }
    for token in node.states.outline_tokens() {
        out.push(' ');
        out.push_str(token);
    }
    if !node.actions.is_empty() {
        out.push_str(&format!(" actions=[{}]", node.actions.join(",")));
    }
    out.push('\n');
    // A cut branch must never read as a leaf: say the subtree is unknown.
    if node.children_not_read {
        out.push_str(&indent);
        out.push_str("  … children not read (depth limit - raise max_depth)\n");
    }
    for child in &node.children {
        write_outline(child, depth + 1, out);
    }
}

/// Quote a name/value for the outline, flattening newlines so one element
/// always renders as exactly one line.
fn escape_text(text: &str) -> String {
    format!("{text:?}").replace('\n', " ")
}

/// Count nodes and reject snapshots beyond the [`MAX_NODES`] budget so a
/// runaway tree fails cleanly instead of flooding the model's context.
fn checked_node_count(node: &StateNode) -> Result<usize, String> {
    let count = count_nodes(node);
    if count > MAX_NODES {
        return Err(format!(
            "computer_snapshot: {count} elements exceed the {MAX_NODES}-node budget; \
             narrow the snapshot with `selector` or lower `max_depth`"
        ));
    }
    Ok(count)
}

fn count_nodes(node: &StateNode) -> usize {
    let mut total = 1;
    for child in &node.children {
        total += count_nodes(child);
    }
    total
}
