mod common;

use std::fs;
use std::path::Path;
use std::time::Duration;

use common::{
    Bell, Client, ROOM, create, ended, eventually, local_replica, make, pair, pair_in, set_x,
    settle, sized, start, start_config, start_grace, until,
};
use doc::{Attr, AttrKey, Authority, Cell, Doc, Kind, NodeId, Prop, PropKey, Replica, To};
use server::Config;

fn x_of(doc: &Doc, node: NodeId) -> Option<i32> {
    match doc.prop(node, &PropKey::Attr(AttrKey::X))? {
        Prop::Attr(Attr::X(Cell(x))) => Some(*x),
        _ => None,
    }
}

async fn acked(c: &mut Client, changes: Vec<doc::Change>) {
    c.edit(changes).await;
    until(&mut [&mut *c], |cs| cs[0].rep.unsettled() == 0).await;
}

/// Every file and directory under `dir`, with its bytes.
fn files(dir: &Path) -> Vec<(String, Vec<u8>)> {
    let mut out = Vec::new();
    for e in fs::read_dir(dir).unwrap() {
        let path = e.unwrap().path();
        if path.is_dir() {
            out.extend(files(&path));
            out.push((path.display().to_string(), Vec::new()));
        } else {
            out.push((path.display().to_string(), fs::read(&path).unwrap()));
        }
    }
    out.sort();
    out
}

/// A replica whose own room settled `edit`, as a browser's copy is.
fn settled_copy(edit: impl FnOnce(&mut Replica) -> Vec<doc::Change>) -> (Authority, Replica) {
    let mut room = Authority::restore(None, []).unwrap();
    let (id, step) = room.connect(Replica::hello().as_bytes()).unwrap();
    let welcome = &step
        .send
        .iter()
        .find(|(to, _)| *to == To::One(id))
        .unwrap()
        .1;
    let mut rep = Replica::join(welcome.as_bytes()).unwrap();
    let changes = edit(&mut rep);
    let sent = rep.edit(changes).unwrap();
    let step = room.receive(id, sent.send.as_bytes()).unwrap();
    for (_, f) in step.send.iter().filter(|(to, _)| *to == To::One(id)) {
        rep.receive(f.as_bytes()).unwrap();
    }
    assert_eq!(rep.unsettled(), 0);
    (room, rep)
}

fn page_in(rep: &mut Replica) -> (NodeId, Vec<doc::Change>) {
    let page = rep.new_id();
    (
        page,
        create(rep.doc(), page, Kind::Page, NodeId::ROOT, vec![]),
    )
}

/// The server is told so in a way tests can wait on: a doorbell holds no
/// document, and the room's task runs only for its socket.
async fn listening(server: &server::Server) {
    eventually(|| server.rooms().live_count() == 1).await;
    assert_eq!(server.rooms().sessions(), 0);
}

#[tokio::test]
async fn a_hello_with_nobody_listening_is_told_it_ended_at_once() {
    let data = tempfile::tempdir().unwrap();
    let server = start(data.path()).await;
    assert!(ended(server.addr()).await);
    eventually(|| server.rooms().live_count() == 0).await;
    assert_eq!(server.rooms().sessions(), 0);
    server.shutdown().await.unwrap();
}

#[tokio::test]
async fn a_doorbell_with_no_invitee_holds_no_document_and_writes_nothing() {
    let data = tempfile::tempdir().unwrap();
    let server = start(data.path()).await;
    let mut bell = Bell::listen(server.addr(), local_replica()).await;
    listening(&server).await;
    assert!(
        !bell.rung(Duration::from_millis(200)).await,
        "nobody asked, so nothing rings"
    );
    assert_eq!(server.rooms().sessions(), 0, "still no document");
    assert!(files(data.path()).is_empty(), "nothing was written");
    server.shutdown().await.unwrap();
}

