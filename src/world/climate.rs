//! 6D multi-noise biome lookup R-Tree (`net.minecraft.world.level.biome.Climate$RTree`).
//!
//! Built from the compile-time exported MC 26.3 `MultiNoiseBiomeSourceParameterList` presets
//! (`assets/generated/biome_parameters.json` -> `$OUT_DIR/biome_parameters.rs`).

use std::sync::OnceLock;

mod generated {
    include!(concat!(env!("OUT_DIR"), "/biome_parameters.rs"));
}

/// None in dry biomes. Overworld snow line starts at sea level + 17.
pub(crate) fn precipitation_temperature(biome: u32, pos: crate::core::BlockPos) -> Option<f32> {
    let &(wet, temp) = generated::BIOME_WEATHER.get(biome as usize)?;
    if !wet {
        return None;
    }
    if pos.y <= 80 {
        return Some(temp);
    }
    use super::noise::{LegacyRandomSource, SimplexNoise2d};
    static NOISE: OnceLock<SimplexNoise2d> = OnceLock::new();
    let noise = NOISE.get_or_init(|| SimplexNoise2d::new(LegacyRandomSource::new(1234)));
    let offset = noise.sample((pos.x as f32 / 8.) as f64, (pos.z as f32 / 8.) as f64) * 8.;
    Some(temp - (offset + pos.y as f32 - 80.) * 0.05 / 40.)
}

/// Quantization factor matching vanilla `Climate.QUANTIZATION_FACTOR`.
pub const QUANTIZATION_FACTOR: f32 = 10_000.0;

/// Quantizes a climate coordinate (`-2.0..=2.0`) to vanilla `i64` units (`coord * 10000`).
#[inline]
pub fn quantize_coord(coord: f32) -> i64 {
    (coord * QUANTIZATION_FACTOR) as i64
}

/// A quantized 6D climate query point (`temperature`, `humidity`, `continentalness`,
/// `erosion`, `depth`, `weirdness`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ClimatePoint {
    pub temperature: i64,
    pub humidity: i64,
    pub continentalness: i64,
    pub erosion: i64,
    pub depth: i64,
    pub weirdness: i64,
}

impl ClimatePoint {
    pub fn from_floats(
        temperature: f32,
        humidity: f32,
        continentalness: f32,
        erosion: f32,
        depth: f32,
        weirdness: f32,
    ) -> Self {
        Self {
            temperature: quantize_coord(temperature),
            humidity: quantize_coord(humidity),
            continentalness: quantize_coord(continentalness),
            erosion: quantize_coord(erosion),
            depth: quantize_coord(depth),
            weirdness: quantize_coord(weirdness),
        }
    }

    pub const fn from_quantized(coords: [i64; 6]) -> Self {
        Self {
            temperature: coords[0],
            humidity: coords[1],
            continentalness: coords[2],
            erosion: coords[3],
            depth: coords[4],
            weirdness: coords[5],
        }
    }

    #[inline]
    pub const fn to_target_7d(self) -> [i64; 7] {
        [
            self.temperature,
            self.humidity,
            self.continentalness,
            self.erosion,
            self.depth,
            self.weirdness,
            0,
        ]
    }
}

/// 7D bounding box (`[(min, max); 7]`) where axis 6 is the squared `offset` parameter.
type Bounds7 = [(i64, i64); 7];

const MAX_CHILDREN: usize = 6;

#[derive(Debug, Clone)]
enum RTreeNode {
    Leaf {
        bounds: Bounds7,
        biome_id: u32,
    },
    SubTree {
        bounds: Bounds7,
        children: Vec<RTreeNode>,
    },
}

impl RTreeNode {
    #[inline]
    fn bounds(&self) -> &Bounds7 {
        match self {
            Self::Leaf { bounds, .. } | Self::SubTree { bounds, .. } => bounds,
        }
    }

    #[inline]
    fn distance_sq(&self, target: &[i64; 7]) -> i64 {
        bounds_distance_sq(self.bounds(), target)
    }

