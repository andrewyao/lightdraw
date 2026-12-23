mod common;

use common::{make, room};
use doc::{Authority, Change, Dimension, Intrinsic, Kind, PropKey, Reject, Write};

fn set(page: doc::NodeId, d: Dimension) -> Change {
    Change::intrinsic(page, Intrinsic::Dimension(d))
}

#[test]
fn a_2d_document_becomes_3d_and_never_goes_back() {
    let (mut net, page) = room(1);
    assert_eq!(net.doc(0).dimension(), None);
    net.edit(0, vec![set(page, Dimension::Two)]).unwrap();
    let convert = net.edit(0, vec![set(page, Dimension::Three)]).unwrap();
    let refused = Some(Reject::DimensionLowered(page));
    let clear = Change {
        node: page,
        write: Write::Clear(PropKey::DIMENSION),
    };
    assert_eq!(net.edit(0, vec![set(page, Dimension::Two)]).err(), refused);
    assert_eq!(net.edit(0, vec![clear]).err(), refused);
    assert_eq!(net.edit(0, convert.inverse).err(), refused);
    assert_eq!(net.doc(0).dimension(), Some(Dimension::Three));
}

#[test]
fn a_peer_that_writes_2d_after_a_conversion_is_rejected_by_the_authority() {
    let (mut net, page) = room(2);
    net.edit(0, vec![set(page, Dimension::Three)]).unwrap();
    net.edit(1, vec![set(page, Dimension::Two)]).unwrap();
    net.up(0);
    net.up(1);
    net.settle();
    let why: Vec<_> = net.peers[1]
        .rejected
        .iter()
        .map(|r| r.why.clone())
        .collect();
    assert_eq!(why, [Reject::DimensionLowered(page)]);
    assert_eq!(net.doc(1).dimension(), Some(Dimension::Three));
    net.assert_converged();
}

#[test]
fn two_peers_converting_at_once_converge_with_nobody_rejected() {
    let (mut net, page) = room(2);
    net.edit(0, vec![set(page, Dimension::Two)]).unwrap();
    net.settle();
    net.edit(0, vec![set(page, Dimension::Three)]).unwrap();
    net.edit(1, vec![set(page, Dimension::Three)]).unwrap();
    net.settle();
    assert!(net.peers.iter().all(|p| p.rejected.is_empty()));
    assert_eq!(net.auth.doc().dimension(), Some(Dimension::Three));
    net.assert_converged();
}

#[test]
fn a_snapshot_written_by_version_4_restores_untyped() {
    let (mut net, page) = room(1);
    let shape = make(&mut net, 0, Kind::Shape, page, vec![]);
    net.settle();
    let mut old = net.auth.snapshot();
    old[0] = 4;
    let room = Authority::restore(Some(&old), []).unwrap();
    assert!(room.doc().is_live(shape));
    assert_eq!(room.doc().dimension(), None);
}
