//! One unit mesh per profile. The outline fills [0, 1]^2 in (u, v) and is
//! extruded over w in [0, 1]. Instances scale it to their box and turn it to
//! their axis in the vertex shader.
//!
//! Each vertex also carries four edge coordinates. The face shader glows
//! where any of them reaches zero, so only true edges light up: a cap's rim,
//! not its fan spokes, and a cylinder's rims, not the seams between its side
//! quads. A coordinate held at 1 across a triangle marks no edge.

use doc::{Axis, Profile};

use crate::pick::frame_axes;

/// Position, normal (both in (u, v, w)), then edge coordinates.
pub type Vertex = [f32; 10];

#[derive(Debug)]
pub struct MeshData {
    pub vertices: Vec<Vertex>,
    pub indices: Vec<u16>,
}

/// The outline a profile extrudes. A triangle points along the second
/// in-plane world axis, which is the profile frame's v on every axis but Y,
/// whose frame puts world z on u; that one gets its own outline.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum Outline {
    Rect,
    Ellipse,
    Diamond,
    Hexagon,
    /// Apex at the middle of the high v edge.
    Triangle,
    /// Apex at the middle of the high u edge.
    TriangleU,
    /// Not an outline: the ellipsoid inscribed in the unit cube.
    Sphere,
}

/// Every outline, in mesh and `DrawList::solids` order.
pub const OUTLINES: [Outline; 7] = [
    Outline::Rect,
    Outline::Ellipse,
    Outline::Diamond,
    Outline::Hexagon,
    Outline::Triangle,
    Outline::TriangleU,
    Outline::Sphere,
];

pub const MESHES: usize = OUTLINES.len();

impl Outline {
    pub fn of(p: Profile, axis: Axis) -> Outline {
        match p {
            Profile::Rect => Outline::Rect,
            Profile::Ellipse => Outline::Ellipse,
            Profile::Diamond => Outline::Diamond,
            Profile::Hexagon => Outline::Hexagon,
            Profile::Triangle if frame_axes(axis)[0] == 2 => Outline::TriangleU,
            Profile::Triangle => Outline::Triangle,
            Profile::Sphere => Outline::Sphere,
        }
    }

    pub fn index(self) -> usize {
        self as usize
    }
}

pub fn index(p: Profile, axis: Axis) -> usize {
    Outline::of(p, axis).index()
}

const ELLIPSE_SEGMENTS: usize = 48;

/// Counter-clockwise seen from +w, in [-1, 1]^2. Matches `pick::sides`.
fn outline(p: Outline) -> Vec<[f32; 2]> {
    match p {
        Outline::Rect => vec![[-1.0, -1.0], [1.0, -1.0], [1.0, 1.0], [-1.0, 1.0]],
        Outline::Diamond => vec![[0.0, -1.0], [1.0, 0.0], [0.0, 1.0], [-1.0, 0.0]],
        Outline::Triangle => vec![[-1.0, -1.0], [1.0, -1.0], [0.0, 1.0]],
        Outline::TriangleU => vec![[-1.0, -1.0], [1.0, 0.0], [-1.0, 1.0]],
        Outline::Hexagon => vec![
            [-0.5, -1.0],
            [0.5, -1.0],
            [1.0, 0.0],
            [0.5, 1.0],
            [-0.5, 1.0],
            [-1.0, 0.0],
        ],
        Outline::Sphere => unreachable!("built by `sphere`"),
        Outline::Ellipse => (0..ELLIPSE_SEGMENTS)
            .map(|i| {
                let a = i as f32 / ELLIPSE_SEGMENTS as f32 * std::f32::consts::TAU;
                [a.cos(), a.sin()]
            })
            .collect(),
    }
}

