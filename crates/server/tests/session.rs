mod common;

use std::fs;
use std::path::Path;
use std::time::Duration;

use common::{
    Client, ROOM, create, ended, eventually, local_replica, make, set_x, settle, sized, start,
    start_grace, until,
};
use doc::{Attr, AttrKey, Authority, Cell, Doc, Kind, NodeId, Prop, PropKey, Replica, To};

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

#[tokio::test]
async fn a_hello_with_no_session_live_is_told_it_ended() {
    let data = tempfile::tempdir().unwrap();
    let server = start(data.path()).await;
    assert!(ended(server.addr()).await);
    eventually(|| server.rooms().live_count() == 0).await;
    server.shutdown().await.unwrap();
}

#[tokio::test]
async fn a_session_outlives_its_last_socket_for_the_grace_period_and_writes_nothing() {
    let data = tempfile::tempdir().unwrap();
    let grace = Duration::from_millis(400);
    let server = start_grace(data.path(), grace).await;
    let mut host = Client::seed(server.addr()).await;
    let page = make(&mut host, Kind::Page, NodeId::ROOT, vec![]).await;
    let shape = make(&mut host, Kind::Shape, page, sized(1, 2, 3, 4)).await;
    host.close().await;

    tokio::time::sleep(grace / 2).await;
    let mut guest = Client::connect(server.addr()).await;
    assert!(
        guest.doc().is_live(shape),
        "a join in the grace period sees the session"
    );
    tokio::time::sleep(grace).await;
    assert_eq!(
        server.rooms().live_count(),
        1,
        "the join cancelled the grace period"
    );
    let mut late = Client::connect(server.addr()).await;
    settle(&mut [&mut guest, &mut late]).await;
    guest.close().await;
    late.close().await;

    eventually(|| server.rooms().live_count() == 0).await;
    assert!(
        ended(server.addr()).await,
        "after the grace period the session ended"
    );
    assert!(files(data.path()).is_empty(), "nothing was written");
    server.shutdown().await.unwrap();
}

#[tokio::test]
async fn a_seed_into_a_live_session_joins_it_and_its_document_is_ignored() {
    let data = tempfile::tempdir().unwrap();
    let server = start(data.path()).await;
    let mut host = Client::seed(server.addr()).await;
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
    assert!(copy.doc().is_live(stale));
    let mut other = Client::seed_from(server.addr(), copy).await;
    settle(&mut [&mut host, &mut other]).await;
    assert!(other.doc().is_live(page));
    assert!(
        !other.doc().is_live(stale),
        "the late seed's own content is not in the session"
    );
    assert_ne!(
        other.rep.client(),
        host.rep.client(),
        "a late seed gets a fresh id"
    );
    let a = make(&mut host, Kind::Shape, page, vec![]).await;
    let b = make(&mut other, Kind::Shape, page, vec![]).await;
    assert_ne!(a, b);
    settle(&mut [&mut host, &mut other]).await;
    server.shutdown().await.unwrap();
}

#[tokio::test]
async fn a_copy_restarts_an_ended_session_with_its_latest_content() {
    let data = tempfile::tempdir().unwrap();
    let server = start_grace(data.path(), Duration::from_millis(50)).await;
    let mut host = Client::seed(server.addr()).await;
    let page = make(&mut host, Kind::Page, NodeId::ROOT, vec![]).await;
    let shape = make(&mut host, Kind::Shape, page, sized(0, 0, 1, 1)).await;
    acked(&mut host, set_x(shape, 7)).await;
    host.close().await;
    eventually(|| server.rooms().live_count() == 0).await;
    assert!(ended(server.addr()).await);

    let host = Client::seed_from(server.addr(), host.rep).await;
    let guest = Client::connect(server.addr()).await;
    assert_eq!(x_of(guest.doc(), shape), Some(7));
    assert!(guest.doc().encode() == host.doc().encode());
    server.shutdown().await.unwrap();
}

#[tokio::test]
async fn a_batch_whose_ack_was_lost_applies_exactly_once() {
    let data = tempfile::tempdir().unwrap();
    let server = start(data.path()).await;
    let mut a = Client::seed(server.addr()).await;
    let mut b = Client::connect(server.addr()).await;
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
    let seeded = Client::seed_from(server.addr(), copy).await;
    assert!(!seeded.doc().is_live(shape), "a seed wins over saved files");
    server.shutdown().await.unwrap();
    assert!(files(data.path()) == before);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn sessions_starting_and_ending_under_churn_lose_no_joins() {
    let data = tempfile::tempdir().unwrap();
    let server = start_grace(data.path(), Duration::ZERO).await;
    let addr = server.addr();
    let workers: Vec<_> = (0..4)
        .map(|_| {
            tokio::spawn(async move {
                for _ in 0..15 {
                    let mut c = Client::seed_from(addr, local_replica()).await;
                    make(&mut c, Kind::Page, NodeId::ROOT, vec![]).await;
                    c.close().await;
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
    server.shutdown().await.unwrap();
}
