//! Recent observations owned by one computer session.

mod image;

use std::{
    collections::VecDeque,
    sync::{
        Arc, Mutex, OnceLock,
        atomic::{AtomicU64, Ordering},
    },
    time::{Duration, SystemTime},
};

use xa11y::{App, AppExt, Element, ElementData, Locator, Role};

use super::types::{ObservedElement, ObservedPoint, SurfaceKind};

pub(super) use image::{Capture, PixelFailure, contains};

const MAX_OBSERVATIONS: usize = 12;
const MAX_IMAGE_BYTES: usize = 48 * 1024 * 1024;
const MAX_ANCESTORS: usize = 32;
const MAX_CONTEXT_NODES: usize = 384;
const MAX_CONTEXT_DEPTH: usize = 6;

/// Clone only the session handle when moving a tool call to the blocking pool.
#[derive(Clone, Default)]
pub(super) struct Observations(Arc<Mutex<VecDeque<(String, Arc<Observation>)>>>);

enum Observation {
    Tree(Vec<TreeTarget>),
    Image(Capture),
}

impl Observations {
    pub(super) fn tree(&self, tree: TreeCapture) -> Option<String> {
        tree.targets
            .iter()
            .any(|target| target.exposed)
            .then(|| self.insert(Observation::Tree(tree.targets)))
    }

    pub(super) fn image(&self, image: Capture) -> Option<String> {
        (image.bytes() <= MAX_IMAGE_BYTES).then(|| self.insert(Observation::Image(image)))
    }

    fn insert(&self, observation: Observation) -> String {
        static NEXT: OnceLock<AtomicU64> = OnceLock::new();
        let next = NEXT.get_or_init(|| {
            let now = SystemTime::now()
                .duration_since(SystemTime::UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos() as u64;
            AtomicU64::new(now ^ u64::from(std::process::id()))
        });
        let id = format!("o{:x}", next.fetch_add(1, Ordering::Relaxed));
        let mut entries = self.0.lock().unwrap_or_else(|error| error.into_inner());
        entries.push_back((id.clone(), Arc::new(observation)));
        while entries.len() > MAX_OBSERVATIONS
            || entries
                .iter()
                .map(|(_, item)| item.image_bytes())
                .sum::<usize>()
                > MAX_IMAGE_BYTES
        {
            entries.pop_front();
        }
        id
    }

    fn get(&self, id: &str) -> Result<Arc<Observation>, String> {
        self.0
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .iter()
            .find(|(key, _)| key == id)
            .map(|(_, item)| item.clone())
            .ok_or_else(|| "observation expired or belongs to another computer session. Take a fresh snapshot or screenshot.".into())
    }

    pub(super) fn element(
        &self,
        target: &ObservedElement,
        for_pointer: bool,
    ) -> Result<(Element, Element), String> {
        let bound = self.bound(target)?;
        let frame = bound.frame().resolve()?;
        let target = bound.find(&frame)?.ok_or_else(|| bound.missing())?;
        if for_pointer {
            bound.frame().check_pointer_scope(&frame)?;
        }
        Ok((target, frame))
    }

    pub(super) fn bound(&self, target: &ObservedElement) -> Result<BoundTarget, String> {
        let observation = self.get(&target.observation_id)?;
        let Observation::Tree(targets) = observation.as_ref() else {
            return Err("use image_x and image_y with a plain screenshot observation.".into());
        };
        let element = target
            .element_id
            .checked_sub(1)
            .and_then(|index| targets.get(index as usize))
            .filter(|target| target.exposed)
            .ok_or(
                "element ID is absent from that observation. Use an ID from the same snapshot.",
            )?;
        let unique_in_observation = element.covered_window
            && targets
                .iter()
                .filter(|other| {
                    Arc::ptr_eq(&element.frame, &other.frame)
                        && element.identity.label == other.identity.label
                        && element.ancestors == other.ancestors
                })
                .take(2)
                .count()
                == 1;
        Ok(BoundTarget {
            target: element.clone(),
            unique_in_observation,
        })
    }

    pub(super) fn retry_image(
        &self,
        target: &ObservedPoint,
        shot: xa11y::Screenshot,
        window: &Element,
    ) -> Option<String> {
        let observation = self.get(&target.observation_id).ok()?;
        let Observation::Image(image) = observation.as_ref() else {
            return None;
        };
        let frame = Frame::new(image.scope().clone(), window)?;
        self.image(Capture::new(frame, window.bounds, shot, None)?)
    }

    pub(super) fn point(&self, target: &ObservedPoint) -> Result<xa11y::Point, PixelFailure> {
        let observation = self.get(&target.observation_id)?;
        let Observation::Image(image) = observation.as_ref() else {
            return Err("use an element ID with an accessibility observation.".into());
        };
        image.resolve(target)
    }
}

impl Observation {
    fn image_bytes(&self) -> usize {
        match self {
            Self::Tree(_) => 0,
            Self::Image(capture) => capture.bytes(),
        }
    }
}

#[derive(Clone)]
pub(super) enum Scope {
    App {
        pid: u32,
        name: String,
        root: Element,
    },
    Surface(SurfaceKind),
}

impl PartialEq for Scope {
    fn eq(&self, other: &Self) -> bool {
        match (self, other) {
            (
                Self::App { pid, name, .. },
                Self::App {
                    pid: other_pid,
                    name: other_name,
                    ..
                },
            ) => pid == other_pid && name == other_name,
            (Self::Surface(kind), Self::Surface(other)) => kind == other,
            _ => false,
        }
    }
}

impl Eq for Scope {}

impl Scope {
    pub(super) fn app(app: &App) -> Option<Self> {
        Some(Self::App {
            pid: app.pid?,
            name: app.name.clone(),
            root: app.as_element(),
        })
    }

