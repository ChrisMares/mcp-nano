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
    pub base_positions: Vec<Vec2>,
    pub velocities: Vec<Vec2>,
    pub pinned: Vec<bool>,
    pub running: bool,
    pub temperature: f32,
    expand_scale: f32,
    expand_origin: Vec2,
    degrees: Vec<usize>,
    forces: Vec<Vec2>,
    prev_dirs: Vec<Vec2>,
    step_scales: Vec<f32>,
}

impl Default for LayoutState {
    fn default() -> Self {
        Self {
            positions: Vec::new(),
            base_positions: Vec::new(),
            velocities: Vec::new(),
            pinned: Vec::new(),
            running: true,
            temperature: 1.0,
            expand_scale: 1.0,
            expand_origin: Vec2::ZERO,
            degrees: Vec::new(),
            forces: Vec::new(),
            prev_dirs: Vec::new(),
            step_scales: Vec::new(),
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
        self.base_positions.clear();
        self.positions.clear();
        self.velocities.clear();
        self.pinned.clear();
        self.prev_dirs.clear();
        self.step_scales.clear();
        self.base_positions.reserve(count);
        self.positions.reserve(count);
        self.velocities.resize(count, Vec2::ZERO);
        self.pinned.resize(count, false);
        self.prev_dirs.resize(count, Vec2::ZERO);
        self.step_scales.resize(count, 1.0);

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
                self.base_positions.push(Vec2::ZERO);
                conn_seq += 1;
                continue;
            }
            let deg = degrees.get(i).copied().unwrap_or(0);
            if connected_count > 0 && deg == 0 {
                unconn_seq += 1;
                let r = outer_start + 54.0 * (unconn_seq as f32).sqrt();
                let theta = (unconn_seq as f32) * golden_angle;
                self.base_positions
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
                self.base_positions.push(group_center + local * 0.85);
            }
        }

