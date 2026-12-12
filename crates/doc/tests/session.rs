mod common;

use common::{create, make, room, sized};
use doc::{Authority, ClientId, Kind, NodeId, Replica, Start, Step, To};

fn welcome(step: &Step, id: ClientId) -> Vec<u8> {
    step.send
        .iter()
        .find(|(to, _)| *to == To::One(id))
        .map(|(_, f)| f.as_bytes().to_vec())
        .expect("a welcome for the client")
}

/// Starts a room from `host`'s seed and rejoins `host` to it.
fn seeded(host: &mut Replica) -> Authority {
    let before = host.client();
    match Authority::start(host.seed().as_bytes()).expect("a well-formed seed") {
        Start::Seeded { room, client, step } => {
            assert_eq!(client, before, "the seeding replica keeps its id");
            assert!(host.rejoin(&welcome(&step, client)).unwrap().is_empty());
            *room
        }
        Start::Ended(_) => panic!("a seed starts the room"),
    }
}

/// A host replica holding a page, a shape, and `extra` more pages, made in
/// a room of its own.
fn host_with(extra: usize) -> (Replica, NodeId, NodeId, Vec<NodeId>) {
    let (mut net, page) = room(1);
    let shape = make(&mut net, 0, Kind::Shape, page, sized(1, 2, 3, 4, 4, 4));
    let more = (0..extra)
        .map(|_| make(&mut net, 0, Kind::Page, NodeId::ROOT, vec![]))
        .collect();
    (net.peers.remove(0).rep, page, shape, more)
}

fn host() -> (Replica, NodeId, NodeId) {
    let (rep, page, shape, _) = host_with(0);
    (rep, page, shape)
}

fn submit(room: &mut Authority, rep: &mut Replica, kind: Kind, parent: NodeId) -> NodeId {
    let id = rep.new_id();
    let edit = rep
        .edit(create(rep.doc(), id, kind, parent, vec![]))
        .unwrap();
    let step = room.receive(rep.client(), edit.send.as_bytes()).unwrap();
    for (to, f) in &step.send {
        if *to == To::One(rep.client()) {
            rep.receive(f.as_bytes()).unwrap();
        }
    }
    id
}

#[test]
fn a_seed_starts_a_room_that_a_second_client_joins() {
    let (mut host, page, shape) = host();
    let mut room = seeded(&mut host);

    let (guest_id, step) = room.connect(Replica::hello().as_bytes()).unwrap();
    let mut guest = Replica::join(&welcome(&step, guest_id)).unwrap();
    assert!(
        guest.doc().is_live(shape),
        "the guest sees the seeded shape"
    );
    assert!(guest.doc().encode() == host.doc().encode());

    let from_guest = submit(&mut room, &mut guest, Kind::Shape, page);
    let from_host = submit(&mut room, &mut host, Kind::Shape, page);
    assert_ne!(from_guest, from_host);
    assert!(room.doc().is_live(from_guest) && room.doc().is_live(from_host));
}

#[test]
fn a_seed_reaching_a_live_room_joins_it_and_its_snapshot_is_ignored() {
    let (mut host, page, shape) = host();
    let mut room = seeded(&mut host);
    let added = submit(&mut room, &mut host, Kind::Frame, page);

    // Another copy of the document, whose room issued it the host's id.
    let (mut other, .., more) = host_with(2);
    assert_eq!(other.client(), host.client());
    let stale = more[1];
    let (late, step) = room.connect(other.seed().as_bytes()).unwrap();
    other.rejoin(&welcome(&step, late)).unwrap();
    assert!(other.doc().is_live(added) && other.doc().is_live(shape));
    assert!(
        !other.doc().is_live(stale),
        "the seed's own content is ignored"
    );
    assert!(
        other.doc().encode() == room.doc().encode(),
        "room state wins"
    );
    assert_ne!(
        late,
        host.client(),
        "a seed into a live room gets a fresh id"
    );

    let (again, _) = room.connect(host.hello_again().as_bytes()).unwrap();
    assert_eq!(again, host.client(), "the host resumes with a hello");
}

#[test]
fn a_hello_with_no_room_live_learns_the_session_ended() {
    let ended = match Authority::start(Replica::hello().as_bytes()).unwrap() {
        Start::Ended(f) => f,
        Start::Seeded { .. } => panic!("a hello cannot start a room"),
    };
    assert!(Replica::ended(ended.as_bytes()));
    assert!(Replica::join(ended.as_bytes()).is_err());

    let mut room = Authority::restore(None, []).unwrap();
    let (id, step) = room.connect(Replica::hello().as_bytes()).unwrap();
    assert!(!Replica::ended(&welcome(&step, id)));
}

#[test]
fn ids_granted_after_a_reseed_never_collide_with_nodes_in_the_doc() {
    let (mut net, page) = room(5);
    let mut minted = Vec::new();
    for i in 0..5 {
        minted.push(make(&mut net, i, Kind::Shape, page, vec![]));
    }
    let highest = net.peers[4].rep.client();

    let mut back = Authority::restore(Some(&doc::seed(net.auth.doc())), []).unwrap();
    let mut seen = Vec::new();
    for _ in 0..3 {
        let (id, step) = back.connect(Replica::hello().as_bytes()).unwrap();
        assert!(id.get() > highest.get(), "{id:?} could own a minted node");
        let mut rep = Replica::join(&welcome(&step, id)).unwrap();
        let fresh = submit(&mut back, &mut rep, Kind::Shape, page);
        assert!(!minted.contains(&fresh));
        seen.push(id);
    }
    seen.dedup();
    assert_eq!(seen.len(), 3, "no id is granted twice");

    let resumed = back.connect(net.peers[0].rep.hello_again().as_bytes());
    assert_ne!(
        resumed.unwrap().0,
        net.peers[0].rep.client(),
        "a reseeded room does not resume ids it never issued"
    );
}
