use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};

use eframe::egui::{Pos2, Rect, Vec2};
use rayon::prelude::*;

#[derive(Debug, Clone, Copy)]
pub struct Camera {
    pub center: Vec2,
    pub zoom: f32,
}

impl Default for Camera {
    fn default() -> Self {
        Self {
            center: Vec2::ZERO,
            zoom: 1.0,
        }
    }
}

impl Camera {
    pub const MIN_ZOOM: f32 = 0.006;
    pub const MAX_ZOOM: f32 = 8.0;

    pub fn world_to_screen(&self, world: Vec2, rect: Rect) -> Pos2 {
        let rel = (world - self.center) * self.zoom;
        rect.center() + rel
    }

    pub fn screen_to_world(&self, screen: Pos2, rect: Rect) -> Vec2 {
        (screen - rect.center()) / self.zoom + self.center
    }

    pub fn zoom_at(&mut self, screen_pos: Pos2, rect: Rect, factor: f32) {
        let before = self.screen_to_world(screen_pos, rect);
        self.zoom = (self.zoom * factor).clamp(Self::MIN_ZOOM, Self::MAX_ZOOM);
        let after = self.screen_to_world(screen_pos, rect);
        self.center += before - after;
    }

    pub fn fit_points(&mut self, points: &[Vec2], rect: Rect) {
        if points.is_empty() || rect.width() <= 1.0 || rect.height() <= 1.0 {
            *self = Self::default();
            return;
        }
        let mut min_x = f32::INFINITY;
        let mut max_x = f32::NEG_INFINITY;
        let mut min_y = f32::INFINITY;
        let mut max_y = f32::NEG_INFINITY;
        for p in points {
            min_x = min_x.min(p.x);
            max_x = max_x.max(p.x);
            min_y = min_y.min(p.y);
            max_y = max_y.max(p.y);
        }
        self.center = Vec2::new((min_x + max_x) * 0.5, (min_y + max_y) * 0.5);
        let span_x = (max_x - min_x).max(160.0);
        let span_y = (max_y - min_y).max(160.0);
        let pad = 0.88;
        let zx = (rect.width() * pad) / span_x;
        let zy = (rect.height() * pad) / span_y;
        self.zoom = zx.min(zy).clamp(Self::MIN_ZOOM, 1.5);
    }
}

#[derive(Debug, Clone)]
pub struct LayoutState {
    pub positions: Vec<Vec2>,
    pub velocities: Vec<Vec2>,
    pub pinned: Vec<bool>,
    pub running: bool,
    pub temperature: f32,
    degrees: Vec<usize>,
    forces: Vec<Vec2>,
}

impl Default for LayoutState {
    fn default() -> Self {
        Self {
            positions: Vec::new(),
            velocities: Vec::new(),
            pinned: Vec::new(),
            running: true,
            temperature: 1.0,
            degrees: Vec::new(),
            forces: Vec::new(),
        }
    }
}

impl LayoutState {
    pub fn seed_for_nodes(
        &mut self,
        count: usize,
        group_keys: &[&str],
        degrees: &[usize],
        root_index: Option<usize>,
    ) {
        self.positions.clear();
        self.velocities.clear();
        self.pinned.clear();
        self.positions.reserve(count);
        self.velocities.resize(count, Vec2::ZERO);
        self.pinned.resize(count, false);

        let golden_angle = std::f32::consts::PI * (3.0 - 5.0_f32.sqrt());
        let connected_count = (0..count)
            .filter(|&i| degrees.get(i).copied().unwrap_or(0) > 0 || root_index == Some(i))
            .count();

        let core_count = if connected_count > 0 {
            connected_count
        } else {
            count
        };
        let spread = 105.0 * (core_count.max(1) as f32).sqrt().clamp(3.0, 95.0);
        let outer_start = spread * 1.12 + 160.0;

        let mut conn_seq = 0usize;
        let mut unconn_seq = 0usize;

        for i in 0..count {
            if root_index == Some(i) {
                self.positions.push(Vec2::ZERO);
                conn_seq += 1;
                continue;
            }
            let deg = degrees.get(i).copied().unwrap_or(0);
            if connected_count > 0 && deg == 0 {
                unconn_seq += 1;
                let r = outer_start + 54.0 * (unconn_seq as f32).sqrt();
                let theta = (unconn_seq as f32) * golden_angle;
                self.positions
                    .push(Vec2::new(theta.cos() * r, theta.sin() * r));
            } else {
                conn_seq += 1;
                let group = group_keys.get(i).copied().unwrap_or("");
                let group_angle = hash_to_unit(group) * std::f32::consts::TAU;
                let group_center =
                    Vec2::new(group_angle.cos(), group_angle.sin()) * (spread * 0.55);

                let r = 56.0 * (conn_seq as f32).sqrt();
                let theta = (conn_seq as f32) * golden_angle;
                let local = Vec2::new(theta.cos() * r, theta.sin() * r);
                self.positions.push(group_center + local * 0.85);
            }
        }

        self.running = count > 1;
        self.temperature = 1.0;
    }