#[tokio::test]
async fn a_seed_with_nobody_waiting_is_told_it_is_alone_and_listens() {
    let data = tempfile::tempdir().unwrap();
    let server = start(data.path()).await;
    let mut lone = Bell::listen(server.addr(), local_replica()).await;
    listening(&server).await;
    lone.offer().await;
    let reply = lone.next(Duration::from_secs(1)).await.expect("a reply");
    assert!(Replica::alone(&reply), "one seed starts no room");
    assert_eq!(server.rooms().sessions(), 0);

    let (host, guest) = tokio::join!(lone.answer(), Client::connect(server.addr()));
    assert!(guest.doc().encode() == host.doc().encode(), "it listened");
    server.shutdown().await.unwrap();
}

#[tokio::test]
async fn an_invitee_rings_the_holder_who_seeds_and_edits_relay() {
    let data = tempfile::tempdir().unwrap();
    let server = start(data.path()).await;
    let (mut host, mut guest) = pair(server.addr()).await;
    assert_eq!(server.rooms().sessions(), 1);
    let page = make(&mut host, Kind::Page, NodeId::ROOT, vec![]).await;
    settle(&mut [&mut host, &mut guest]).await;
    let shape = make(&mut guest, Kind::Shape, page, sized(1, 2, 3, 4)).await;
    settle(&mut [&mut host, &mut guest]).await;
    assert!(host.doc().is_live(shape));
    assert!(files(data.path()).is_empty(), "nothing was written");
    server.shutdown().await.unwrap();
}

#[tokio::test]
async fn when_the_invitee_leaves_the_holder_is_alone_after_grace_and_listens_again() {
    let data = tempfile::tempdir().unwrap();
    let grace = Duration::from_millis(200);
    let server = start_grace(data.path(), grace).await;
    let (mut host, mut guest) = pair(server.addr()).await;
    let page = make(&mut host, Kind::Page, NodeId::ROOT, vec![]).await;
    let shape = make(&mut host, Kind::Shape, page, sized(0, 0, 1, 1)).await;
    acked(&mut host, set_x(shape, 7)).await;
    settle(&mut [&mut host, &mut guest]).await;
    guest.close().await;

    tokio::time::sleep(grace / 2).await;
    assert!(!host.alone, "not before the grace period ends");
    until(&mut [&mut host], |cs| cs[0].alone).await;
    eventually(|| server.rooms().sessions() == 0).await;
    assert_eq!(server.rooms().live_count(), 1, "the holder still listens");

    let bell = host.into_bell().await;
    let (host, guest) = tokio::join!(bell.answer(), Client::connect(server.addr()));
    assert_eq!(
        x_of(guest.doc(), shape),
        Some(7),
        "the holder's copy came back"
    );
    assert!(guest.doc().encode() == host.doc().encode());
    server.shutdown().await.unwrap();
}

#[tokio::test]
async fn when_the_holder_leaves_the_guest_is_alone() {
    let data = tempfile::tempdir().unwrap();
    let server = start_grace(data.path(), Duration::from_millis(50)).await;
    let (mut host, mut guest) = pair(server.addr()).await;
    let page = make(&mut host, Kind::Page, NodeId::ROOT, vec![]).await;
    settle(&mut [&mut host, &mut guest]).await;
    host.close().await;
    until(&mut [&mut guest], |cs| cs[0].alone).await;
    eventually(|| server.rooms().sessions() == 0).await;
    assert!(
        guest.doc().is_live(page),
        "the guest still holds the document"
    );
    server.shutdown().await.unwrap();
}