        self.expand_scale = 1.0;
        self.expand_origin = centroid(&self.base_positions);
        self.positions.extend_from_slice(&self.base_positions);
        self.running = count > 1;
        self.temperature = 1.0;
    }

    pub fn reheat(&mut self) {
        self.temperature = 0.75;
        self.velocities.fill(Vec2::ZERO);
        self.prev_dirs.fill(Vec2::ZERO);
        self.step_scales.fill(1.0);
        self.running = self.positions.len() > 1;
    }

    pub fn push_node(&mut self, pos: Vec2, pinned: bool) {
        let scale = self.expand_scale.max(1e-4);
        let base_pos = self.expand_origin + (pos - self.expand_origin) / scale;
        self.positions.push(pos);
        self.base_positions.push(base_pos);
        self.velocities.push(Vec2::ZERO);
        self.pinned.push(pinned);
        self.prev_dirs.push(Vec2::ZERO);
        self.step_scales.push(1.0);
    }

    pub fn truncate(&mut self, len: usize) {
        self.positions.truncate(len);
        self.base_positions.truncate(len);
        self.velocities.truncate(len);
        self.pinned.truncate(len);
        self.prev_dirs.truncate(len);
        self.step_scales.truncate(len);
    }

    pub fn move_node(&mut self, idx: usize, delta_world: Vec2) {
        let scale = self.expand_scale.max(1e-4);
        if let Some(pos) = self.positions.get_mut(idx) {
            *pos += delta_world;
        }
        if let Some(base) = self.base_positions.get_mut(idx) {
            *base += delta_world / scale;
        }
        if let Some(vel) = self.velocities.get_mut(idx) {
            *vel = Vec2::ZERO;
        }
        if let Some(prev) = self.prev_dirs.get_mut(idx) {
            *prev = Vec2::ZERO;
        }
        if let Some(sc) = self.step_scales.get_mut(idx) {
            *sc = 1.0;
        }
    }

    pub fn apply_expand_scale(&mut self, expand_slider: f32) -> (Vec2, f32) {
        let new_scale = 3.0_f32.powf(expand_slider.clamp(-1.0, 1.0));
        if (self.expand_scale - 1.0).abs() < 1e-6 && (new_scale - 1.0).abs() > 1e-6 {
            self.expand_origin = centroid(&self.base_positions);
        }
        let old_scale = self.expand_scale.max(1e-4);
        let ratio = new_scale / old_scale;
        self.expand_scale = new_scale;
        let origin = self.expand_origin;
        for (pos, &base) in self.positions.iter_mut().zip(self.base_positions.iter()) {
            *pos = origin + (base - origin) * new_scale;
        }
        (origin, ratio)
    }

    pub fn settle_added_nodes(
        &mut self,
        start_idx: usize,
        edges: &[(usize, usize)],
        iterations: usize,
    ) {
        let n = self.base_positions.len();
        if start_idx >= n || n <= 1 || iterations == 0 {
            return;
        }

        let repulsion_k = 24_000.0_f32;
        let spring_k = 0.020_f32;
        let ideal_len = 230.0_f32;
        let min_pair_len = 115.0_f32;
        let min_pair_push = 0.08_f32;
        let gravity_k = if n > 4000 { 0.0012 } else { 0.0032 };
        let softening_sq = 140.0_f32;

        self.degrees.clear();
        self.degrees.resize(n, 1);
        for &(u, v) in edges {
            if u < n && v < n && u != v {
                self.degrees[u] += 1;
                self.degrees[v] += 1;
            }
        }

        let added = n - start_idx;
        let mut local_forces = vec![Vec2::ZERO; added];
        let mut local_vel = vec![Vec2::ZERO; added];
        let mut local_prev = vec![Vec2::ZERO; added];
        let mut local_scale = vec![1.0_f32; added];
        let mut temp = 0.75_f32;

        for _ in 0..iterations {
            let max_step = 55.0 * temp.clamp(0.05, 1.0);
            local_forces.fill(Vec2::ZERO);

            for (offset, out) in local_forces.iter_mut().enumerate() {
                let i = start_idx + offset;
                let p = self.base_positions[i];
                let mut f = -p * gravity_k;
                for (j, &q) in self.base_positions.iter().enumerate() {
                    if j == i {
                        continue;
                    }
                    let dx = p.x - q.x;
                    let dy = p.y - q.y;
                    let dist_sq = dx * dx + dy * dy + softening_sq;
                    let dist = dist_sq.sqrt();
                    let mag = repulsion_k / dist_sq;
                    f.x += (dx / dist) * mag;
                    f.y += (dy / dist) * mag;
                }
                *out = f;
            }

            for &(u, v) in edges {
                if u == v || u >= n || v >= n || (u < start_idx && v < start_idx) {
                    continue;
                }
                let delta = self.base_positions[v] - self.base_positions[u];
                let dist = delta.length().max(1.0);
                let dir = delta / dist;
                let hub_scale = (self.degrees[u].max(self.degrees[v]) as f32).sqrt();
                let target_len = ideal_len + (hub_scale - 1.0) * 32.0;
                let mut pull = (dist - target_len) * (spring_k / hub_scale);
                if dist < min_pair_len {
                    pull -= (min_pair_len - dist) * min_pair_push;
                }
                let f = dir * pull;
                if u >= start_idx {
                    local_forces[u - start_idx] += f;
                }
                if v >= start_idx {
                    local_forces[v - start_idx] -= f;
                }
            }

            let mut max_move = 0.0_f32;
            for offset in 0..added {
                let i = start_idx + offset;
                if self.pinned[i] {
                    continue;
                }
                let force = local_forces[offset];
                let force_len = force.length();
                if force_len < 1e-4 || !force_len.is_finite() {
                    local_vel[offset] = Vec2::ZERO;
                    continue;
                }
                let dir = force / force_len;
                let prev = local_prev[offset];
                if prev.length_sq() > 0.25 {
                    let alignment = dir.dot(prev);
                    if alignment < 0.0 {
                        local_vel[offset] = Vec2::ZERO;
                        local_scale[offset] = (local_scale[offset] * 0.45).max(0.08);
                    } else if alignment > 0.7 {
                        local_scale[offset] = (local_scale[offset] * 1.12).min(1.0);
                    } else {
                        local_scale[offset] = (local_scale[offset] * 0.85).max(0.15);
                    }
                }
                local_prev[offset] = dir;

                let mut vel = local_vel[offset] * 0.28 + force * (0.62 * local_scale[offset]);
                let speed = vel.length();
                let step_len = if speed > max_step {
                    vel *= max_step / speed;
                    max_step
                } else {
                    speed
                };
                local_vel[offset] = vel;
                self.base_positions[i] += vel;
                max_move = max_move.max(step_len);
            }

            temp *= 0.92;
            if max_move < 0.35 {
                break;
            }
        }

        let origin = self.expand_origin;
        let scale = self.expand_scale;
        for i in start_idx..n {
            self.positions[i] = origin + (self.base_positions[i] - origin) * scale;
            self.velocities[i] = Vec2::ZERO;
            self.prev_dirs[i] = Vec2::ZERO;
            self.step_scales[i] = 1.0;
        }
    }

    pub fn step(&mut self, edges: &[(usize, usize)]) -> bool {
        let n = self.base_positions.len();
        if !self.running || n <= 1 {
            return false;
        }
        if self.temperature < 0.018 {
            self.velocities.fill(Vec2::ZERO);
            self.running = false;
            return false;
        }

        let repulsion_k = 24_000.0_f32;
        let spring_k = 0.020_f32;
        let ideal_len = 230.0_f32;
        let min_pair_len = 115.0_f32;
        let min_pair_push = 0.08_f32;
        let gravity_k = if n > 4000 { 0.0012 } else { 0.0032 };
        let max_step = 65.0 * self.temperature.clamp(0.03, 1.0);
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

        let tree = QuadTree::build(&self.base_positions, max_depth);
        let base_positions = &self.base_positions;
        self.forces.clear();
        self.forces.resize(n, Vec2::ZERO);
        self.forces
            .par_iter_mut()
            .enumerate()
            .for_each(|(i, out)| {
                let p = base_positions[i];
                let mut f = tree.repulsion_force(p, repulsion_k, theta, softening_sq);
                f -= p * gravity_k;
                *out = f;
            });

        let deg = &self.degrees;
        let base_positions = &self.base_positions;
        let forces = &mut self.forces;
        for &(u, v) in edges {
            if u == v || u >= n || v >= n {
                continue;
            }
            let delta = base_positions[v] - base_positions[u];
            let dist = delta.length().max(1.0);
            let dir = delta / dist;
            let hub_scale = (deg[u].max(deg[v]) as f32).sqrt();
            let target_len = ideal_len + (hub_scale - 1.0) * 32.0;
            let mut pull = (dist - target_len) * (spring_k / hub_scale);
            if dist < min_pair_len {
                pull -= (min_pair_len - dist) * min_pair_push;
            }
            let f = dir * pull;
            forces[u] += f;
            forces[v] -= f;
        }

        let mut max_move = 0.0_f32;
        let mut sum_move_sq = 0.0_f32;
        let mut free_count = 0usize;
        for i in 0..n {
            if self.pinned[i] {
                self.velocities[i] = Vec2::ZERO;
                self.prev_dirs[i] = Vec2::ZERO;
                continue;
            }
            free_count += 1;
            let force = self.forces[i];
            let force_len = force.length();
            if force_len < 1e-4 || !force_len.is_finite() {
                self.velocities[i] = Vec2::ZERO;
                continue;
            }
            let dir = force / force_len;
            let prev_dir = self.prev_dirs[i];
            if prev_dir.length_sq() > 0.25 {
                let alignment = dir.dot(prev_dir);
                if alignment < 0.0 {
                    self.velocities[i] = Vec2::ZERO;
                    self.step_scales[i] = (self.step_scales[i] * 0.45).max(0.08);
                } else if alignment > 0.7 {
                    self.step_scales[i] = (self.step_scales[i] * 1.12).min(1.0);
                } else {
                    self.step_scales[i] = (self.step_scales[i] * 0.85).max(0.15);
                }
            }
            self.prev_dirs[i] = dir;

            let mut vel = self.velocities[i] * 0.28 + force * (0.62 * self.step_scales[i]);
            let speed = vel.length();
            let step_len = if speed > max_step {
                vel *= max_step / speed;
                max_step
            } else {
                speed
            };
            self.velocities[i] = vel;
            self.base_positions[i] += vel;
            max_move = max_move.max(step_len);
            sum_move_sq += step_len * step_len;
        }

        if (self.expand_scale - 1.0).abs() < 1e-6 {
            self.positions.copy_from_slice(&self.base_positions);
        } else {
            let origin = self.expand_origin;
            let scale = self.expand_scale;
            for i in 0..n {
                self.positions[i] = origin + (self.base_positions[i] - origin) * scale;
            }
        }

        self.temperature *= if n > 8000 {
            0.92
        } else if n > 2500 {
            0.935
        } else {
            0.948
        };
        let rms_move = if free_count > 0 {
            (sum_move_sq / free_count as f32).sqrt()
        } else {
            0.0
        };
        if (max_move < 0.35 && self.temperature < 0.45)
            || (rms_move < 0.18 && self.temperature < 0.25)
            || self.temperature < 0.018
        {
            self.velocities.fill(Vec2::ZERO);
            self.running = false;
            return false;
        }
        true
    }
}