    pub fn reheat(&mut self) {
        self.temperature = 0.85;
        self.running = true;
    }

    pub fn reheat_gentle(&mut self) {
        self.temperature = self.temperature.max(0.72);
        self.running = true;
    }

    pub fn step(&mut self, edges: &[(usize, usize)]) -> bool {
        self.step_with_expand(edges, 0.0)
    }

    pub fn step_with_expand(&mut self, edges: &[(usize, usize)], expand_slider: f32) -> bool {
        let n = self.positions.len();
        if !self.running || n <= 1 {
            return false;
        }
        if self.temperature < 0.015 {
            self.running = false;
            return false;
        }

        let t = expand_slider.clamp(-1.0, 1.0);
        let repulsion_k = 24_000.0_f32 * 12.0_f32.powf(t);
        let spring_k = if t >= 0.0 {
            0.020_f32 * 0.25_f32.powf(t)
        } else {
            0.020_f32 * 3.0_f32.powf(-t)
        };
        let ideal_len = 230.0_f32 * 3.5_f32.powf(t);
        let min_pair_len = 115.0_f32 * 4.0_f32.powf(t);
        let min_pair_push = 0.08_f32 * 2.5_f32.powf(t.max(0.0));
        let base_gravity = if n > 4000 { 0.0012 } else { 0.0032 };
        let gravity_k = if t >= 0.0 {
            base_gravity * 0.35_f32.powf(t)
        } else {
            base_gravity * 2.5_f32.powf(-t)
        };
        let damping = 0.82_f32;
        let max_step = 70.0 * 2.5_f32.powf(t.max(0.0)) * self.temperature.clamp(0.15, 1.0);
        let softening_sq = 140.0_f32;
        let (theta, max_depth) = if n > 6000 {
            (1.15_f32, 10usize)
        } else if n > 1500 {
            (0.92_f32, 12usize)
        } else {
            (0.72_f32, 16usize)
        };

        self.degrees.clear();
        self.degrees.resize(n, 1);
        for &(u, v) in edges {
            if u < n && v < n && u != v {
                self.degrees[u] += 1;
                self.degrees[v] += 1;
            }
        }

        let tree = QuadTree::build(&self.positions, max_depth);
        let positions = &self.positions;
        self.forces.clear();
        self.forces.resize(n, Vec2::ZERO);
        self.forces
            .par_iter_mut()
            .enumerate()
            .for_each(|(i, out)| {
                let p = positions[i];
                let mut f = tree.repulsion_force(p, repulsion_k, theta, softening_sq);
                f -= p * gravity_k;
                *out = f;
            });

        let hub_len_scale = 3.5_f32.powf(t);
        let deg = &self.degrees;
        let positions = &self.positions;
        let forces = &mut self.forces;
        for &(u, v) in edges {
            if u == v || u >= n || v >= n {
                continue;
            }
            let delta = positions[v] - positions[u];
            let dist = delta.length().max(1.0);
            let dir = delta / dist;
            let hub_scale = (deg[u].max(deg[v]) as f32).sqrt();
            let target_len = ideal_len + (hub_scale - 1.0) * 32.0 * hub_len_scale;
            let mut pull = (dist - target_len) * (spring_k / hub_scale);
            if dist < min_pair_len {
                pull -= (min_pair_len - dist) * min_pair_push;
            }
            let f = dir * pull;
            forces[u] += f;
            forces[v] -= f;
        }

        let mut max_move = 0.0_f32;
        for i in 0..n {
            if self.pinned[i] {
                self.velocities[i] = Vec2::ZERO;
                continue;
            }
            let force = self.forces[i];
            let mut vel = (self.velocities[i] + force * 0.45) * damping;
            let speed = vel.length();
            let step_len = if speed > max_step {
                vel *= max_step / speed;
                max_step
            } else {
                speed
            };
            self.velocities[i] = vel;
            self.positions[i] += vel;
            max_move = max_move.max(step_len);
        }

        self.temperature *= if n > 4000 { 0.96 } else { 0.988 };
        if max_move < 0.12 && self.temperature < 0.25 {
            self.running = false;
            return false;
        }
        true
    }
}

