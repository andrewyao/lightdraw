//! The byte format. Everything here except `Frame` and `WireError` is private.
//!
//! Server and client must agree on these messages, but neither shell names
//! them. `Replica` and `Authority` take and return `Frame`s, which keeps
//! postcard, the message set, and the version rule changeable in this file.
//!
//! Layout: byte 0 is `VERSION`, the rest is postcard. Decode accepts any
//! version up to `VERSION`: enums are append-only, so older bytes are a
//! subset of today's. It rejects a newer version, trailing bytes, and
//! non-finite floats (via `Point3`). Size limits
//! are `commit` rules, so an oversized batch is a rejection, not a protocol
//! error that would close the socket and loop on resend.
//!
//! WIRE STABILITY: enum variants and struct fields are append-only. Log
//! records on disk use the same encoding. Appending a variant to any enum
//! that crosses the wire bumps `VERSION`, so a peer too old to read it is
//! refused with `WireError::Version` instead of failing mid-stream; the
//! `pins` test below fails to compile until the bump is made.

use serde::{Deserialize, Serialize};

use crate::doc::Reject;
use crate::model::{Change, ClientId};
use crate::replica::{BatchNo, Presence};

/// 2 added `Profile::Triangle` and `Profile::Sphere`. 3 added
/// `ClientMsg::Seed` and `ServerMsg::Ended`. 4 added `ClientMsg::Listen`,
/// `ServerMsg::Ring`, and `ServerMsg::Alone`. 5 added
/// `Intrinsic::Dimension` and `Reject::DimensionLowered`.
pub(crate) const VERSION: u8 = 5;

/// One WebSocket binary message. Opaque to shells.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Frame(pub(crate) Vec<u8>);