fn centroid(points: &[Vec2]) -> Vec2 {
    if points.is_empty() {
        return Vec2::ZERO;
    }
    let mut sum = Vec2::ZERO;
    for &p in points {
        sum += p;
    }
    sum / (points.len() as f32)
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
    point_x: f32,
    point_y: f32,
    has_point: bool,
    has_children: bool,
    children: [u32; 4],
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
            point_x: 0.0,
            point_y: 0.0,
            has_point: false,
            has_children: false,
            children: [0; 4],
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

        if !self.nodes[idx].has_children {
            if self.nodes[idx].has_point {
                let existing = Vec2::new(self.nodes[idx].point_x, self.nodes[idx].point_y);
                if (existing - p).length_sq() < 0.01 {
                    return;
                }
                self.nodes[idx].has_point = false;
                self.push_to_child(idx, existing, depth + 1, max_depth);
                self.push_to_child(idx, p, depth + 1, max_depth);
            } else if total_mass <= 1.5 {
                self.nodes[idx].point_x = p.x;
                self.nodes[idx].point_y = p.y;
                self.nodes[idx].has_point = true;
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
        let existing_child = self.nodes[parent].children[quad];
        let child_idx = if existing_child != 0 {
            existing_child as usize
        } else {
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
                point_x: 0.0,
                point_y: 0.0,
                has_point: false,
                has_children: false,
                children: [0; 4],
            });
            self.nodes[parent].children[quad] = c as u32;
            self.nodes[parent].has_children = true;
            c
        };
        self.insert(child_idx, p, depth, max_depth);
    }

    fn repulsion_force(&self, target: Vec2, k: f32, theta: f32, softening_sq: f32) -> Vec2 {
        let mut force = Vec2::ZERO;
        let mut stack = [0usize; 64];
        let mut sp = 1usize;
        let mut spill: Vec<usize> = Vec::new();
        let theta_sq = theta * theta;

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

            if !node.has_children {
                if node.mass > 1.0 || dist_sq > softening_sq + 0.01 {
                    let inv_dist = dist_sq.sqrt().recip();
                    let mag = (k * node.mass) / dist_sq * inv_dist;
                    force.x += dx * mag;
                    force.y += dy * mag;
                }
            } else {
                let width = node.half_size * 2.0;
                if width * width < theta_sq * dist_sq {
                    let inv_dist = dist_sq.sqrt().recip();
                    let mag = (k * node.mass) / dist_sq * inv_dist;
                    force.x += dx * mag;
                    force.y += dy * mag;
                } else {
                    for &child in &node.children {
                        if child != 0 {
                            let c = child as usize;
                            if sp < stack.len() {
                                stack[sp] = c;
                                sp += 1;
                            } else {
                                spill.push(c);
                            }
                        }
                    }
                }
            }
        }
        force
    }
}

