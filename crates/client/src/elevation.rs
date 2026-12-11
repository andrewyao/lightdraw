//! Height above the ground: what the elevation field shows, and the writes
//! that set it or nudge it.
//!
//! Elevation is a node's world `min.z`. The node's own `Z` is relative to its
//! parent, so a write moves `Z` by the difference between the target and the
//! current world height.

use doc::{Attr, Cell, Change, Doc, NodeId, OccId};

use crate::interaction::local_box;

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum Lift {
    /// Put every node at this height. Below the ground reads as the ground.
    To(i32),
    /// Raise (positive) or lower each node. Lowering stops at the ground, and
    /// a node already under it does not sink further.
    By(i32),
}

/// `node`'s world height, if it is something a drag can move.
pub fn of(doc: &Doc, node: NodeId) -> Option<i32> {
    local_box(doc, node)?;
    let b = doc.world_box(&OccId {
        via: Vec::new(),
        node,
    })?;
    Some(b.min.z.0)
}

/// The `Z` writes for `lift` on every movable node in `nodes`, as one batch.
/// Nodes already at the target are left out. A node whose ancestor is also
/// in `nodes` rides along with it, so it gets no write of its own.
pub fn changes(doc: &Doc, nodes: &[NodeId], lift: Lift) -> Vec<Change> {
    nodes
        .iter()
        .filter(|&&n| !doc.ancestry(n).skip(1).any(|a| nodes.contains(&a)))
        .filter_map(|&n| {
            let now = of(doc, n)?;
            let to = match lift {
                Lift::To(h) => h.max(0),
                Lift::By(d) if d < 0 => now.saturating_add(d).max(now.min(0)),
                Lift::By(d) => now.saturating_add(d),
            };
            let rel = local_box(doc, n)?.min.z.0;
            let z = i64::from(rel) + i64::from(to) - i64::from(now);
            let z = z.clamp(i64::from(i32::MIN), i64::from(i32::MAX)) as i32;
            (to != now).then(|| Change::set(n, Attr::Z(Cell(z))))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use doc::{Axis, Profile};
    use engine::demo::Builder;

    fn shape_at(b: &mut Builder, parent: NodeId, z: i32) -> NodeId {
        b.shape(
            parent,
            Profile::Rect,
            Axis::Z,
            [0, 0, z],
            [2, 2, 0],
            [255; 4],
        )
    }

    #[test]
    fn setting_a_height_writes_z_relative_to_the_parent() {
        let mut b = Builder::new();
        let page = b.page();
        let frame = b.frame(page, [0, 0, 4], [10, 10, 0]);
        let inner = shape_at(&mut b, frame, 1);
        assert_eq!(of(b.doc(), inner), Some(5));
        assert_eq!(
            changes(b.doc(), &[inner], Lift::To(7)),
            vec![Change::set(inner, Attr::Z(Cell(3)))]
        );
    }

    #[test]
    fn a_height_below_the_ground_lands_on_it() {
        let mut b = Builder::new();
        let page = b.page();
        let n = shape_at(&mut b, page, 3);
        assert_eq!(
            changes(b.doc(), &[n], Lift::To(-2)),
            vec![Change::set(n, Attr::Z(Cell(0)))]
        );
    }

    #[test]
    fn nudging_moves_each_node_and_stops_lowering_at_the_ground() {
        let mut b = Builder::new();
        let page = b.page();
        let low = shape_at(&mut b, page, 0);
        let high = shape_at(&mut b, page, 2);
        let under = shape_at(&mut b, page, -3);
        assert_eq!(
            changes(b.doc(), &[low, high], Lift::By(1)),
            vec![
                Change::set(low, Attr::Z(Cell(1))),
                Change::set(high, Attr::Z(Cell(3))),
            ]
        );
        assert_eq!(
            changes(b.doc(), &[low, high, under], Lift::By(-1)),
            vec![Change::set(high, Attr::Z(Cell(1)))],
            "the ground stops `low`, and `under` does not sink"
        );
    }

    #[test]
    fn a_child_selected_with_its_frame_moves_once() {
        let mut b = Builder::new();
        let page = b.page();
        let frame = b.frame(page, [0, 0, 4], [10, 10, 0]);
        let inner = shape_at(&mut b, frame, 1);
        assert_eq!(
            changes(b.doc(), &[frame, inner], Lift::By(1)),
            vec![Change::set(frame, Attr::Z(Cell(5)))]
        );
    }

    #[test]
    fn a_huge_height_saturates_instead_of_overflowing() {
        let mut b = Builder::new();
        let page = b.page();
        let n = shape_at(&mut b, page, -3);
        assert_eq!(
            changes(b.doc(), &[n], Lift::To(i32::MAX)),
            vec![Change::set(n, Attr::Z(Cell(i32::MAX)))]
        );
    }

    #[test]
    fn connectors_have_no_elevation() {
        let mut b = Builder::new();
        let page = b.page();
        let n = shape_at(&mut b, page, 0);
        let c = b.node(page, doc::Kind::Connector, Vec::new());
        assert_eq!(of(b.doc(), c), None);
        assert!(changes(b.doc(), &[c], Lift::By(1)).is_empty());
        assert_eq!(of(b.doc(), n), Some(0));
    }
}