#[tokio::test]
async fn a_holder_reloading_within_grace_rejoins_and_nobody_is_alone() {
    let data = tempfile::tempdir().unwrap();
    let grace = Duration::from_millis(300);
    let server = start_grace(data.path(), grace).await;
    let (mut host, mut guest) = pair(server.addr()).await;
    let page = make(&mut host, Kind::Page, NodeId::ROOT, vec![]).await;
    settle(&mut [&mut host, &mut guest]).await;
    host.drop_socket();

    let mut bell = Bell::listen(server.addr(), host.rep).await;
    assert!(
        bell.rung(Duration::from_secs(1)).await,
        "a live room rings a listener at once"
    );
    let mut host = bell.seed().await;
    settle(&mut [&mut host, &mut guest]).await;
    tokio::time::sleep(grace * 2).await;
    let shape = make(&mut host, Kind::Shape, page, vec![]).await;
    until(&mut [&mut guest], |cs| cs[0].doc().is_live(shape)).await;
    assert!(!guest.alone && !host.alone);
    assert_eq!(server.rooms().sessions(), 1);
    server.shutdown().await.unwrap();
}

#[tokio::test]
async fn a_parked_hello_nobody_answers_is_ended_and_the_silent_listener_dropped() {
    let data = tempfile::tempdir().unwrap();
    let mut config = Config::new(data.path().into(), data.path().join("no-dist"));
    config.ring = Duration::from_millis(100);
    let server = start_config(config).await;
    let mut silent = Bell::listen(server.addr(), local_replica()).await;
    listening(&server).await;
    assert!(ended(server.addr()).await, "nobody seeded in time");
    assert!(silent.rung(Duration::from_secs(1)).await);
    assert!(silent.closed_by_server().await);
    assert_eq!(server.rooms().sessions(), 0);
    eventually(|| server.rooms().live_count() == 0).await;
    server.shutdown().await.unwrap();
}

#[tokio::test]
async fn a_second_listener_joins_a_live_room_and_its_document_is_ignored() {
    let data = tempfile::tempdir().unwrap();
    let server = start(data.path()).await;
    let (mut host, mut guest) = pair(server.addr()).await;
    let page = make(&mut host, Kind::Page, NodeId::ROOT, vec![]).await;

    let mut stale = NodeId::ROOT;
    let (_, copy) = settled_copy(|rep| {
        let (p, mut changes) = page_in(rep);
        stale = rep.new_id();
        changes.extend(create(rep.doc(), stale, Kind::Shape, p, vec![]));
        changes
    });
    assert_eq!(
        copy.client(),
        host.rep.client(),
        "both rooms issued the same id"
    );
    let bell = Bell::listen(server.addr(), copy).await;
    let mut other = bell.answer().await;
    settle(&mut [&mut host, &mut guest, &mut other]).await;
    assert!(other.doc().is_live(page));
    assert!(
        !other.doc().is_live(stale),
        "the late seed's own content is not in the room"
    );
    assert_ne!(other.rep.client(), host.rep.client(), "a fresh id");
    server.shutdown().await.unwrap();
}

#[tokio::test]
async fn two_holders_listening_start_a_room_from_the_older_ones_document() {
    let data = tempfile::tempdir().unwrap();
    let server = start(data.path()).await;
    let mut older = NodeId::ROOT;
    let (_, first) = settled_copy(|rep| {
        let (p, changes) = page_in(rep);
        older = p;
        changes
    });
    let (_, second) = settled_copy(|rep| page_in(rep).1);
    let bell = Bell::listen(server.addr(), first).await;
    listening(&server).await;
    let late = Bell::listen(server.addr(), second).await;
    let (mut a, mut b) = tokio::join!(bell.answer(), late.answer());
    settle(&mut [&mut a, &mut b]).await;
    assert!(b.doc().is_live(older), "the older listener's document won");
    server.shutdown().await.unwrap();
}