    pub(super) fn windows(&self) -> Result<Vec<Element>, String> {
        match self {
            Self::App { root, .. } => App::windows_with(root.provider().clone(), root.data())
                .map_err(|error| format!("read windows for the observation: {error}")),
            Self::Surface(kind) => super::surface::resolve(*kind, Duration::ZERO)
                .map(|surface| vec![surface.as_element()]),
        }
    }
}

fn window_in_path<'a>(path: &'a [Element], windows: &[Identity]) -> Option<&'a Element> {
    path.iter().rev().find(|element| {
        is_window(element.role)
            && windows
                .iter()
                .any(|window| window.same_object(element.data()))
    })
}

fn is_window(role: Role) -> bool {
    matches!(role, Role::Window | Role::Dialog)
}

pub(super) fn parents(element: &Element) -> Vec<Element> {
    let mut path = Vec::new();
    let mut cursor = element.clone();
    while path.len() < MAX_ANCESTORS && cursor.role != Role::Application {
        let Ok(Some(parent)) = cursor.parent() else {
            break;
        };
        path.push(parent.clone());
        cursor = parent;
    }
    path.reverse();
    path
}

pub(super) fn actionable(data: &ElementData) -> bool {
    data.states.visible
        && (!data.actions.is_empty()
            || data.states.editable
            || matches!(
                data.role,
                Role::Button
                    | Role::CheckBox
                    | Role::Switch
                    | Role::RadioButton
                    | Role::Tab
                    | Role::Link
                    | Role::MenuItem
                    | Role::ListItem
                    | Role::TreeItem
                    | Role::TextField
                    | Role::TextArea
                    | Role::ComboBox
                    | Role::Slider
                    | Role::SpinButton
            ))
}

#[derive(Clone, PartialEq, Eq)]
struct Label {
    role: Role,
    name: Option<String>,
}

impl From<&ElementData> for Label {
    fn from(data: &ElementData) -> Self {
        Self {
            role: data.role,
            name: data.name.clone().filter(|name| !name.is_empty()),
        }
    }
}

#[derive(Clone)]
struct Identity {
    label: Label,
    pid: Option<u32>,
    handle: u64,
    stable_id: Option<String>,
    bus_name: Option<String>,
}

