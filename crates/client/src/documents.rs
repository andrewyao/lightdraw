//! The documents this browser has opened: an index kept in localStorage.
//! Only the id, a local name, where the contents live, and when it was last
//! opened are kept here.

use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Entry {
    pub id: String,
    /// This browser's name for the document. Empty until named.
    pub name: String,
    /// When it was last opened, in ms since the epoch.
    pub opened: f64,
    /// Lists saved before documents could live in the browser hold only
    /// server documents.
    #[serde(default)]
    pub home: Home,
    /// What this browser's copy was doing when last seen, so reopening
    /// resumes it.
    #[serde(default)]
    pub remembered: Remembered,
}

/// The parts of a browser copy's state that outlive the tab.
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Remembered {
    /// The holder invited: a tab that opens the copy listens for guests.
    pub inviting: bool,
    /// The copy was edited while no room was live. Joining a room it did
    /// not seed first keeps it aside as a new document.
    pub edited_alone: bool,
}

/// Where a document's contents live, as far as this browser knows.
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum Home {
    /// This browser holds a copy in IndexedDB. It opens with no server, and
    /// this browser may invite others to it.
    Browser,
    /// Listed before documents could live in the browser: the server held
    /// it. On its next session this browser starts keeping a copy.
    #[default]
    Server,
    /// Opened from a link. This browser keeps nothing while others are in
    /// the room; left alone, it keeps a copy and becomes `Browser`.
    Guest,
}