#[tokio::test]
async fn a_batch_whose_ack_was_lost_applies_exactly_once() {
    let data = tempfile::tempdir().unwrap();
    let server = start(data.path()).await;
    let (mut a, mut b) = pair(server.addr()).await;
    let page = make(&mut a, Kind::Page, NodeId::ROOT, vec![]).await;
    let shape = make(&mut a, Kind::Shape, page, vec![]).await;
    settle(&mut [&mut a, &mut b]).await;

    let lost = a.edit(set_x(shape, 1)).await;
    until(&mut [&mut b], |cs| cs[0].doc().encode() == a.doc().encode()).await;
    a.drop_socket();
    acked(&mut b, set_x(shape, 2)).await;

    a.rejoin(server.addr()).await;
    assert_eq!(a.rep.unsettled(), 0, "the welcome settled the lost batch");
    a.send(&lost.send).await;
    let marker = make(&mut a, Kind::Shape, page, vec![]).await;
    until(&mut [&mut b], |cs| cs[0].doc().is_live(marker)).await;
    assert_eq!(
        x_of(b.doc(), shape),
        Some(2),
        "the resent x=1 was not reapplied"
    );

    a.edit_local(set_x(shape, 3));
    a.drop_socket();
    a.rejoin(server.addr()).await;
    settle(&mut [&mut a, &mut b]).await;
    assert_eq!(
        x_of(b.doc(), shape),
        Some(3),
        "a resend after rejoin applies"
    );
    assert!(a.rejected.is_empty());
    server.shutdown().await.unwrap();
}

#[tokio::test]
async fn a_room_saved_by_an_older_server_opens_for_a_hello_and_is_never_written() {
    let data = tempfile::tempdir().unwrap();
    let mut page = NodeId::ROOT;
    let (mut old, mut rep) = settled_copy(|rep| {
        let (p, changes) = page_in(rep);
        page = p;
        changes
    });
    let shape = rep.new_id();
    let sent = rep
        .edit(create(
            rep.doc(),
            shape,
            Kind::Shape,
            page,
            sized(1, 1, 2, 2),
        ))
        .unwrap();
    let dir = data.path().join(ROOM);
    fs::create_dir(&dir).unwrap();
    fs::write(dir.join("snapshot"), old.snapshot()).unwrap();
    let record = old
        .receive(rep.client(), sent.send.as_bytes())
        .unwrap()
        .log
        .unwrap();
    let mut log = (record.as_bytes().len() as u32).to_le_bytes().to_vec();
    log.extend_from_slice(record.as_bytes());
    fs::write(dir.join("log"), log).unwrap();
    let before = files(data.path());

    let server = start_grace(data.path(), Duration::from_millis(50)).await;
    let mut guest = Client::connect(server.addr()).await;
    assert!(
        guest.doc().is_live(shape),
        "snapshot and log were both read"
    );
    acked(&mut guest, set_x(shape, 9)).await;
    guest.close().await;
    eventually(|| server.rooms().live_count() == 0).await;
    assert!(
        files(data.path()) == before,
        "the saved room was not written"
    );

    let (_, copy) = settled_copy(|rep| page_in(rep).1);
    let (_, guest) = pair_in(server.addr(), ROOM, copy).await;
    assert!(
        !guest.doc().is_live(shape),
        "a listener's seed wins over saved files"
    );
    server.shutdown().await.unwrap();
    assert!(files(data.path()) == before);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn rooms_starting_and_ending_under_churn_lose_no_joins() {
    let data = tempfile::tempdir().unwrap();
    let server = start_grace(data.path(), Duration::ZERO).await;
    let addr = server.addr();
    let workers: Vec<_> = (0..4)
        .map(|w| {
            tokio::spawn(async move {
                let room = format!("churn-{w}");
                for _ in 0..15 {
                    let (mut host, mut guest) = pair_in(addr, &room, local_replica()).await;
                    make(&mut host, Kind::Page, NodeId::ROOT, vec![]).await;
                    // Guest first: a holder left alone in a dying room
                    // would otherwise ring the next bell into it, which
                    // these helpers, unlike a tab, do not follow.
                    guest.close().await;
                    host.close().await;
                }
            })
        })
        .collect();
    let all = async {
        for w in workers {
            w.await.unwrap();
        }
    };
    tokio::time::timeout(Duration::from_secs(30), all)
        .await
        .expect("no join hung");
    eventually(|| server.rooms().live_count() == 0).await;
    assert_eq!(server.rooms().sessions(), 0);
    server.shutdown().await.unwrap();
}