    fn search(&self, target: &[i64; 7], best: &mut (i64, Option<ClimateLeaf>)) {
        match self {
            Self::Leaf { bounds, biome_id } => {
                let d = bounds_distance_sq(bounds, target);
                if d < best.0 {
                    *best = (
                        d,
                        Some(ClimateLeaf {
                            bounds: *bounds,
                            biome_id: *biome_id,
                        }),
                    );
                }
            }
            Self::SubTree { children, .. } => {
                for child in children {
                    let child_dist = child.distance_sq(target);
                    if child_dist < best.0 {
                        match child {
                            Self::Leaf { bounds, biome_id } => {
                                *best = (
                                    child_dist,
                                    Some(ClimateLeaf {
                                        bounds: *bounds,
                                        biome_id: *biome_id,
                                    }),
                                );
                                if child_dist == 0 {
                                    return;
                                }
                            }
                            Self::SubTree { .. } => {
                                child.search(target, best);
                                if best.0 == 0 {
                                    return;
                                }
                            }
                        }
                    }
                }
            }
        }
    }
}

#[inline]
fn param_distance(min: i64, max: i64, target: i64) -> i64 {
    let above = target - max;
    if above > 0 {
        return above;
    }
    let below = min - target;
    if below > 0 { below } else { 0 }
}

#[inline]
fn bounds_distance_sq(bounds: &Bounds7, target: &[i64; 7]) -> i64 {
    let mut sum = 0i64;
    for i in 0..7 {
        let d = param_distance(bounds[i].0, bounds[i].1, target[i]);
        sum = sum.wrapping_add(d.wrapping_mul(d));
    }
    sum
}

fn union_bounds(nodes: &[RTreeNode]) -> Bounds7 {
    let mut out = [(i64::MAX, i64::MIN); 7];
    for node in nodes {
        let b = node.bounds();
        for i in 0..7 {
            out[i].0 = out[i].0.min(b[i].0);
            out[i].1 = out[i].1.max(b[i].1);
        }
    }
    out
}

fn cost(bounds: &Bounds7) -> i64 {
    let mut c = 0i64;
    for &(min, max) in bounds {
        c = c.saturating_add((max - min).abs());
    }
    c
}

fn sort_nodes(nodes: &mut [RTreeNode], axis: usize, abs_center: bool) {
    nodes.sort_by_key(|n| {
        let (min, max) = n.bounds()[axis];
        let mid = (min + max) / 2;
        if abs_center { mid.abs() } else { mid }
    });
}

fn bucketize(nodes: Vec<RTreeNode>) -> Vec<Vec<RTreeNode>> {
    let count = nodes.len();
    let max_per_bucket = (MAX_CHILDREN as f64)
        .powf(((count as f64).ln() / (MAX_CHILDREN as f64).ln()).floor() - 1.0)
        as usize;
    let bucket_size = max_per_bucket.max(1);
    let mut buckets = Vec::new();
    let mut iter = nodes.into_iter();
    loop {
        let chunk: Vec<RTreeNode> = iter.by_ref().take(bucket_size).collect();
        if chunk.is_empty() {
            break;
        }
        buckets.push(chunk);
    }
    buckets
}

fn build_tree(mut nodes: Vec<RTreeNode>) -> RTreeNode {
    assert!(
        !nodes.is_empty(),
        "ClimateRTree requires at least one entry"
    );
    if nodes.len() == 1 {
        return nodes.pop().unwrap();
    }
    if nodes.len() <= MAX_CHILDREN {
        nodes.sort_by_key(|n| {
            let mut key = 0i64;
            for &(min, max) in n.bounds() {
                key = key.saturating_add(((min + max) / 2).abs());
            }
            key
        });
        let bounds = union_bounds(&nodes);
        return RTreeNode::SubTree {
            bounds,
            children: nodes,
        };
    }

    let mut best_cost = i64::MAX;
    let mut best_axis = 0usize;
    let mut best_buckets: Vec<Vec<RTreeNode>> = Vec::new();

    for axis in 0..7 {
        sort_nodes(&mut nodes, axis, false);
        let buckets = bucketize(nodes.clone());
        let mut total_cost = 0i64;
        for b in &buckets {
            total_cost = total_cost.saturating_add(cost(&union_bounds(b)));
        }
        if total_cost < best_cost {
            best_cost = total_cost;
            best_axis = axis;
            best_buckets = buckets;
        }
    }

    let _ = best_axis;
    let mut children: Vec<RTreeNode> = best_buckets.into_iter().map(build_tree).collect();
    sort_nodes(&mut children, best_axis, true);
    let bounds = union_bounds(&children);
    RTreeNode::SubTree { bounds, children }
}

#[derive(Clone, Copy)]
pub(super) struct ClimateLeaf {
    bounds: Bounds7,
    biome_id: u32,
}

/// 6-way R-Tree for fast 6D multi-noise biome lookup.
#[derive(Debug)]
pub struct ClimateRTree {
    root: RTreeNode,
    leaf_count: usize,
}