impl Identity {
    fn new(data: &ElementData) -> Self {
        Self {
            label: data.into(),
            pid: data.pid,
            handle: data.handle,
            stable_id: data.stable_id.clone(),
            bus_name: data
                .raw
                .get("bus_name")
                .and_then(|value| value.as_str())
                .map(str::to_owned),
        }
    }

    fn same_object(&self, data: &ElementData) -> bool {
        self.pid == data.pid && self.label == data.into() && self.same_identifier(data)
    }

    fn same_identifier(&self, data: &ElementData) -> bool {
        match (&self.stable_id, &data.stable_id) {
            (Some(a), Some(b)) => {
                a == b
                    && self.bus_name.as_deref()
                        == data.raw.get("bus_name").and_then(|value| value.as_str())
            }
            (None, None) => self.handle != 0 && self.handle == data.handle,
            _ => false,
        }
    }
}

/// Identity plus the labels that distinguish the current document or record
/// inside a window. Geometry and editable values may change independently.
#[derive(Clone)]
pub(super) struct Frame {
    scope: Scope,
    identity: Identity,
    context: Vec<Identity>,
}

impl Frame {
    pub(super) fn foreground() -> Option<(Self, Element)> {
        let app = App::foreground(Duration::ZERO).ok()?;
        let windows: Vec<_> = app
            .windows()
            .ok()?
            .into_iter()
            .filter(|window| window.states.visible)
            .collect();
        let window = if let [only] = windows.as_slice() {
            only
        } else {
            let mut active = windows.iter().filter(|window| window.states.active);
            let window = active.next()?;
            if active.next().is_some() {
                return None;
            }
            window
        };
        Some((Self::new(Scope::app(&app)?, window)?, window.clone()))
    }

    pub(super) fn new(scope: Scope, window: &Element) -> Option<Self> {
        let identity = Identity::new(window.data());
        // The macOS backend allocates a new handle on each read. Only an
        // AXIdentifier is usable across separate observations and actions.
        if identity.stable_id.is_none() && (cfg!(target_os = "macos") || identity.handle == 0) {
            return None;
        }
        Some(Self {
            scope,
            identity,
            context: context(window).ok()?,
        })
    }

    pub(super) fn for_element(scope: Scope, element: &Element) -> Option<(Self, Element)> {
        let mut path = parents(element);
        path.push(element.clone());
        let frame = match &scope {
            Scope::App { .. } => {
                let windows = scope
                    .windows()
                    .ok()?
                    .iter()
                    .map(|window| Identity::new(window.data()))
                    .collect::<Vec<_>>();
                window_in_path(&path, &windows)?
            }
            Scope::Surface(_) => element,
        }
        .clone();
        Some((Self::new(scope, &frame)?, frame))
    }

    fn live_window(&self) -> Result<Element, String> {
        self.current_window(false)
    }

    fn current_window(&self, read_only: bool) -> Result<Element, String> {
        self.find_window(read_only)?.ok_or_else(|| {
            "the observed window or surface changed. Take a fresh observation.".into()
        })
    }

    fn find_window(&self, read_only: bool) -> Result<Option<Element>, String> {
        let windows = self.scope.windows()?;
        let mut matches = windows
            .iter()
            .filter(|window| self.identity.same_object(window.data()));
        let Some(window) = matches.next() else {
            if windows.iter().any(|window| {
                window.pid == self.identity.pid && self.identity.same_identifier(window.data())
            }) {
                return Err(
                    "the observed window changed identity or title. Take a fresh observation."
                        .into(),
                );
            }
            return Ok(None);
        };
        if matches.next().is_some() {
            return Err(
                "several windows match the observation. Take a window-scoped observation.".into(),
            );
        }
        if !window.states.visible
            || (!read_only
                && windows.iter().any(|other| {
                    other.states.visible
                        && other.states.modal
                        && !self.identity.same_object(other.data())
                }))
        {
            return Err(
                "the observed window is hidden or another modal is open. Take a fresh observation."
                    .into(),
            );
        }
        Ok(Some(window.clone()))
    }