impl Entry {
    /// The name, or the id when unnamed.
    pub fn label(&self) -> &str {
        if self.name.is_empty() {
            &self.id
        } else {
            &self.name
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Documents(Vec<Entry>);

impl Documents {
    /// Unreadable text means an empty list.
    pub fn from_ron(text: &str) -> Documents {
        ron::from_str(text).unwrap_or_default()
    }

    pub fn to_ron(&self) -> String {
        ron::to_string(self).expect("documents serialize")
    }

    pub fn get(&self, id: &str) -> Option<&Entry> {
        self.0.iter().find(|e| e.id == id)
    }

    /// Where `id` lives. An id this browser has not seen came from a link.
    pub fn home(&self, id: &str) -> Home {
        self.get(id).map_or(Home::Guest, |e| e.home)
    }

    /// Marks `id` opened at `now`, adding it unnamed as a guest document if
    /// it is new.
    pub fn open(&mut self, id: &str, now: f64) {
        match self.0.iter_mut().find(|e| e.id == id) {
            Some(e) => e.opened = now,
            None => self.0.push(Entry {
                id: id.into(),
                name: String::new(),
                opened: now,
                home: Home::Guest,
                remembered: Remembered::default(),
            }),
        }
    }

    /// Records that this browser now holds a copy of `id`.
    pub fn keep(&mut self, id: &str) {
        if let Some(e) = self.0.iter_mut().find(|e| e.id == id) {
            e.home = Home::Browser;
        }
    }

    /// Adds a new document that lives in this browser.
    pub fn create(&mut self, id: &str, name: &str, now: f64) {
        self.forget(id);
        self.0.push(Entry {
            id: id.into(),
            name: name.trim().into(),
            opened: now,
            home: Home::Browser,
            remembered: Remembered::default(),
        });
    }

    /// What `id`'s copy was doing when last seen. Nothing for an unlisted id.
    pub fn remembered(&self, id: &str) -> Remembered {
        self.get(id)
            .map_or_else(Remembered::default, |e| e.remembered)
    }

    pub fn remember(&mut self, id: &str, r: Remembered) {
        if let Some(e) = self.0.iter_mut().find(|e| e.id == id) {
            e.remembered = r;
        }
    }

    pub fn rename(&mut self, id: &str, name: &str) {
        if let Some(e) = self.0.iter_mut().find(|e| e.id == id) {
            e.name = name.trim().into();
        }
    }

    /// Drops `id` from this list. The document itself is untouched.
    pub fn forget(&mut self, id: &str) {
        self.0.retain(|e| e.id != id);
    }

    /// Newest first.
    pub fn recent(&self) -> Vec<Entry> {
        let mut v = self.0.clone();
        v.sort_by(|a, b| b.opened.total_cmp(&a.opened));
        v
    }
}

/// The document id in the URL hash, made to fit the server's
/// `^[a-z0-9-]{1,64}$`. None when there is none.
pub fn id_from_hash(hash: &str) -> Option<String> {
    let id: String = hash
        .trim_start_matches('#')
        .to_ascii_lowercase()
        .chars()
        .filter(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || *c == '-')
        .take(64)
        .collect();
    (!id.is_empty()).then_some(id)
}

/// A new document id from random bytes: one `[a-z0-9]` per byte.
pub fn new_id(bytes: [u8; 12]) -> String {
    const ALPHABET: &[u8; 36] = b"abcdefghijklmnopqrstuvwxyz0123456789";
    bytes
        .iter()
        .map(|b| char::from(ALPHABET[usize::from(*b) % ALPHABET.len()]))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hash_parsing() {
        assert_eq!(id_from_hash(""), None);
        assert_eq!(id_from_hash("#"), None);
        assert_eq!(id_from_hash("#!!"), None);
        assert_eq!(id_from_hash("#My_Doc-1"), Some("mydoc-1".into()));
        assert_eq!(id_from_hash(&"a".repeat(80)).map(|s| s.len()), Some(64));
    }

    #[test]
    fn open_adds_once_then_bumps() {
        let mut d = Documents::default();
        d.open("a", 1.0);
        d.open("b", 2.0);
        d.open("a", 3.0);
        let ids: Vec<_> = d.recent().into_iter().map(|e| e.id).collect();
        assert_eq!(ids, ["a", "b"]);
        assert_eq!(d.get("a").map(|e| e.label()), Some("a"));
    }

    #[test]
    fn create_rename_forget() {
        let mut d = Documents::default();
        d.create("a", " Plan ", 1.0);
        assert_eq!(d.get("a").map(|e| e.label()), Some("Plan"));
        d.rename("a", "Floor 2");
        assert_eq!(d.get("a").map(|e| e.label()), Some("Floor 2"));
        d.forget("a");
        assert_eq!(d.get("a"), None);
    }

    #[test]
    fn created_documents_live_in_the_browser_and_linked_ones_are_guests() {
        let mut d = Documents::default();
        d.create("a", "Plan", 1.0);
        d.open("b", 2.0);
        assert_eq!(d.home("a"), Home::Browser);
        assert_eq!(d.home("b"), Home::Guest);
        assert_eq!(d.home("never-seen"), Home::Guest);
        d.open("a", 3.0);
        assert_eq!(d.home("a"), Home::Browser);
    }

    #[test]
    fn keeping_a_copy_makes_a_listed_document_a_browser_document() {
        let mut d = Documents::from_ron(r#"([(id:"old",name:"",opened:1.0)])"#);
        assert_eq!(d.home("old"), Home::Server);
        d.keep("old");
        d.keep("unlisted");
        assert_eq!(d.home("old"), Home::Browser);
        assert_eq!(d.get("unlisted"), None);
        assert_eq!(Documents::from_ron(&d.to_ron()).home("old"), Home::Browser);
    }

    #[test]
    fn what_a_copy_was_doing_survives_the_round_trip() {
        let mut d = Documents::from_ron(r#"([(id:"old",name:"",opened:1.0,home:Browser)])"#);
        assert_eq!(d.remembered("old"), Remembered::default());
        let r = Remembered {
            inviting: true,
            edited_alone: true,
        };
        d.remember("old", r);
        d.remember("unlisted", r);
        assert_eq!(Documents::from_ron(&d.to_ron()).remembered("old"), r);
        assert_eq!(d.get("unlisted"), None);
    }

    #[test]
    fn lists_saved_before_homes_are_server_documents() {
        let old = r#"([(id:"abc",name:"Plan",opened:5.0)])"#;
        let d = Documents::from_ron(old);
        assert_eq!(d.get("abc").map(|e| e.label()), Some("Plan"));
        assert_eq!(d.home("abc"), Home::Server);
    }

    #[test]
    fn ron_round_trip_and_garbage() {
        let mut d = Documents::default();
        d.create("a", "Plan", 5.0);
        d.open("b", 6.0);
        assert_eq!(Documents::from_ron(&d.to_ron()), d);
        assert_eq!(Documents::from_ron("not ron"), Documents::default());
    }

    #[test]
    fn new_ids_fit_the_server() {
        let id = new_id([0, 25, 26, 35, 36, 255, 7, 8, 9, 10, 11, 12]);
        assert_eq!(id.len(), 12);
        assert_eq!(id_from_hash(&id).as_deref(), Some(id.as_str()));
        assert!(id.starts_with("az09a"));
    }
}