impl Frame {
    pub fn as_bytes(&self) -> &[u8] {
        &self.0
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum WireError {
    Version {
        got: u8,
    },
    Malformed,
    /// A well-formed message that is not valid at this point in the protocol.
    Unexpected,
}

/// Position in the server's total order. The LWW clock.
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub(crate) struct Seq(pub u64);

#[derive(Debug, Serialize, Deserialize)]
pub(crate) enum ClientMsg {
    /// First frame on every socket. `resume` is the id a reconnecting replica
    /// already holds.
    Hello { resume: Option<ClientId> },
    /// Atomic. The server commits all changes or none.
    Submit {
        batch: BatchNo,
        changes: Vec<Change>,
    },
    /// Full replacement of this client's presence. Lossy and idempotent.
    Presence(Presence),
    /// A first frame that may start the room. With no room live, the
    /// server builds one from `snapshot` (bytes `Authority::restore`
    /// accepts) and `resume` keeps its id. A live room ignores both and
    /// treats this as a fresh `Hello`.
    Seed {
        resume: Option<ClientId>,
        snapshot: Vec<u8>,
    },
    /// "I hold this document; ring me when someone wants it." The first
    /// frame of a holder's idle socket, or its reply to `Alone`. Carries no
    /// document, so no room starts for it.
    Listen,
}

#[derive(Debug, Serialize, Deserialize)]
pub(crate) enum ServerMsg {
    /// First frame on every socket. `acked_through` is the highest batch of
    /// this client the server has settled (committed or rejected).
    Welcome {
        client: ClientId,
        seq: Seq,
        acked_through: BatchNo,
        /// Every register the authority holds, detached nodes included.
        doc: Vec<Change>,
        peers: Vec<(ClientId, Presence)>,
    },
    /// Another client's batch. Sent to everyone except its origin.
    Committed {
        seq: Seq,
        changes: Vec<Change>,
    },
    /// The origin's own batch was committed at `seq`. Carries no changes, the
    /// replica still holds them.
    Acked {
        seq: Seq,
        batch: BatchNo,
    },
    Rejected {
        batch: BatchNo,
        why: Reject,
    },
    /// `state: None` means the client left.
    Presence {
        client: ClientId,
        state: Option<Presence>,
    },
    /// The reply to a `Hello` when no room is live: the session ended. The
    /// server closes the socket after it.
    Ended,
    /// To a listener: someone wants this document. The reply is a `Seed`
    /// on the same socket.
    Ring,
    /// To the last member: the room is down to you and its document is
    /// gone. The socket is a listener now; frames still in flight are
    /// ignored.
    Alone,
}

/// One record on disk. Replaying records in order rebuilds the document,
/// `seq`, the per-client dedupe table, and the next fresh client id.
#[derive(Debug, Serialize, Deserialize)]
pub(crate) enum LogEntry {
    Commit {
        seq: Seq,
        origin: ClientId,
        batch: BatchNo,
        changes: Vec<Change>,
    },
    /// A fresh id was handed out. Ids are never reused, so it must be on
    /// disk before the `Welcome` that carries it.
    Grant { client: ClientId },
}

#[derive(Debug, Serialize, Deserialize)]
pub(crate) struct Snapshot {
    pub seq: Seq,
    pub next_client: u32,
    pub last_batch: Vec<(ClientId, BatchNo)>,
    pub doc: Vec<Change>,
}

pub(crate) fn encode<T: Serialize>(msg: &T) -> Vec<u8> {
    let mut out = vec![VERSION];
    out.extend(postcard::to_allocvec(msg).expect("in-memory encode cannot fail"));
    out
}

pub(crate) fn frame<T: Serialize>(msg: &T) -> Frame {
    Frame(encode(msg))
}

pub(crate) fn decode<T: for<'de> Deserialize<'de>>(bytes: &[u8]) -> Result<T, WireError> {
    let (&version, body) = bytes.split_first().ok_or(WireError::Malformed)?;
    if version == 0 || version > VERSION {
        return Err(WireError::Version { got: version });
    }
    match postcard::take_from_bytes(body) {
        Ok((msg, [])) => Ok(msg),
        _ => Err(WireError::Malformed),
    }
}

#[cfg(test)]
mod pins {
    //! Exhaustive matches over every enum the wire carries. Adding a variant
    //! breaks this module's build: bump `VERSION`, then add the variant here
    //! under the new version.

    use super::*;
    use crate::model::{Axis, Dimension, Face, IntrinsicKey, Kind, NodeId, Profile, Tip};

    fn profile(p: Profile) -> u8 {
        match p {
            Profile::Rect | Profile::Ellipse | Profile::Diamond | Profile::Hexagon => 1,
            Profile::Triangle | Profile::Sphere => 2,
        }
    }

    fn kind(k: Kind) -> u8 {
        match k {
            Kind::Page
            | Kind::Scene
            | Kind::Frame
            | Kind::Shape
            | Kind::Text
            | Kind::Connector
            | Kind::Component
            | Kind::Instance => 1,
        }
    }

    fn small(t: Tip, a: Axis, f: Face) -> u8 {
        let t = match t {
            Tip::None | Tip::Arrow => 1,
        };
        let a = match a {
            Axis::X | Axis::Y | Axis::Z => 1,
        };
        let f = match f {
            Face::NegX | Face::PosX | Face::NegY | Face::PosY | Face::NegZ | Face::PosZ => 1,
        };
        t.max(a).max(f)
    }

    fn intrinsic(k: IntrinsicKey) -> u8 {
        match k {
            IntrinsicKey::Kind
            | IntrinsicKey::Place
            | IntrinsicKey::Component
            | IntrinsicKey::From
            | IntrinsicKey::To
            | IntrinsicKey::CamEye
            | IntrinsicKey::CamLook => 1,
            IntrinsicKey::Dimension => 5,
        }
    }

    fn dimension(d: Dimension) -> u8 {
        match d {
            Dimension::Two | Dimension::Three => 5,
        }
    }

    fn reject(r: &Reject) -> u8 {
        match r {
            Reject::WritesRoot
            | Reject::UnknownNode(_)
            | Reject::KindChanged(_)
            | Reject::BadParent { .. }
            | Reject::Cycle { .. }
            | Reject::NotAComponent { .. }
            | Reject::ComponentInUse { .. }
            | Reject::ComponentCycle { .. }
            | Reject::OverrideOnNonInstance(_)
            | Reject::TooLarge => 1,
            Reject::DimensionLowered(_) => 5,
        }
    }

    fn client(m: &ClientMsg) -> u8 {
        match m {
            ClientMsg::Hello { .. } | ClientMsg::Submit { .. } | ClientMsg::Presence(_) => 1,
            ClientMsg::Seed { .. } => 3,
            ClientMsg::Listen => 4,
        }
    }

    fn server(m: &ServerMsg) -> u8 {
        match m {
            ServerMsg::Welcome { .. }
            | ServerMsg::Committed { .. }
            | ServerMsg::Acked { .. }
            | ServerMsg::Rejected { .. }
            | ServerMsg::Presence { .. } => 1,
            ServerMsg::Ended => 3,
            ServerMsg::Ring | ServerMsg::Alone => 4,
        }
    }

    #[test]
    fn version_covers_every_variant() {
        let seed = ClientMsg::Seed {
            resume: None,
            snapshot: Vec::new(),
        };
        assert!(client(&seed) <= VERSION);
        assert!(client(&ClientMsg::Listen) <= VERSION);
        assert!(server(&ServerMsg::Ended) <= VERSION);
        assert!(server(&ServerMsg::Ring) <= VERSION);
        assert!(server(&ServerMsg::Alone) <= VERSION);
        assert!(profile(Profile::Sphere) <= VERSION);
        assert!(kind(Kind::Instance) <= VERSION);
        assert!(small(Tip::Arrow, Axis::Z, Face::PosZ) <= VERSION);
        assert!(intrinsic(IntrinsicKey::Dimension) <= VERSION);
        assert!(dimension(Dimension::Three) <= VERSION);
        assert!(reject(&Reject::DimensionLowered(NodeId::ROOT)) <= VERSION);
    }

    #[test]
    fn older_bytes_decode_and_newer_are_refused() {
        let old = [1u8, 0];
        assert_eq!(decode::<u8>(&old), Ok(0));
        let newer = [VERSION + 1, 0];
        assert_eq!(
            decode::<u8>(&newer),
            Err(WireError::Version { got: VERSION + 1 })
        );
    }
}