fn hash_to_unit(s: &str) -> f32 {
    let mut h = DefaultHasher::new();
    s.hash(&mut h);
    let val = h.finish() & 0xFFFF;
    (val as f32) / 65536.0
}

struct QuadNode {
    center_x: f32,
    center_y: f32,
    half_size: f32,
    mass: f32,
    com_x: f32,
    com_y: f32,
    point: Option<Vec2>,
    children: [Option<usize>; 4],
}

struct QuadTree {
    nodes: Vec<QuadNode>,
}

impl QuadTree {
    fn build(points: &[Vec2], max_depth: usize) -> Self {
        let mut min_x = f32::INFINITY;
        let mut max_x = f32::NEG_INFINITY;
        let mut min_y = f32::INFINITY;
        let mut max_y = f32::NEG_INFINITY;
        for p in points {
            min_x = min_x.min(p.x);
            max_x = max_x.max(p.x);
            min_y = min_y.min(p.y);
            max_y = max_y.max(p.y);
        }
        let cx = (min_x + max_x) * 0.5;
        let cy = (min_y + max_y) * 0.5;
        let half = ((max_x - min_x).max(max_y - min_y) * 0.5).max(64.0) + 16.0;

        let mut tree = Self {
            nodes: Vec::with_capacity(points.len() * 2 + 1),
        };
        tree.nodes.push(QuadNode {
            center_x: cx,
            center_y: cy,
            half_size: half,
            mass: 0.0,
            com_x: 0.0,
            com_y: 0.0,
            point: None,
            children: [None; 4],
        });
        for &p in points {
            tree.insert(0, p, 0, max_depth);
        }
        tree
    }

    fn insert(&mut self, idx: usize, p: Vec2, depth: usize, max_depth: usize) {
        let total_mass = self.nodes[idx].mass + 1.0;
        self.nodes[idx].com_x = (self.nodes[idx].com_x * self.nodes[idx].mass + p.x) / total_mass;
        self.nodes[idx].com_y = (self.nodes[idx].com_y * self.nodes[idx].mass + p.y) / total_mass;
        self.nodes[idx].mass = total_mass;

        if depth >= max_depth {
            return;
        }

        if self.nodes[idx].children.iter().all(Option::is_none) {
            if let Some(existing) = self.nodes[idx].point.take() {
                if (existing - p).length_sq() < 0.01 {
                    self.nodes[idx].point = Some(existing);
                    return;
                }
                self.push_to_child(idx, existing, depth + 1, max_depth);
                self.push_to_child(idx, p, depth + 1, max_depth);
            } else if total_mass <= 1.5 {
                self.nodes[idx].point = Some(p);
            }
        } else {
            self.push_to_child(idx, p, depth + 1, max_depth);
        }
    }

    fn push_to_child(&mut self, parent: usize, p: Vec2, depth: usize, max_depth: usize) {
        let cx = self.nodes[parent].center_x;
        let cy = self.nodes[parent].center_y;
        let half = self.nodes[parent].half_size * 0.5;
        let right = p.x >= cx;
        let bottom = p.y >= cy;
        let quad = (usize::from(bottom) << 1) | usize::from(right);
        let child_idx = match self.nodes[parent].children[quad] {
            Some(c) => c,
            None => {
                let child_cx = if right { cx + half } else { cx - half };
                let child_cy = if bottom { cy + half } else { cy - half };
                let c = self.nodes.len();
                self.nodes.push(QuadNode {
                    center_x: child_cx,
                    center_y: child_cy,
                    half_size: half,
                    mass: 0.0,
                    com_x: 0.0,
                    com_y: 0.0,
                    point: None,
                    children: [None; 4],
                });
                self.nodes[parent].children[quad] = Some(c);
                c
            }
        };
        self.insert(child_idx, p, depth, max_depth);
    }