    pub(super) fn check_context(
        &self,
        window: &Element,
        expected_changes: &[Element],
    ) -> Result<(), String> {
        let is_expected = |identity: &Identity| {
            expected_changes.iter().any(|element| {
                identity.pid == element.pid && identity.same_identifier(element.data())
            })
        };
        let current = context(window)?;
        let before: Vec<_> = self
            .context
            .iter()
            .filter(|identity| !is_expected(identity))
            .map(|identity| &identity.label)
            .collect();
        let after: Vec<_> = current
            .iter()
            .filter(|identity| !is_expected(identity))
            .map(|identity| &identity.label)
            .collect();
        if after != before {
            let changed = after
                .iter()
                .find(|label| !before.contains(label))
                .or_else(|| before.iter().find(|label| !after.contains(label)));
            let detail = changed
                .map(|label| {
                    format!(
                        " near {} {:?}",
                        label.role,
                        label.name.as_deref().unwrap_or("")
                    )
                })
                .unwrap_or_default();
            return Err(format!(
                "the observed window context changed{detail}. Take a fresh observation."
            ));
        }
        Ok(())
    }

    pub(super) fn resolve(&self) -> Result<Element, String> {
        self.resolve_optional()?.ok_or_else(|| {
            "the observed window or surface changed. Take a fresh observation.".into()
        })
    }

    pub(super) fn resolve_optional(&self) -> Result<Option<Element>, String> {
        let window = self.find_window(false)?;
        if let Some(window) = &window {
            self.check_context(window, &[])?;
        }
        Ok(window)
    }

    pub(super) fn read(&self) -> Result<Option<Element>, String> {
        self.find_window(true)
    }

    pub(super) fn can_disappear(&self) -> bool {
        matches!(self.scope, Scope::App { .. }) && self.identity.label.role == Role::Dialog
    }

    pub(super) fn is_visible(&self, windows: &[Element]) -> bool {
        windows.iter().any(|window| {
            window.states.visible
                && window.pid == self.identity.pid
                && self.identity.same_identifier(window.data())
        })
    }

    pub(super) fn refresh(&self) -> Option<Element> {
        self.current_window(true).ok()
    }

    pub(super) fn scope(&self) -> &Scope {
        &self.scope
    }

    pub(super) fn subscribe(&self) -> Option<xa11y::Subscription> {
        let Scope::App { pid, .. } = self.scope else {
            return None;
        };
        App::by_pid(pid, Duration::ZERO).ok()?.subscribe().ok()
    }

    pub(super) fn check_pointer_scope(&self, window: &Element) -> Result<(), String> {
        if let Scope::App { pid, .. } = self.scope {
            let foreground = App::foreground(Duration::ZERO)
                .map_err(|_| "the foreground application could not be verified.")?;
            if foreground.pid != Some(pid) {
                return Err("the observed application is no longer in the foreground.".into());
            }
            if !window.states.active
                && self
                    .scope
                    .windows()?
                    .iter()
                    .any(|other| other.states.visible && !self.identity.same_object(other.data()))
            {
                return Err("the observed window is not the active window.".into());
            }
        }
        Ok(())
    }
}

fn context(frame: &Element) -> Result<Vec<Identity>, String> {
    let mut context = Vec::new();
    let mut queue = VecDeque::from([(frame.clone(), 0)]);
    let mut visited = 0;
    while let Some((element, depth)) = queue.pop_front() {
        if !element.states.visible {
            continue;
        }
        visited += 1;
        if visited > MAX_CONTEXT_NODES {
            break;
        }
        if depth > 0
            && (is_window(element.role)
                || matches!(element.role, Role::WebArea | Role::Heading)
                || (element.states.selected
                    && matches!(
                        element.role,
                        Role::Tab | Role::TreeItem | Role::ListItem | Role::TableRow
                    ))
                || (depth <= 3 && element.role == Role::StaticText && !element.states.editable))
        {
            let label = Label::from(element.data());
            if label.name.is_some() || is_window(label.role) {
                context.push(Identity::new(element.data()));
            }
        }
        if depth < MAX_CONTEXT_DEPTH && visited + queue.len() < MAX_CONTEXT_NODES {
            let children = element
                .children()
                .map_err(|error| format!("read observed window context: {error}"))?;
            queue.extend(
                children
                    .into_iter()
                    .take(MAX_CONTEXT_NODES - visited - queue.len())
                    .map(|child| (child, depth + 1)),
            );
        }
    }
    Ok(context)
}

