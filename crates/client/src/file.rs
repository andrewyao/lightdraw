//! `.lightdraw` files: a document saved outside the browser.
//!
//! A file is `MAGIC`, then snapshot bytes. The snapshot carries the wire
//! version, so files stay readable for as long as old snapshots do.

use std::fmt;

use doc::{Authority, Doc};

use crate::dimension;
use crate::local::LocalRoom;

const MAGIC: &[u8] = b"lightdraw\0";
const EXTENSION: &str = ".lightdraw";

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum ImportError {
    NotLightdraw,
    Newer,
    Damaged,
}

impl fmt::Display for ImportError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            ImportError::NotLightdraw => "That is not a lightdraw file.",
            ImportError::Newer => {
                "That file was made by a newer version. Reload the page and try again."
            }
            ImportError::Damaged => "That file is damaged and could not be read.",
        })
    }
}

/// `doc` as a file. Deleted nodes linger in a live document so undo can
/// bring them back; a restore drops them, so they never reach the file.
pub fn export(doc: &Doc) -> Vec<u8> {
    let clean =
        Authority::restore(Some(&doc::seed(doc)), []).expect("a document's own seed restores");
    [MAGIC, &doc::seed(clean.doc())].concat()
}

/// The snapshot to store for a file's bytes, typed by `dimension::stamp`.
pub fn import(file: &[u8]) -> Result<Vec<u8>, ImportError> {
    let snapshot = file.strip_prefix(MAGIC).ok_or(ImportError::NotLightdraw)?;
    if doc::newer(snapshot) {
        return Err(ImportError::Newer);
    }
    let mut room = LocalRoom::restore(Some(snapshot)).map_err(|_| ImportError::Damaged)?;
    let mut replica = room.join();
    if let Some(stamp) = dimension::stamp(replica.doc()) {
        room.edit(&mut replica, vec![stamp])
            .map_err(|_| ImportError::Damaged)?;
    }
    Ok(room.snapshot())
}

/// A file name for the document named `name`, safe on every system.
pub fn file_name(name: &str) -> String {
    let safe: String = name
        .chars()
        .map(|c| match c {
            '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|' => '-',
            c if c.is_control() => '-',
            c => c,
        })
        .collect();
    let safe = safe.trim().trim_start_matches('.');
    let safe = if safe.is_empty() { "Untitled" } else { safe };
    format!("{safe}{EXTENSION}")
}

/// The document name a file's name suggests.
pub fn document_name(file: &str) -> &str {
    let name = file.strip_suffix(EXTENSION).unwrap_or(file).trim();
    if name.is_empty() { "Untitled" } else { name }
}

#[cfg(test)]
mod tests {
    use super::*;
    use doc::{Attr, Axis, Change, Dimension, Extent, Profile};
    use engine::demo::Builder;

    fn open(snapshot: &[u8]) -> Doc {
        let mut room = LocalRoom::restore(Some(snapshot)).expect("an imported snapshot opens");
        Doc::clone(room.join().doc())
    }

    fn sample(depth: u32) -> Builder {
        let mut b = Builder::new();
        let page = b.page();
        b.edit(vec![dimension::set(page, Dimension::Two)]);
        b.shape(
            page,
            Profile::Rect,
            Axis::Z,
            [1, 2, 0],
            [3, 4, depth],
            [9; 4],
        );
        b
    }

    #[test]
    fn a_round_trip_keeps_the_document() {
        let b = sample(0);
        let back = open(&import(&export(b.doc())).expect("own file"));
        assert_eq!(back.encode(), b.doc().encode());
        assert_eq!(back.dimension(), Some(Dimension::Two));
    }

    #[test]
    fn deleted_content_stays_out_of_the_file() {
        let mut b = sample(0);
        let page = b.doc().children(doc::NodeId::ROOT).next().expect("page");
        let n = b.shape(page, Profile::Rect, Axis::Z, [0; 3], [1, 1, 0], [9; 4]);
        let secret = "the password is swordfish";
        b.edit(vec![Change::set(n, Attr::Text(secret.into()))]);
        let has = |file: &[u8]| file.windows(secret.len()).any(|w| w == secret.as_bytes());
        assert!(has(&export(b.doc())));
        b.edit(vec![Change::detach(n)]);
        assert!(b.doc().ids().contains(&n), "undo still needs it here");
        assert!(!has(&export(b.doc())));
    }

    #[test]
    fn a_file_marked_2d_with_depth_in_it_imports_as_3d() {
        let b = sample(2);
        let back = open(&import(&export(b.doc())).expect("own file"));
        assert_eq!(back.dimension(), Some(Dimension::Three));
    }

    #[test]
    fn each_bad_file_says_what_is_wrong() {
        let good = export(sample(0).doc());
        assert_eq!(import(b""), Err(ImportError::NotLightdraw));
        assert_eq!(import(b"\x89PNG\r\n"), Err(ImportError::NotLightdraw));
        assert_eq!(import(MAGIC), Err(ImportError::Damaged));
        assert_eq!(import(&good[..good.len() - 3]), Err(ImportError::Damaged));
        let mut newer = good.clone();
        newer[MAGIC.len()] = 250;
        assert_eq!(import(&newer), Err(ImportError::Newer));
    }

    #[test]
    fn imported_ids_do_not_collide_with_new_ones() {
        let b = sample(0);
        let snapshot = import(&export(b.doc())).expect("own file");
        let mut room = LocalRoom::restore(Some(&snapshot)).expect("opens");
        let mut rep = room.join();
        let id = rep.new_id();
        assert!(!rep.doc().ids().contains(&id));
        let n = b.doc().ids()[1];
        assert!(
            room.edit(&mut rep, vec![Change::set(n, Attr::W(Extent(9)))])
                .is_ok()
        );
    }

    #[test]
    fn names_go_to_files_and_back() {
        assert_eq!(file_name("Plan B"), "Plan B.lightdraw");
        assert_eq!(file_name("a/b:c"), "a-b-c.lightdraw");
        assert_eq!(file_name("  "), "Untitled.lightdraw");
        assert_eq!(file_name("../x"), "-x.lightdraw");
        assert_eq!(document_name("Plan B.lightdraw"), "Plan B");
        assert_eq!(document_name("Plan"), "Plan");
        assert_eq!(document_name(".lightdraw"), "Untitled");
    }
}