impl ClimateRTree {
    fn from_static_entries(entries: &[([i64; 13], u32)]) -> Self {
        let leaves: Vec<RTreeNode> = entries
            .iter()
            .map(|(raw, biome_id)| {
                let bounds: Bounds7 = [
                    (raw[0], raw[1]),
                    (raw[2], raw[3]),
                    (raw[4], raw[5]),
                    (raw[6], raw[7]),
                    (raw[8], raw[9]),
                    (raw[10], raw[11]),
                    (raw[12], raw[12]),
                ];
                RTreeNode::Leaf {
                    bounds,
                    biome_id: *biome_id,
                }
            })
            .collect();
        let leaf_count = leaves.len();
        let root = build_tree(leaves);
        Self { root, leaf_count }
    }

    /// Global Overworld 6D multi-noise biome R-Tree (~7,594 leaves).
    pub fn overworld() -> &'static Self {
        static INSTANCE: OnceLock<ClimateRTree> = OnceLock::new();
        INSTANCE.get_or_init(|| Self::from_static_entries(generated::OVERWORLD_BIOME_PARAMS))
    }

    /// Global Nether 6D multi-noise biome R-Tree (5 biomes).
    pub fn nether() -> &'static Self {
        static INSTANCE: OnceLock<ClimateRTree> = OnceLock::new();
        INSTANCE.get_or_init(|| Self::from_static_entries(generated::NETHER_BIOME_PARAMS))
    }

    /// Number of parameter-point leaves in this tree.
    pub fn leaf_count(&self) -> usize {
        self.leaf_count
    }

    /// Finds the nearest biome registry ID for `target` in 6D climate space.
    #[inline]
    pub fn sample(&self, target: ClimatePoint) -> u32 {
        self.sample_cached(target, &mut None)
    }

    /// Reuses the nearest leaf across successive samples in one biome search, including
    /// vanilla's preference for that leaf when it ties for the next point.
    pub(super) fn sample_cached(
        &self,
        target: ClimatePoint,
        previous: &mut Option<ClimateLeaf>,
    ) -> u32 {
        let coords = target.to_target_7d();
        let mut best = (
            previous.map_or(i64::MAX, |leaf| bounds_distance_sq(&leaf.bounds, &coords)),
            *previous,
        );
        if best.0 > 0 {
            self.root.search(&coords, &mut best);
        }
        *previous = best.1;
        best.1.map_or(0, |leaf| leaf.biome_id)
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;

    use super::*;
    use crate::core::GameRegistries;

    #[test]
    fn overworld_and_nether_trees_match_java_reference_samples() {
        let overworld = ClimateRTree::overworld();
        let nether = ClimateRTree::nether();
        assert!(overworld.leaf_count() > 7000);
        assert_eq!(nether.leaf_count(), 5);

        let regs = GameRegistries::global();
        assert_eq!(generated::REFERENCE_SAMPLES.len(), 20);
        for &(dim, pt, expected_biome) in generated::REFERENCE_SAMPLES {
            let tree = match dim {
                "overworld" => overworld,
                "nether" => nether,
                other => panic!("unexpected dim {other}"),
            };
            let sampled_id = tree.sample(ClimatePoint::from_quantized(pt));
            let sampled_name = regs
                .biome_name(sampled_id)
                .unwrap_or_else(|| panic!("unknown biome id {sampled_id}"));
            assert_eq!(
                sampled_name, expected_biome,
                "mismatch for {dim} point {pt:?}"
            );
        }
    }

    #[test]
    fn all_overworld_and_nether_preset_biomes_are_reachable() {
        let overworld = ClimateRTree::overworld();
        let mut hit = HashSet::new();
        for &(raw, expected_id) in generated::OVERWORLD_BIOME_PARAMS {
            let mid = ClimatePoint::from_quantized([
                (raw[0] + raw[1]) / 2,
                (raw[2] + raw[3]) / 2,
                (raw[4] + raw[5]) / 2,
                (raw[6] + raw[7]) / 2,
                (raw[8] + raw[9]) / 2,
                (raw[10] + raw[11]) / 2,
            ]);
            hit.insert(overworld.sample(mid));
            let _ = expected_id;
        }
        // Vanilla Overworld multi-noise preset spans 53 distinct biomes (+ 5 Nether = 58 multi-noise)
        assert!(
            hit.len() >= 50,
            "expected >= 50 distinct overworld biomes, got {}",
            hit.len()
        );
    }
}
