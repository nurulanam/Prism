//! Prism tab model and session persistence.
//!
//! Pure model: the host owns the webviews, this owns the order, titles,
//! grouping and the JSON session file (~/.local/share/<id>/session.json)
//! that makes restore instant and lossless.

use serde::{Deserialize, Serialize};

/// One tab. `url` is the last committed URL, `title` the last known title.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Tab {
    pub id: u64,
    pub url: String,
    #[serde(default)]
    pub title: String,
    #[serde(default)]
    pub pinned: bool,
    /// Tab group name, if any (spec §7.3: named, coloured groups).
    #[serde(default)]
    pub group: Option<String>,
    /// How many navigations this tab has made, for optimistic back/forward.
    #[serde(default)]
    pub visits: u32,
}

/// The tab strip state: ordered tabs plus the active one.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct TabModel {
    tabs: Vec<Tab>,
    active: Option<u64>,
    next_id: u64,
}

impl TabModel {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn tabs(&self) -> &[Tab] {
        &self.tabs
    }

    pub fn active_id(&self) -> Option<u64> {
        self.active
    }

    pub fn active(&self) -> Option<&Tab> {
        self.active.and_then(|id| self.tab(id))
    }

    pub fn tab(&self, id: u64) -> Option<&Tab> {
        self.tabs.iter().find(|t| t.id == id)
    }

    fn tab_mut(&mut self, id: u64) -> Option<&mut Tab> {
        self.tabs.iter_mut().find(|t| t.id == id)
    }

    /// Opens a tab after `after` (or at the end), and activates it — the
    /// browser behaviour users expect from a "new tab" click.
    pub fn open(&mut self, url: impl Into<String>, after: Option<u64>) -> u64 {
        let id = self.next_id;
        self.next_id += 1;
        let tab = Tab {
            id,
            url: url.into(),
            title: String::new(),
            pinned: false,
            group: None,
            visits: 0,
        };
        let position = after
            .and_then(|a| self.tabs.iter().position(|t| t.id == a))
            .map(|p| p + 1)
            .unwrap_or(self.tabs.len());
        self.tabs.insert(position, tab);
        self.active = Some(id);
        id
    }

    /// Closes a tab and activates its neighbour (left, else right, else none).
    /// Returns the newly active tab, if any.
    pub fn close(&mut self, id: u64) -> Option<u64> {
        let position = self.tabs.iter().position(|t| t.id == id)?;
        self.tabs.remove(position);
        if self.active == Some(id) {
            let neighbour = position
                .checked_sub(1)
                .or(if self.tabs.is_empty() { None } else { Some(0) });
            self.active = neighbour.and_then(|p| self.tabs.get(p)).map(|t| t.id);
        }
        self.active
    }

    /// Activates a tab; pinned tabs sort to the front on next `reorder`.
    pub fn activate(&mut self, id: u64) -> bool {
        if self.tab(id).is_none() {
            return false;
        }
        self.active = Some(id);
        true
    }

    /// Reorders: pinned tabs first, then insertion order.
    pub fn reorder(&mut self) {
        let pinned: Vec<Tab> = self.tabs.iter().filter(|t| t.pinned).cloned().collect();
        let rest: Vec<Tab> = self.tabs.iter().filter(|t| !t.pinned).cloned().collect();
        self.tabs = pinned.into_iter().chain(rest).collect();
    }

    /// Pins or unpins a tab. Pinning moves it to the front of the strip —
    /// the newest pin leads the pinned section (Chrome-like) — then a
    /// stable pass keeps every pinned tab before unpinned ones.
    pub fn set_pinned(&mut self, id: u64, pinned: bool) {
        if let Some(tab) = self.tab_mut(id) {
            tab.pinned = pinned;
        }
        if pinned {
            if let Some(position) = self.tabs.iter().position(|t| t.id == id) {
                let tab = self.tabs.remove(position);
                self.tabs.insert(0, tab);
            }
        }
        self.reorder();
    }

    pub fn set_title(&mut self, id: u64, title: impl Into<String>) {
        if let Some(tab) = self.tab_mut(id) {
            tab.title = title.into();
        }
    }

    /// Commits a navigation: updates the URL and counts the visit.
    pub fn commit_url(&mut self, id: u64, url: impl Into<String>) {
        if let Some(tab) = self.tab_mut(id) {
            tab.url = url.into();
            tab.visits += 1;
        }
    }

    pub fn set_group(&mut self, id: u64, group: Option<String>) {
        if let Some(tab) = self.tab_mut(id) {
            tab.group = group;
        }
    }

    /// Serializes the session (the host writes it atomically).
    pub fn to_session_json(&self) -> String {
        serde_json::to_string(self).unwrap_or_else(|_| "{}".into())
    }

    /// Restores a session. Unknown/corrupt files restore an empty model:
    /// a broken session file must never keep the browser from starting.
    pub fn from_session_json(json: &str) -> Self {
        serde_json::from_str(json).unwrap_or_default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn open_activates_and_places_after() {
        let mut model = TabModel::new();
        let a = model.open("https://example.org", None);
        let b = model.open("https://prism.example", None);
        let c = model.open("prism://localhost/newtab", Some(a));
        assert_eq!(model.active_id(), Some(c));
        assert_eq!(model.tabs().len(), 3);
        assert_eq!(model.tabs()[1].id, c);
        let _ = (b,);
    }

    #[test]
    fn close_activates_a_neighbour() {
        let mut model = TabModel::new();
        let a = model.open("https://a.example", None);
        let b = model.open("https://b.example", None);
        let c = model.open("https://c.example", None);
        // Active is c; closing c activates b (left neighbour).
        assert_eq!(model.close(c), Some(b));
        assert_eq!(model.active_id(), Some(b));
        // Closing b activates a.
        assert_eq!(model.close(b), Some(a));
        assert_eq!(model.active_id(), Some(a));
        // Closing the last tab leaves none active.
        assert_eq!(model.close(a), None);
        assert!(model.tabs().is_empty());
    }

    #[test]
    fn pinned_tabs_sort_front() {
        let mut model = TabModel::new();
        let a = model.open("https://a.example", None);
        let b = model.open("https://b.example", None);
        let c = model.open("https://c.example", None);
        model.set_pinned(c, true);
        assert_eq!(model.tabs()[0].id, c);
        model.set_pinned(a, true);
        assert_eq!(model.tabs()[0].id, a);
        assert_eq!(model.tabs()[1].id, c);
        let _ = b;
    }

    #[test]
    fn navigations_commit_and_count() {
        let mut model = TabModel::new();
        let a = model.open("prism://localhost/newtab", None);
        model.commit_url(a, "https://example.org");
        model.commit_url(a, "https://example.org/next");
        assert_eq!(model.tab(a).unwrap().url, "https://example.org/next");
        assert_eq!(model.tab(a).unwrap().visits, 2);
        model.set_title(a, "Example");
        assert_eq!(model.tab(a).unwrap().title, "Example");
    }

    #[test]
    fn session_roundtrip_and_bad_input() {
        let mut model = TabModel::new();
        let a = model.open("https://example.org", None);
        model.set_title(a, "Example");
        let json = model.to_session_json();
        let restored = TabModel::from_session_json(&json);
        assert_eq!(restored.tabs(), model.tabs());
        // Corrupt input: empty model, never a panic.
        let broken = TabModel::from_session_json("{not json");
        assert!(broken.tabs().is_empty());
        assert_eq!(broken.active_id(), None);
    }
}