#[derive(Debug, Default)]
pub struct SpatialGrid {
    min_x: f32,
    min_y: f32,
    inv_cell_x: f32,
    inv_cell_y: f32,
    cols: usize,
    rows: usize,
    cell_offsets: Vec<usize>,
    entries: Vec<usize>,
    built_rev: u64,
}

impl SpatialGrid {
    pub fn ensure_built(&mut self, positions: &[Vec2], geometry_rev: u64) {
        if self.built_rev == geometry_rev && self.entries.len() == positions.len() {
            return;
        }
        self.built_rev = geometry_rev;
        let n = positions.len();
        if n == 0 {
            self.cols = 0;
            self.rows = 0;
            self.cell_offsets.clear();
            self.entries.clear();
            return;
        }
        let mut min_x = f32::INFINITY;
        let mut max_x = f32::NEG_INFINITY;
        let mut min_y = f32::INFINITY;
        let mut max_y = f32::NEG_INFINITY;
        for &p in positions {
            min_x = min_x.min(p.x);
            max_x = max_x.max(p.x);
            min_y = min_y.min(p.y);
            max_y = max_y.max(p.y);
        }
        let span_x = (max_x - min_x).max(1.0);
        let span_y = (max_y - min_y).max(1.0);
        let side = (n as f32).sqrt().ceil().clamp(8.0, 128.0) as usize;
        self.cols = side;
        self.rows = side;
        self.min_x = min_x;
        self.min_y = min_y;
        self.inv_cell_x = side as f32 / span_x;
        self.inv_cell_y = side as f32 / span_y;

        let num_cells = self.cols * self.rows;
        self.cell_offsets.clear();
        self.cell_offsets.resize(num_cells + 1, 0);

        for &p in positions {
            let c = self.cell_index(p.x, p.y);
            self.cell_offsets[c + 1] += 1;
        }
        for c in 0..num_cells {
            self.cell_offsets[c + 1] += self.cell_offsets[c];
        }

        let mut cursor = self.cell_offsets[..num_cells].to_vec();
        self.entries.resize(n, 0);
        for (i, &p) in positions.iter().enumerate() {
            let c = self.cell_index(p.x, p.y);
            let slot = cursor[c];
            self.entries[slot] = i;
            cursor[c] = slot + 1;
        }
    }

