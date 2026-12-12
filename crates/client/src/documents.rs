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
}

/// Where a document's contents live.
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum Home {
    /// In this browser's IndexedDB. No server is involved.
    Browser,
    /// On the server, synced over the room's socket.
    #[default]
    Server,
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

    /// Where `id` lives. An id this browser has not seen came from a link,
    /// so it lives on the server.
    pub fn home(&self, id: &str) -> Home {
        self.get(id).map_or(Home::Server, |e| e.home)
    }

    /// Marks `id` opened at `now`, adding it unnamed as a server document if
    /// it is new.
    pub fn open(&mut self, id: &str, now: f64) {
        match self.0.iter_mut().find(|e| e.id == id) {
            Some(e) => e.opened = now,
            None => self.0.push(Entry {
                id: id.into(),
                name: String::new(),
                opened: now,
                home: Home::Server,
            }),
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
        });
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
    fn created_documents_live_in_the_browser_and_others_on_the_server() {
        let mut d = Documents::default();
        d.create("a", "Plan", 1.0);
        d.open("b", 2.0);
        assert_eq!(d.home("a"), Home::Browser);
        assert_eq!(d.home("b"), Home::Server);
        assert_eq!(d.home("never-seen"), Home::Server);
        d.open("a", 3.0);
        assert_eq!(d.home("a"), Home::Browser);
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