pub fn build(p: Outline) -> MeshData {
    if p == Outline::Sphere {
        return sphere();
    }
    let ring = outline(p);
    let smooth = p == Outline::Ellipse;
    let unit = |q: [f32; 2]| [(q[0] + 1.0) / 2.0, (q[1] + 1.0) / 2.0];
    let mut vertices = Vec::new();
    let mut indices = Vec::new();
    let n = ring.len();

    for (w, nw) in [(0.0, -1.0), (1.0, 1.0)] {
        let base = vertices.len() as u16;
        vertices.push([0.5, 0.5, w, 0.0, 0.0, nw, 1.0, 1.0, 1.0, 1.0]);
        for q in &ring {
            let [u, v] = unit(*q);
            vertices.push([u, v, w, 0.0, 0.0, nw, 0.0, 1.0, 1.0, 1.0]);
        }
        for i in 0..n as u16 {
            let (a, b) = (base + 1 + i, base + 1 + (i + 1) % n as u16);
            if nw > 0.0 {
                indices.extend([base, a, b]);
            } else {
                indices.extend([base, b, a]);
            }
        }
    }

    for i in 0..n {
        let (p0, p1) = (ring[i], ring[(i + 1) % n]);
        let flat = {
            let (dx, dy) = (p1[0] - p0[0], p1[1] - p0[1]);
            let len = (dx * dx + dy * dy).sqrt();
            [dy / len, -dx / len]
        };
        let normal = |q: [f32; 2]| if smooth { q } else { flat };
        let base = vertices.len() as u16;
        for (q, s, w) in [
            (p0, 0.0, 0.0),
            (p1, 1.0, 0.0),
            (p1, 1.0, 1.0),
            (p0, 0.0, 1.0),
        ] {
            let [u, v] = unit(q);
            let [nu, nv] = normal(q);
            // Seams between a smooth profile's side quads are not edges.
            let (s0, s1) = if smooth { (1.0, 1.0) } else { (s, 1.0 - s) };
            vertices.push([u, v, w, nu, nv, 0.0, s0, s1, w, 1.0 - w]);
        }
        indices.extend([base, base + 1, base + 2, base, base + 2, base + 3]);
    }
    MeshData { vertices, indices }
}

const SPHERE_SLICES: usize = 32;
const SPHERE_STACKS: usize = 16;

/// A latitude-longitude sphere in the unit cube with radial normals and no
/// edges, so only its silhouette glows.
fn sphere() -> MeshData {
    use std::f32::consts::{PI, TAU};
    let mut vertices = Vec::new();
    for i in 0..=SPHERE_STACKS {
        let phi = PI * i as f32 / SPHERE_STACKS as f32;
        for j in 0..=SPHERE_SLICES {
            let theta = TAU * j as f32 / SPHERE_SLICES as f32;
            let n = [phi.sin() * theta.cos(), phi.sin() * theta.sin(), -phi.cos()];
            let [x, y, z] = n.map(|c| (c + 1.0) / 2.0);
            vertices.push([x, y, z, n[0], n[1], n[2], 1.0, 1.0, 1.0, 1.0]);
        }
    }
    let row = SPHERE_SLICES as u16 + 1;
    let mut indices = Vec::new();
    for i in 0..SPHERE_STACKS as u16 {
        for j in 0..SPHERE_SLICES as u16 {
            let (a, b) = (i * row + j, (i + 1) * row + j);
            // Skip the triangles that collapse at the poles.
            if i > 0 {
                indices.extend([a, a + 1, b]);
            }
            if i + 1 < SPHERE_STACKS as u16 {
                indices.extend([a + 1, b + 1, b]);
            }
        }
    }
    MeshData { vertices, indices }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Every triangle winds counter-clockwise seen from outside: its face
    /// normal points the same way as the vertex normals.
    #[test]
    fn every_triangle_faces_outward() {
        for p in OUTLINES {
            let m = build(p);
            for t in m.indices.chunks(3) {
                let v = |i: u16| glam::Vec3::from_slice(&m.vertices[i as usize][..3]);
                let face = (v(t[1]) - v(t[0])).cross(v(t[2]) - v(t[0]));
                let n = glam::Vec3::from_slice(&m.vertices[t[0] as usize][3..6]);
                assert!(face.dot(n) > 0.0, "{p:?} triangle {t:?}");
            }
        }
    }

    /// Outline corners sit on an edge and fan centres never do. Prisms get
    /// vertical creases; the cylinder's side seams stay dark.
    #[test]
    fn edge_coordinates_vanish_on_true_edges_only() {
        for p in OUTLINES.into_iter().filter(|p| *p != Outline::Sphere) {
            let m = build(p);
            let on_edge = |v: &&Vertex| v[6..].contains(&0.0);
            let is_cap = |v: &&Vertex| v[5] != 0.0;
            let is_centre = |v: &&Vertex| is_cap(v) && v[0] == 0.5 && v[1] == 0.5;
            let centres: Vec<_> = m.vertices.iter().filter(is_centre).collect();
            assert_eq!(centres.len(), 2, "{p:?}");
            assert!(!centres.iter().any(on_edge), "{p:?} fan centre");
            let ring = m.vertices.iter().filter(|v| is_cap(v) && !is_centre(v));
            assert!(ring.clone().all(|v| on_edge(&v)), "{p:?} cap rim");
            let creases = m
                .vertices
                .iter()
                .filter(|v| !is_cap(v) && (v[6] == 0.0 || v[7] == 0.0))
                .count();
            assert_eq!(creases > 0, p != Outline::Ellipse, "{p:?} creases");
        }
    }
}