    #[inline]
    fn cell_index(&self, x: f32, y: f32) -> usize {
        let cx = ((x - self.min_x) * self.inv_cell_x)
            .clamp(0.0, (self.cols - 1) as f32) as usize;
        let cy = ((y - self.min_y) * self.inv_cell_y)
            .clamp(0.0, (self.rows - 1) as f32) as usize;
        cy * self.cols + cx
    }

    pub fn hit_test(
        &self,
        screen_pos: Pos2,
        rect: Rect,
        camera: &Camera,
        positions: &[Vec2],
        radii: &[f32],
        visible: &[bool],
    ) -> Option<usize> {
        if self.cols == 0 || self.rows == 0 || positions.is_empty() {
            return None;
        }
        let world = camera.screen_to_world(screen_pos, rect);
        let max_world_r = 30.0 / camera.zoom.max(Camera::MIN_ZOOM);

        let min_cx = (((world.x - max_world_r) - self.min_x) * self.inv_cell_x)
            .floor()
            .clamp(0.0, (self.cols - 1) as f32) as usize;
        let max_cx = (((world.x + max_world_r) - self.min_x) * self.inv_cell_x)
            .floor()
            .clamp(0.0, (self.cols - 1) as f32) as usize;
        let min_cy = (((world.y - max_world_r) - self.min_y) * self.inv_cell_y)
            .floor()
            .clamp(0.0, (self.rows - 1) as f32) as usize;
        let max_cy = (((world.y + max_world_r) - self.min_y) * self.inv_cell_y)
            .floor()
            .clamp(0.0, (self.rows - 1) as f32) as usize;

        let mut best: Option<(usize, f32)> = None;
        for cy in min_cy..=max_cy {
            let row_base = cy * self.cols;
            for cx in min_cx..=max_cx {
                let cell = row_base + cx;
                let start = self.cell_offsets[cell];
                let end = self.cell_offsets[cell + 1];
                for &i in &self.entries[start..end] {
                    if !visible.get(i).copied().unwrap_or(true) {
                        continue;
                    }
                    let center = camera.world_to_screen(positions[i], rect);
                    let r = (radii.get(i).copied().unwrap_or(6.0) * camera.zoom).clamp(5.0, 26.0)
                        + 4.0;
                    let d2 = (screen_pos - center).length_sq();
                    if d2 <= r * r && best.is_none_or(|(_, best_d2)| d2 < best_d2) {
                        best = Some((i, d2));
                    }
                }
            }
        }
        best.map(|(idx, _)| idx)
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
        let mut steps = 0usize;
        while layout.step(&edges) && steps < 120 {
            steps += 1;
        }
        assert!(
            !layout.running && steps < 90,
            "expected overdamped layout to settle quickly, running={} steps={steps}",
            layout.running
        );
        for i in 0..layout.positions.len() {
            assert!(layout.positions[i].x.is_finite());
            assert!(layout.positions[i].y.is_finite());
        }
        let dist = (layout.positions[0] - layout.positions[5]).length();
        assert!(dist > 10.0, "expected nodes to spread apart, dist={dist}");
    }

