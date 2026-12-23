//! What makes a document 2D: everything in it lies flat on the ground.
//!
//! The type itself is a register on the canvas page (`Doc::dimension`).
//! `stamp` settles it for documents that predate the register.

use doc::library::ComponentDef;
use doc::{Attr, Change, Dimension, Doc, Endpoint, Intrinsic, Kind, NodeId, Profile, Prop};

/// True if nothing live has height, depth, or a solid profile.
pub fn flat(doc: &Doc) -> bool {
    doc.ids()
        .into_iter()
        .filter(|n| doc.is_live(*n))
        .all(|n| doc.registers(n).all(flat_prop))
}

pub fn flat_def(def: &ComponentDef) -> bool {
    def.size[2] == 0 && def.parts.iter().all(|p| p.attrs.iter().all(flat_attr))
}

fn flat_prop(p: &Prop) -> bool {
    match p {
        Prop::Attr(a) | Prop::Override(_, a) => flat_attr(a),
        Prop::Intrinsic(Intrinsic::From(Endpoint::Free(c)) | Intrinsic::To(Endpoint::Free(c))) => {
            c.z.0 == 0
        }
        Prop::Intrinsic(_) => true,
    }
}

fn flat_attr(a: &Attr) -> bool {
    match a {
        Attr::Z(z) => z.0 == 0,
        Attr::D(d) => d.0 == 0,
        Attr::Profile(p) => *p != Profile::Sphere,
        _ => true,
    }
}

pub fn set(page: NodeId, d: Dimension) -> Change {
    Change::intrinsic(page, Intrinsic::Dimension(d))
}

/// The batch that gives an empty document its canvas page.
pub fn first_page(doc: &Doc, id: NodeId, d: Dimension) -> Vec<Change> {
    vec![
        Change::kind(id, Kind::Page),
        Change::place(id, doc.slot(NodeId::ROOT, doc::Position::Last)),
        set(id, d),
    ]
}

/// The write that makes the recorded type true to the content, if one is
/// needed: an untyped document gets the type its content has, and one
/// marked 2D with depth in it becomes 3D.
pub fn stamp(doc: &Doc) -> Option<Change> {
    let page = doc.children(NodeId::ROOT).next()?;
    match doc.dimension() {
        Some(Dimension::Three) => None,
        recorded => {
            let d = if flat(doc) {
                Dimension::Two
            } else {
                Dimension::Three
            };
            (recorded != Some(d)).then(|| set(page, d))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::components;
    use doc::{Axis, Cell, CellVec, OverridePath};
    use engine::demo::Builder;

    fn tile(b: &mut Builder, page: NodeId) -> NodeId {
        b.shape(page, Profile::Rect, Axis::Z, [1, 2, 0], [3, 4, 0], [255; 4])
    }

    fn after(change: impl FnOnce(&mut Builder, NodeId, NodeId) -> Vec<Change>) -> bool {
        let mut b = Builder::new();
        let page = b.page();
        let n = tile(&mut b, page);
        assert!(flat(b.doc()), "a tile on the ground is flat");
        let changes = change(&mut b, page, n);
        b.edit(changes);
        flat(b.doc())
    }

    #[test]
    fn height_depth_and_spheres_are_not_flat() {
        assert!(!after(|_, _, n| vec![Change::set(n, Attr::Z(Cell(1)))]));
        assert!(!after(|_, _, n| vec![Change::set(n, Attr::Z(Cell(-1)))]));
        assert!(!after(|_, _, n| vec![Change::set(
            n,
            Attr::D(doc::Extent(1))
        )]));
        assert!(!after(|_, _, n| vec![Change::set(
            n,
            Attr::Profile(Profile::Sphere)
        )]));
        assert!(after(|_, _, n| vec![Change::set(
            n,
            Attr::Profile(Profile::Hexagon)
        )]));
    }

    #[test]
    fn a_connector_end_off_the_ground_is_not_flat() {
        let link = |z: i32| {
            let mut b = Builder::new();
            let page = b.page();
            let n = b.node(page, Kind::Connector, vec![]);
            let end = Endpoint::Free(CellVec::new(1, 1, z));
            b.edit(vec![Change::intrinsic(n, Intrinsic::To(end))]);
            flat(b.doc())
        };
        assert!(link(0));
        assert!(!link(2));
    }

    #[test]
    fn an_override_that_adds_depth_is_not_flat() {
        let mut b = Builder::new();
        let page = b.page();
        let master = b.node(page, Kind::Component, vec![]);
        let part = tile(&mut b, master);
        let inst = b.node(page, Kind::Instance, vec![]);
        b.edit(vec![Change::intrinsic(inst, Intrinsic::Component(master))]);
        assert!(flat(b.doc()));
        b.edit(vec![Change::set_override(
            inst,
            OverridePath::to(part),
            Attr::D(doc::Extent(2)),
        )]);
        assert!(!flat(b.doc()));
    }

    #[test]
    fn deleted_depth_does_not_count() {
        assert!(after(|_, _, n| vec![
            Change::set(n, Attr::D(doc::Extent(2))),
            Change::detach(n),
        ]));
    }

    #[test]
    fn the_card_is_flat_and_the_rack_is_not() {
        let flat: Vec<bool> = components::builtins().iter().map(flat_def).collect();
        assert_eq!(flat, [true, false]);
    }

    #[test]
    fn an_untyped_document_is_stamped_once_and_keeps_its_type() {
        let mut b = Builder::new();
        assert_eq!(stamp(b.doc()), None, "no page to stamp yet");
        let page = b.page();
        let n = tile(&mut b, page);
        assert_eq!(stamp(b.doc()), Some(set(page, Dimension::Two)));
        b.edit(vec![Change::set(n, Attr::D(doc::Extent(2)))]);
        b.edit(vec![stamp(b.doc()).expect("untyped")]);
        assert_eq!(b.doc().dimension(), Some(Dimension::Three));
        b.edit(vec![Change::detach(n)]);
        assert_eq!(stamp(b.doc()), None, "3D stays 3D once its depth is gone");
    }

    #[test]
    fn a_2d_mark_on_a_deep_document_is_raised() {
        let mut b = Builder::new();
        let page = b.page();
        let n = tile(&mut b, page);
        b.edit(vec![set(page, Dimension::Two)]);
        assert_eq!(stamp(b.doc()), None);
        b.edit(vec![Change::set(n, Attr::Z(Cell(1)))]);
        assert_eq!(stamp(b.doc()), Some(set(page, Dimension::Three)));
    }
}