pub(super) struct TreeCapture {
    scope: Scope,
    root: Element,
    windows: Vec<Identity>,
    frames: Vec<Arc<Frame>>,
    targets: Vec<TreeTarget>,
    coverage: Option<Identity>,
}

impl TreeCapture {
    pub(super) fn new(scope: Scope, root: &Element) -> Self {
        let windows = if matches!(scope, Scope::App { .. }) {
            App::windows_with(root.provider().clone(), root.data())
                .unwrap_or_default()
                .iter()
                .map(|window| Identity::new(window.data()))
                .collect()
        } else {
            Vec::new()
        };
        Self {
            scope,
            root: root.clone(),
            windows,
            frames: Vec::new(),
            targets: Vec::new(),
            coverage: None,
        }
    }

    pub(super) fn for_window(scope: Scope, window: &Element) -> Self {
        Self {
            scope,
            root: window.clone(),
            windows: vec![Identity::new(window.data())],
            frames: Vec::new(),
            targets: Vec::new(),
            coverage: None,
        }
    }

    pub(super) fn covering(mut self, root: &Element) -> Self {
        self.coverage = Some(Identity::new(root.data()));
        self
    }

    pub(super) fn record(&mut self, path: &[Element], exposed: bool) -> Option<u32> {
        let target = path.last()?;
        let anchor = match self.scope {
            Scope::App { .. } => window_in_path(path, &self.windows)?,
            Scope::Surface(_) => &self.root,
        };
        let covered_window = self.coverage.as_ref().is_some_and(|coverage| {
            coverage.label.role == Role::Application || coverage.same_object(anchor.data())
        });
        if !covered_window && !exposed {
            return None;
        }
        let frame = if let Some(existing) = self
            .frames
            .iter()
            .find(|frame| frame.identity.same_object(anchor.data()))
        {
            existing.clone()
        } else {
            let frame = Arc::new(Frame::new(self.scope.clone(), anchor)?);
            self.frames.push(frame.clone());
            frame
        };
        let ancestors = ancestors_between(path.iter().rev().skip(1), &frame.identity);
        self.targets.push(TreeTarget {
            frame,
            identity: Identity::new(target.data()),
            ancestors,
            exposed,
            covered_window,
        });
        exposed
            .then(|| u32::try_from(self.targets.len()).ok())
            .flatten()
    }
}

pub(super) struct BoundTarget {
    target: TreeTarget,
    unique_in_observation: bool,
}

impl BoundTarget {
    pub(super) fn frame(&self) -> &Arc<Frame> {
        &self.target.frame
    }

    pub(super) fn find(&self, window: &Element) -> Result<Option<Element>, String> {
        self.target.find(window, self.unique_in_observation)
    }

    pub(super) fn missing(&self) -> String {
        format!(
            "the observed {} {:?} has 0 matching targets in its original context. Take a fresh snapshot.",
            self.target.identity.label.role,
            self.target.identity.label.name.as_deref().unwrap_or("")
        )
    }

    /// Re-read the closest unambiguous ancestor from the observation.
    pub(super) fn subtree(&self, window: &Element) -> Element {
        let mut root = window.clone();
        for label in self.target.ancestors.iter().rev() {
            let Ok(children) = root.children() else { break };
            let mut matches = children
                .into_iter()
                .filter(|child| *label == child.data().into());
            let Some(next) = matches.next() else { break };
            if matches.next().is_some() {
                break;
            }
            root = next;
        }
        root
    }

