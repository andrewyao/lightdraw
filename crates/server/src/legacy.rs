//! Rooms that servers saved to disk before rooms lived only in memory:
//! `data/<room>/snapshot`, the latest `Authority::snapshot`, and
//! `data/<room>/log`, records each a little-endian `u32` length then the
//! bytes. Read, never written. A torn record at the end of the log is a
//! write that crashed before anyone saw it, and is skipped.

use std::fs;
use std::io;
use std::path::Path;

use doc::Authority;

/// The room saved under `dir`, or None if nothing was.
pub fn restore(dir: &Path) -> io::Result<Option<Authority>> {
    let snapshot = read(&dir.join("snapshot"))?;
    let log = read(&dir.join("log"))?;
    if snapshot.is_none() && log.is_none() {
        return Ok(None);
    }
    let records = split_records(log.as_deref().unwrap_or_default());
    Authority::restore(snapshot.as_deref(), records)
        .map(Some)
        .map_err(|c| io::Error::new(io::ErrorKind::InvalidData, format!("corrupt {c:?}")))
}

fn read(path: &Path) -> io::Result<Option<Vec<u8>>> {
    match fs::read(path) {
        Ok(bytes) => Ok(Some(bytes)),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e),
    }
}

/// The complete records in `bytes`.
fn split_records(bytes: &[u8]) -> Vec<&[u8]> {
    let mut records = Vec::new();
    let mut at = 0;
    while let Some(head) = bytes.get(at..at + 4) {
        let len = u32::from_le_bytes(head.try_into().expect("four bytes")) as usize;
        let Some(body) = bytes.get(at + 4..at + 4 + len) else {
            break;
        };
        records.push(body);
        at += 4 + len;
    }
    records
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_torn_tail_is_skipped() {
        let bytes = [3, 0, 0, 0, b'o', b'n', b'e', 0, 0, 0, 0, 9, 0, 0, 0, b'x'];
        assert_eq!(split_records(&bytes), vec![&b"one"[..], &b""[..]]);
    }

    #[test]
    fn an_empty_directory_holds_no_room() {
        let dir = tempfile::tempdir().unwrap();
        assert!(restore(dir.path()).unwrap().is_none());
        assert!(restore(&dir.path().join("missing")).unwrap().is_none());
    }
}
