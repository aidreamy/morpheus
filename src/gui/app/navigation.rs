use gpui::NavigationDirection;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Page {
    Chat,
    Router,
    Providers,
    Download,
    Settings,
    Integrations,
    Tools,
    Issues,
}

#[derive(Default)]
pub(super) struct History {
    // The chat is the implicit first entry. Only auxiliary pages need storage.
    pages: Vec<Page>,
    cursor: usize,
}

impl History {
    pub(super) fn open(&mut self, page: Page) {
        if self.current() != page {
            self.pages.truncate(self.cursor);
            self.pages.push(page);
            self.cursor += 1;
        }
    }

    pub(super) fn can_step(&self, direction: NavigationDirection) -> bool {
        match direction {
            NavigationDirection::Back => self.cursor > 0,
            NavigationDirection::Forward => self.cursor < self.pages.len(),
        }
    }

    pub(super) fn step(&mut self, direction: NavigationDirection) -> Option<Page> {
        if !self.can_step(direction) {
            return None;
        }
        match direction {
            NavigationDirection::Back => self.cursor -= 1,
            NavigationDirection::Forward => self.cursor += 1,
        }
        Some(self.current())
    }

    pub(super) fn return_to_chat(&mut self) {
        self.cursor = 0;
    }

    fn current(&self) -> Page {
        if self.cursor == 0 {
            Page::Chat
        } else {
            self.pages[self.cursor - 1]
        }
    }
}