    pub(super) fn find_in_subtree(&self, window: &Element) -> Result<Option<Element>, String> {
        let root = self.subtree(window);
        self.target
            .find_below(window, &root, self.unique_in_observation)
    }
}

#[derive(Clone)]
struct TreeTarget {
    frame: Arc<Frame>,
    identity: Identity,
    ancestors: Vec<Label>,
    exposed: bool,
    covered_window: bool,
}

impl TreeTarget {
    fn find(
        &self,
        frame: &Element,
        unique_in_observation: bool,
    ) -> Result<Option<Element>, String> {
        self.find_below(frame, frame, unique_in_observation)
    }

    fn find_below(
        &self,
        frame: &Element,
        root: &Element,
        unique_in_observation: bool,
    ) -> Result<Option<Element>, String> {
        if self.frame.identity.same_object(frame.data()) && self.identity.same_object(frame.data())
        {
            return Ok(Some(frame.clone()));
        }
        let locator = Locator::new(
            root.provider().clone(),
            Some(root.data().clone()),
            self.identity.label.role.to_snake_case(),
        );
        let candidates = locator
            .elements()
            .map_err(|error| format!("resolve observed element: {error}"))?;
        let mut matches = Vec::new();
        let mut alternatives = Vec::new();
        for element in candidates {
            if self.identity.label != element.data().into() {
                continue;
            }
            let path = parents(&element);
            let ancestry = ancestors_between(path.iter().rev(), &self.frame.identity);
            if alternatives.len() < 4 {
                let container = ancestry.iter().find_map(|label| label.name.as_deref());
                let hint = match (container, element.stable_id.as_deref()) {
                    (Some(name), Some(id)) => format!("in {name:?} (stable_id={id:?})"),
                    (Some(name), None) => format!("in {name:?}"),
                    (None, Some(id)) => format!("stable_id={id:?}"),
                    (None, None) => "unlabelled container".to_string(),
                };
                alternatives.push(hint);
            }
            if path
                .iter()
                .any(|parent| self.frame.identity.same_object(parent.data()))
                && ancestry == self.ancestors
            {
                matches.push(element);
            }
        }
        let original: Vec<_> = matches
            .iter()
            .filter(|element| self.identity.same_object(element.data()))
            .collect();
        if let [element] = original.as_slice() {
            return Ok(Some((**element).clone()));
        }
        if unique_in_observation && let [element] = matches.as_slice() {
            return Ok(Some(element.clone()));
        }

        if matches.is_empty() && alternatives.is_empty() {
            return Ok(None);
        }
        let alternatives = if alternatives.is_empty() {
            String::new()
        } else {
            format!(
                " Same-named elements in the current window: {}.",
                alternatives.join(", ")
            )
        };
        Err(format!(
            "the observed {} {:?} has {} matching targets in its original context.{alternatives} Take a fresh snapshot and choose a unique element.",
            self.identity.label.role,
            self.identity.label.name.as_deref().unwrap_or(""),
            matches.len()
        ))
    }
}

fn ancestors_between<'a>(
    ancestors: impl Iterator<Item = &'a Element>,
    frame: &Identity,
) -> Vec<Label> {
    ancestors
        .take_while(|element| !frame.same_object(element.data()))
        .map(|element| element.data().into())
        .collect()
}

#[cfg(test)]
mod identity_tests {
    use super::*;

    #[test]
    fn atspi_object_paths_are_scoped_to_the_bus_name() {
        let node = |bus: &str| {
            let mut data = ElementData::for_role(Role::Window);
            data.name = Some("Editor".into());
            data.pid = Some(42);
            data.stable_id = Some("/org/a11y/atspi/accessible/1".into());
            data.raw.insert("bus_name".into(), serde_json::json!(bus));
            data
        };
        let first = node(":1.20");
        let identity = Identity::new(&first);
        assert!(identity.same_object(&node(":1.20")));
        assert!(!identity.same_object(&node(":1.21")));
    }
}