    #[test]
    fn expand_scale_is_instant_reversible_and_preserves_manual_moves() {
        let mut layout = LayoutState::default();
        layout.seed_for_nodes(6, &["a", "a", "b", "b", "c", "c"], &[1, 2, 2, 2, 2, 1], Some(0));
        let edges = vec![(0, 1), (1, 2), (2, 3), (3, 4), (4, 5)];
        while layout.step(&edges) {}
        assert!(!layout.running);

        let base_snapshot = layout.positions.clone();
        let base_dist = (base_snapshot[0] - base_snapshot[5]).length();

        layout.apply_expand_scale(0.8);
        assert!(!layout.running);
        assert!(!layout.step(&edges));
        let expanded_dist = (layout.positions[0] - layout.positions[5]).length();
        let expected_scale = 3.0_f32.powf(0.8);
        assert!((expanded_dist / base_dist - expected_scale).abs() < 1e-3);

        let drag_delta = Vec2::new(30.0, -15.0);
        layout.move_node(1, drag_delta);

        layout.apply_expand_scale(0.0);
        assert!(!layout.running);
        for i in [0, 2, 3, 4, 5] {
            assert!((layout.positions[i] - base_snapshot[i]).length() < 1e-3);
        }
        let expected_moved = base_snapshot[1] + drag_delta / expected_scale;
        assert!((layout.positions[1] - expected_moved).length() < 1e-3);
    }

    #[test]
    fn settle_added_nodes_leaves_existing_nodes_stationary() {
        let mut layout = LayoutState::default();
        layout.seed_for_nodes(5, &["a", "a", "b", "b", "c"], &[1, 2, 2, 2, 1], Some(0));
        let mut edges = vec![(0, 1), (1, 2), (2, 3), (3, 4)];
        while layout.step(&edges) {}
        assert!(!layout.running);

        let before_existing = layout.positions.clone();
        let start_idx = layout.positions.len();
        layout.push_node(before_existing[4] + Vec2::new(10.0, 0.0), false);
        layout.push_node(before_existing[4] + Vec2::new(14.0, 4.0), false);
        edges.push((4, start_idx));
        edges.push((start_idx, start_idx + 1));

        layout.settle_added_nodes(start_idx, &edges, 30);
        assert!(!layout.running);
        for (after, before) in layout.positions.iter().zip(before_existing.iter()) {
            assert_eq!(*after, *before);
        }
        assert!(layout.positions[start_idx].x.is_finite());
        assert!(layout.positions[start_idx + 1].x.is_finite());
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
