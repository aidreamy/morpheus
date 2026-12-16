//! Coordinates into the session's messages. Rebuilt on history replacement,
//! then maintained at tool-call boundaries instead of scanning the transcript.
use std::collections::{BTreeSet, HashMap};

use morpheus::types::{Message, Part, ToolPart, ToolStatus};

use super::{right_panel::todo, tool_render};

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(super) struct Location(pub(super) usize, usize);

impl Location {
    pub(super) fn get(self, messages: &[Message]) -> &ToolPart {
        let Part::Tool(tool) = &messages[self.0].parts[self.1] else {
            unreachable!("indexed part must be a tool");
        };
        tool
    }

    pub(super) fn get_mut(self, messages: &mut [Message]) -> &mut ToolPart {
        let Part::Tool(tool) = &mut messages[self.0].parts[self.1] else {
            unreachable!("indexed part must be a tool");
        };
        tool
    }
}

#[derive(Default)]
pub(super) struct ToolIndex {
    running: BTreeSet<Location>,
    bash: Vec<Location>,
    bash_by_message: HashMap<String, Location>,
    latest_todo: Option<Location>,
}

impl ToolIndex {
    pub(super) fn new(messages: &[Message]) -> Self {
        let mut index = Self::default();
        for (message, entry) in messages.iter().enumerate() {
            index.add_message(message, entry);
        }
        index
    }

    pub(super) fn add_message(&mut self, index: usize, message: &Message) {
        for (part, item) in message.parts.iter().enumerate() {
            let Part::Tool(tool) = item else { continue };
            let location = Location(index, part);
            if tool.status == ToolStatus::Running {
                self.running.insert(location);
            }
            if tool_render::is_bash(&tool.tool) {
                self.bash.push(location);
                self.bash_by_message.insert(message.id.clone(), location);
            }
            if tool.tool == tool_render::TODO && todo::is_snapshot(tool) {
                self.latest_todo = Some(location);
            }
        }
    }

    pub(super) fn running(&self) -> impl DoubleEndedIterator<Item = Location> + '_ {
        self.running.iter().copied().rev()
    }

    pub(super) fn find_running(
        &self,
        messages: &[Message],
        call_ref: Option<&str>,
        name: Option<&str>,
    ) -> Option<Location> {
        self.running().find(|location| {
            let part = location.get(messages);
            call_ref.is_none_or(|id| part.tool_call_id.as_deref() == Some(id))
                && name.is_none_or(|name| part.tool == name)
        })
    }

    pub(super) fn complete(&mut self, location: Location, tool: &ToolPart) {
        self.running.remove(&location);
        if tool.tool == tool_render::TODO && todo::is_snapshot(tool) {
            self.latest_todo = Some(
                self.latest_todo
                    .map_or(location, |latest| latest.max(location)),
            );
        }
    }

    pub(super) fn interrupt(&mut self, messages: &mut [Message], reason: &str) {
        for location in std::mem::take(&mut self.running) {
            location.get_mut(messages).status = ToolStatus::Failed(reason.to_owned());
        }
    }

    pub(super) fn has_bash(&self) -> bool {
        !self.bash.is_empty()
    }

    pub(super) fn bash_count(&self) -> usize {
        self.bash.len()
    }

    pub(super) fn bash_at<'a>(
        &self,
        row: usize,
        messages: &'a [Message],
    ) -> (&'a str, &'a ToolPart) {
        let location = self.bash[row];
        (&messages[location.0].id, location.get(messages))
    }

    pub(super) fn selected_bash<'a>(
        &self,
        selection: Option<&str>,
        messages: &'a [Message],
    ) -> Option<(&'a str, &'a ToolPart)> {
        let location = selection
            .and_then(|id| self.bash_by_message.get(id))
            .or_else(|| self.bash.last())
            .copied()?;
        Some((&messages[location.0].id, location.get(messages)))
    }

    pub(super) fn latest_todo<'a>(&self, messages: &'a [Message]) -> Option<&'a ToolPart> {
        self.latest_todo.map(|location| location.get(messages))
    }
}