    fn repulsion_force(&self, target: Vec2, k: f32, theta: f32, softening_sq: f32) -> Vec2 {
        let mut force = Vec2::ZERO;
        let mut stack = [0usize; 64];
        let mut sp = 1usize;
        let mut spill: Vec<usize> = Vec::new();

        while sp > 0 || !spill.is_empty() {
            let idx = if sp > 0 {
                sp -= 1;
                stack[sp]
            } else {
                match spill.pop() {
                    Some(i) => i,
                    None => break,
                }
            };
            let node = &self.nodes[idx];
            if node.mass == 0.0 {
                continue;
            }
            let dx = target.x - node.com_x;
            let dy = target.y - node.com_y;
            let dist_sq = dx * dx + dy * dy + softening_sq;
            let dist = dist_sq.sqrt();

            let is_leaf = node.children.iter().all(Option::is_none);
            if is_leaf {
                if node.mass > 1.0 || dist_sq > softening_sq + 0.01 {
                    let mag = (k * node.mass) / dist_sq;
                    force.x += (dx / dist) * mag;
                    force.y += (dy / dist) * mag;
                }
            } else if (node.half_size * 2.0) / dist < theta {
                let mag = (k * node.mass) / dist_sq;
                force.x += (dx / dist) * mag;
                force.y += (dy / dist) * mag;
            } else {
                for child in node.children.into_iter().flatten() {
                    if sp < stack.len() {
                        stack[sp] = child;
                        sp += 1;
                    } else {
                        spill.push(child);
                    }
                }
            }
        }
        force
    }
}

pub fn hit_test_node(
    screen_pos: Pos2,
    rect: Rect,
    camera: &Camera,
    positions: &[Vec2],
    radii: &[f32],
    visible: &[bool],
) -> Option<usize> {
    let mut best: Option<(usize, f32)> = None;
    for (i, &pos) in positions.iter().enumerate() {
        if !visible.get(i).copied().unwrap_or(true) {
            continue;
        }
        let center = camera.world_to_screen(pos, rect);
        let r = (radii.get(i).copied().unwrap_or(6.0) * camera.zoom).clamp(5.0, 26.0) + 4.0;
        let d2 = (screen_pos - center).length_sq();
        if d2 <= r * r && best.is_none_or(|(_, best_d2)| d2 < best_d2) {
            best = Some((i, d2));
        }
    }
    best.map(|(idx, _)| idx)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn camera_world_screen_round_trip_and_zoom_keeps_cursor_pinned() {
        let rect = Rect::from_min_size(Pos2::new(100.0, 50.0), Vec2::new(800.0, 600.0));
        let mut cam = Camera::default();
        let cursor = Pos2::new(620.0, 280.0);
        let world_before = cam.screen_to_world(cursor, rect);
        cam.zoom_at(cursor, rect, 1.5);
        let world_after = cam.screen_to_world(cursor, rect);
        assert!((world_before - world_after).length() < 1e-3);
    }

    #[test]
    fn force_layout_separates_overlapping_nodes_and_settles() {
        let mut layout = LayoutState::default();
        layout.seed_for_nodes(6, &["a", "a", "b", "b", "c", "c"], &[1, 2, 2, 2, 2, 1], Some(0));
        let edges = vec![(0, 1), (1, 2), (2, 3), (3, 4), (4, 5)];
        for _ in 0..120 {
            layout.step(&edges);
        }
        for i in 0..layout.positions.len() {
            assert!(layout.positions[i].x.is_finite());
            assert!(layout.positions[i].y.is_finite());
        }
        let dist = (layout.positions[0] - layout.positions[5]).length();
        assert!(dist > 10.0, "expected nodes to spread apart, dist={dist}");
    }

    #[test]
    fn hit_test_respects_visibility() {
        let rect = Rect::from_min_size(Pos2::ZERO, Vec2::new(400.0, 400.0));
        let cam = Camera::default();
        let positions = vec![Vec2::ZERO, Vec2::ZERO];
        let radii = vec![8.0, 8.0];
        let visible = vec![false, true];
        let hit = hit_test_node(rect.center(), rect, &cam, &positions, &radii, &visible);
        assert_eq!(hit, Some(1));
    }
}
