//! The room for a document that lives in this browser. It drives a
//! `doc::Authority` with the frames a server would relay, so the one
//! `Replica` is built and acked exactly as it would be online.

use doc::{Authority, Change, Corrupt, Edit, Reject, Replica, To};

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

    /// Applies `changes` to the replica and settles them in the room at once.
    /// `Ok` means the room committed them and the snapshot is stale. On `Err`
    /// neither the replica's view nor the room changed.
    pub fn edit(&mut self, replica: &mut Replica, changes: Vec<Change>) -> Result<Edit, Reject> {
        let edit = replica.edit(changes)?;
        let me = replica.client();
        let step = self
            .authority
            .receive(me, edit.send.as_bytes())
            .expect("the replica's own Submit");
        // Frames for other clients go nowhere: this room has one.
        for (_, frame) in step.send.iter().filter(|(to, _)| *to == To::One(me)) {
            let update = replica
                .receive(frame.as_bytes())
                .expect("the room's own reply");
            if let Some(r) = update.rejected {
                return Err(r.why);
            }
        }
        Ok(edit)
    }

    /// Bytes `restore` accepts.
    pub fn snapshot(&self) -> Vec<u8> {
        self.authority.snapshot()
    }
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
    fn a_snapshot_right_after_join_still_retires_that_client() {
        let mut room = LocalRoom::restore(None).expect("empty room");
        let rep = room.join();
        let mut again = LocalRoom::restore(Some(&room.snapshot())).expect("own snapshot");
        assert_ne!(again.join().client(), rep.client());
    }
}
