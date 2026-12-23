//! The room for a document that lives in this browser. It drives a
//! `doc::Authority` with the frames a server would relay, so the one
//! `Replica` is built and acked exactly as it would be online.

use doc::{Authority, Change, Corrupt, Dimension, Edit, Frame, Reject, Replica, Start, To};

use crate::dimension;

#[derive(Debug)]
pub struct LocalRoom {
    authority: Authority,
}

impl LocalRoom {
    /// `None` is an empty room.
    pub fn restore(snapshot: Option<&[u8]>) -> Result<LocalRoom, Corrupt> {
        Ok(LocalRoom {
            authority: Authority::restore(snapshot, std::iter::empty())?,
        })
    }

    /// Builds this tab's replica from a hello and its Welcome. The room
    /// grants a client id no earlier replica had, so the snapshot is stale
    /// afterwards.
    pub fn join(&mut self) -> Replica {
        let (client, step) = self
            .authority
            .connect(Replica::hello().as_bytes())
            .expect("a fresh hello is well formed");
        let welcome = step
            .send
            .into_iter()
            .find(|(to, _)| *to == To::One(client))
            .expect("connect welcomes the client");
        Replica::join(welcome.1.as_bytes()).expect("the room's own Welcome")
    }

    /// Hosts `replica`'s document, as it stands, in a new room that keeps
    /// the replica's id. Batches the replica still has queued are settled
    /// here; any the room rejects are rolled back in the replica.
    pub fn adopt(replica: &mut Replica) -> LocalRoom {
        let seed = replica.seed();
        let Start { room, client, step } =
            Authority::start(seed.as_bytes()).expect("a replica's own seed starts a room");
        let mut room = LocalRoom { authority: room };
        let welcome = step
            .send
            .into_iter()
            .find(|(to, _)| *to == To::One(client))
            .expect("start welcomes the seeding client");
        let resend = replica
            .rejoin(welcome.1.as_bytes())
            .expect("the room's own Welcome");
        for frame in resend {
            room.settle(replica, &frame);
        }
        room
    }

    /// Applies `changes` to the replica and settles them in the room at once.
    /// `Ok` means the room committed them and the snapshot is stale. On `Err`
    /// neither the replica's view nor the room changed.
    pub fn edit(&mut self, replica: &mut Replica, changes: Vec<Change>) -> Result<Edit, Reject> {
        let edit = replica.edit(changes)?;
        match self.settle(replica, &edit.send) {
            Some(why) => Err(why),
            None => Ok(edit),
        }
    }

    /// Hands one of the replica's Submits to the room and its reply back.
    /// Some is why the room rejected it.
    fn settle(&mut self, replica: &mut Replica, submit: &Frame) -> Option<Reject> {
        let me = replica.client();
        let step = self
            .authority
            .receive(me, submit.as_bytes())
            .expect("the replica's own Submit");
        // Frames for other clients go nowhere: this room has one.
        let mut rejected = None;
        for (_, frame) in step.send.iter().filter(|(to, _)| *to == To::One(me)) {
            let update = replica
                .receive(frame.as_bytes())
                .expect("the room's own reply");
            rejected = rejected.or(update.rejected.map(|r| r.why));
        }
        rejected
    }

    /// Bytes `restore` accepts.
    pub fn snapshot(&self) -> Vec<u8> {
        self.authority.snapshot()
    }
}

/// The snapshot of a new, blank document.
pub fn blank(d: Dimension) -> Vec<u8> {
    let mut room = LocalRoom::restore(None).expect("an empty room");
    let mut replica = room.join();
    let page = replica.new_id();
    let changes = dimension::first_page(replica.doc(), page, d);
    room.edit(&mut replica, changes)
        .expect("a first page is valid");
    room.snapshot()
}

#[cfg(test)]
mod tests {
    use super::*;
    use doc::{Attr, Cell, Kind, NodeId, Position};

    fn add_page(room: &mut LocalRoom, rep: &mut Replica) -> NodeId {
        let page = rep.new_id();
        let place = rep.doc().slot(NodeId::ROOT, Position::Last);
        room.edit(
            rep,
            vec![Change::kind(page, Kind::Page), Change::place(page, place)],
        )
        .expect("a page under ROOT is valid");
        page
    }

    #[test]
    fn a_blank_document_opens_with_one_page_and_its_type() {
        for d in [Dimension::Two, Dimension::Three] {
            let mut room = LocalRoom::restore(Some(&blank(d))).expect("own snapshot");
            let rep = room.join();
            assert_eq!(rep.doc().dimension(), Some(d));
            assert_eq!(rep.doc().children(NodeId::ROOT).count(), 1);
        }
    }

    #[test]
    fn edits_are_acked_before_edit_returns() {
        let mut room = LocalRoom::restore(None).expect("empty room");
        let mut rep = room.join();
        let page = add_page(&mut room, &mut rep);
        assert_eq!(rep.unsettled(), 0, "the ack landed synchronously");
        assert!(rep.doc().is_live(page));
    }

    #[test]
    fn a_restored_room_has_the_same_doc_and_a_fresh_client() {
        let mut room = LocalRoom::restore(None).expect("empty room");
        let mut rep = room.join();
        let page = add_page(&mut room, &mut rep);
        let shape = rep.new_id();
        let place = rep.doc().slot(page, Position::Last);
        room.edit(
            &mut rep,
            vec![
                Change::kind(shape, Kind::Shape),
                Change::place(shape, place),
                Change::set(shape, Attr::X(Cell(3))),
            ],
        )
        .expect("valid");

        let mut again = LocalRoom::restore(Some(&room.snapshot())).expect("own snapshot");
        let mut rep2 = again.join();
        assert_eq!(rep2.doc().encode(), rep.doc().encode());
        assert_ne!(rep2.client(), rep.client());
        let fresh = rep2.new_id();
        assert!(!rep2.doc().is_live(fresh), "new ids cannot collide");
        add_page(&mut again, &mut rep2);
        assert_eq!(rep2.unsettled(), 0);
    }

    #[test]
    fn adopting_a_replica_keeps_its_id_and_settles_what_it_queued() {
        let mut room = LocalRoom::restore(None).expect("empty room");
        let mut rep = room.join();
        let page = add_page(&mut room, &mut rep);
        // An edit made while shared and never acked, as when a socket drops.
        let shape = rep.new_id();
        let place = rep.doc().slot(page, Position::Last);
        rep.edit(vec![
            Change::kind(shape, Kind::Shape),
            Change::place(shape, place),
        ])
        .expect("valid");
        let me = rep.client();
        assert_eq!(rep.unsettled(), 1);

        let mut adopted = LocalRoom::adopt(&mut rep);
        assert_eq!(rep.client(), me);
        assert_eq!(
            rep.unsettled(),
            0,
            "the queued batch settled in the new room"
        );
        assert!(rep.doc().is_live(page) && rep.doc().is_live(shape));
        add_page(&mut adopted, &mut rep);
        let again = LocalRoom::restore(Some(&adopted.snapshot())).expect("own snapshot");
        assert!(again.authority.doc().is_live(shape));
    }

    #[test]
    fn a_snapshot_right_after_join_still_retires_that_client() {
        let mut room = LocalRoom::restore(None).expect("empty room");
        let rep = room.join();
        let mut again = LocalRoom::restore(Some(&room.snapshot())).expect("own snapshot");
        assert_ne!(again.join().client(), rep.client());
    }
}
