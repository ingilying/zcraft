//! Paper BambooFeature, DiskFeature, TemplateFeature and FossilFeature.
use super::*;
use crate::world::structure::{StructureRotation, StructureTemplate};
type Pos = (i32, i32, i32);

#[derive(Clone, Debug)]
pub(crate) enum Extra {
    Bamboo(f32),
    Pile(StateProvider),
    Patch(Box<VegetationPatch>),
    Disk(IntProv, i32, BPred, StateProvider),
    Template(Vec<(StructureTemplate, i32)>),
    Fossil {
        pairs: Vec<(StructureTemplate, StructureTemplate)>,
        max_empty: i32,
        processors: [Processor; 2],
    },
}

#[derive(Clone, Debug)]
pub(crate) struct Processor {
    integrity: f32,
    protected: Vec<u32>,
    replace: Option<(u32, u32)>,
}

fn processor(loader: &Loader, id: &Value) -> Option<Processor> {
    let name = id.as_str()?.trim_start_matches("minecraft:");
    let data = loader.json(&format!("worldgen/processor_list/{name}.json"))?;
    let mut out = Processor {
        integrity: 1.,
        protected: vec![],
        replace: None,
    };
    for p in data["processors"].as_array()? {
        match p["processor_type"].as_str()? {
            "minecraft:block_rot" => out.integrity = p["integrity"].as_f64()? as f32,
            "minecraft:protected_blocks" => out.protected = parse_tag_or_blocks(&p["value"]),
            "minecraft:rule" => {
                let rule = &p["rules"][0];
                out.replace = Some((
                    parse_simple_state_val(&rule["input_predicate"]["block"]),
                    parse_simple_state_val(&rule["output_state"]),
                ));
            }
            _ => return None,
        }
    }
    Some(out)
}

pub(super) fn parse(loader: &mut Loader, v: &Value) -> Option<Extra> {
    let load = |val: &Value| {
        let name = val.as_str()?;
        let path = loader.dir.join(format!(
            "structure/{}.nbt",
            name.trim_start_matches("minecraft:")
        ));
        StructureTemplate::from_file(name, path).ok()
    };
    Some(match v["type"].as_str()?.trim_start_matches("minecraft:") {
        "vegetation_patch" => Extra::Patch(Box::new(VegetationPatch {
            radius: IntProv::parse(&v["xz_radius"])?,
            depth: IntProv::parse(&v["depth"])?,
            vertical: v["vertical_range"].as_i64()? as i32,
            edge: v["extra_edge_column_chance"].as_f64()? as f32,
            bottom: v["extra_bottom_block_chance"].as_f64()? as f32,
            chance: v["vegetation_chance"].as_f64()? as f32,
            direction: if v["surface"] == "ceiling" { 1 } else { -1 },
            replaceable: parse_tag_or_blocks(&v["replaceable"]),
            ground: loader.provider(&v["ground_state"]),
            vegetation: loader.placed(&v["vegetation_feature"]),
        })),
        "block_pile" => Extra::Pile(loader.provider(&v["state_provider"])),
        "bamboo" => Extra::Bamboo(v["probability"].as_f64()? as f32),
        "disk" => Extra::Disk(
            IntProv::parse(&v["radius"])?,
            parse_int(v, "half_height", 0),
            parse_bpred(&v["target"]),
            parse_state_provider(&v["state_provider"]),
        ),
        "template" => Extra::Template(
            v["templates"]
                .as_array()?
                .iter()
                .map(|entry| Some((load(&entry["data"]["id"])?, parse_int(entry, "weight", 1))))
                .collect::<Option<_>>()?,
        ),
        "fossil" => {
            let base = v["fossil_structures"].as_array()?;
            let overlay = v["overlay_structures"].as_array()?;
            if base.is_empty() || base.len() != overlay.len() {
                return None;
            }
            Extra::Fossil {
                pairs: base
                    .iter()
                    .zip(overlay)
                    .map(|(a, b)| Some((load(a)?, load(b)?)))
                    .collect::<Option<_>>()?,
                max_empty: parse_int(v, "max_empty_corners_allowed", 4),
                processors: [
                    processor(loader, &v["fossil_processors"])?,
                    processor(loader, &v["overlay_processors"])?,
                ],
            }
        }
        _ => return None,
    })
}

impl Extra {
    pub(super) fn place(
        &self,
        w: &mut DecoGrid<'_>,
        rng: &mut WorldgenRandom,
        (x, y, z): Pos,
    ) -> bool {
        match self {
            Self::Patch(cfg) => cfg.place(w, rng, (x, y, z)),
            Self::Pile(provider) => {
                if y < w.min_y + 5 {
                    return false;
                }
                let rx = 2 + rng.next_u32_bounded(2) as i32;
                let rz = 2 + rng.next_u32_bounded(2) as i32;
                let path = st("minecraft:dirt_path");
                for dz in -rz..=rz {
                    for py in y..=y + 1 {
                        for dx in -rx..=rx {
                            if (dx * dx + dz * dz) as f32
                                > rng.next_f32() * 10.0 - rng.next_f32() * 6.0
                                && rng.next_f32() >= 0.031
                            {
                                continue;
                            }
                            let (px, pz) = (x + dx, z + dz);
                            if !is_air(w.get(px, py, pz)) {
                                continue;
                            }
                            let supported = if w.get(px, py - 1, pz) == path {
                                rng.next_bool()
                            } else {
                                w.solid(px, py - 1, pz)
                            };
                            if supported
                                && let Some(state) = provider.get_optional(w, rng, (px, py, pz))
                            {
                                w.set(px, py, pz, state);
                            }
                        }
                    }
                }
                true
            }
            Self::Bamboo(prob) => bamboo(w, rng, (x, y, z), *prob),
            Self::Disk(radius, half, target, provider) => {
                let r = radius.sample(rng);
                let mut any = false;
                for dz in -r..=r {
                    for dx in -r..=r {
                        if dx * dx + dz * dz > r * r {
                            continue;
                        }
                        for py in (y - half..=y + half).rev() {
                            let p = (x + dx, py, z + dz);
                            if w.test_bpred(target, p.0, p.1, p.2)
                                && let Some(s) = provider.get_optional(w, rng, p)
                            {
                                w.set(p.0, p.1, p.2, s);
                                any = true;
                            }
                        }
                    }
                }
                any
            }
            Self::Template(list) => {
                let total: i32 = list.iter().map(|e| e.1).sum();
                if total <= 0 {
                    return false;
                }
                let mut choice = rng.next_u32_bounded(total as u32) as i32;
                for (t, weight) in list {
                    choice -= weight;
                    if choice < 0 {
                        let rot = StructureRotation::from_hash(rng.next_u32_bounded(4) as u64);
                        let [sx, _, sz] = t.size;
                        let (cx, cz) = rot.transform(sx / 2, sz / 2, sx, sz);
                        stamp(w, rng, t, rot, (x - cx, y, z - cz), None);
                        return true;
                    }
                }
                false
            }
            Self::Fossil {
                pairs,
                max_empty,
                processors,
            } => {
                let rot = StructureRotation::from_hash(rng.next_u32_bounded(4) as u64);
                let (base, overlay) = &pairs[rng.next_u32_bounded(pairs.len() as u32) as usize];
                let [sx, sy, sz] = base.size;
                let (dx, dz) = rot.rotated_footprint(sx, sz);
                let (x, z) = (x - dx / 2, z - dz / 2);
                let mut floor = y;
                for px in x..x + dx {
                    for pz in z..z + dz {
                        floor = floor.min(w.heightmap(HmKind::OceanFloorWg, px, pz));
                    }
                }
                let y = (floor - 15 - rng.next_u32_bounded(10) as i32).max(w.min_y + 10);
                let mut empty = 0;
                for px in [x, x + dx - 1] {
                    for py in [y, y + sy - 1] {
                        for pz in [z, z + dz - 1] {
                            let s = w.get(px, py, pz);
                            empty += i32::from(is_air(s) || is_water(s) || is_lava(s));
                        }
                    }
                }
                if empty > *max_empty {
                    return false;
                }
                for (t, p) in [base, overlay].into_iter().zip(processors) {
                    stamp(w, rng, t, rot, (x, y, z), Some(p));
                }
                true
            }
        }
    }
}

fn stamp(
    w: &mut DecoGrid<'_>,
    rng: &mut WorldgenRandom,
    t: &StructureTemplate,
    rot: StructureRotation,
    (x, y, z): Pos,
    processor: Option<&Processor>,
) {
    // StructurePlaceSettings selects a palette even for single-palette templates.
    rng.next_u32_bounded(1);
    for b in &t.blocks {
        let (dx, dz) = rot.transform(b.x, b.z, t.size[0], t.size[2]);
        let mut s = b.state_id;
        if let Some(p) = processor {
            if rng.next_f32() > p.integrity || p.protected.contains(&w.get(x + dx, y + b.y, z + dz))
            {
                continue;
            }
            if let Some((from, to)) = p.replace
                && s == from
            {
                s = to;
            }
        }
        w.set(
            x + dx,
            y + b.y,
            z + dz,
            rot.transform_state(s, false, false),
        );
    }
}

fn bamboo(w: &mut DecoGrid<'_>, rng: &mut WorldgenRandom, (x, y, z): Pos, prob: f32) -> bool {
    if !is_air(w.get(x, y, z)) {
        return false;
    }
    if !state_tag_contains("minecraft:supports_bamboo", w.get(x, y - 1, z)) {
        return true;
    }
    let height = 5 + rng.next_u32_bounded(12) as i32;
    if rng.next_f32() < prob {
        let r = 1 + rng.next_u32_bounded(4) as i32;
        for dx in -r..=r {
            for dz in -r..=r {
                if dx * dx + dz * dz > r * r {
                    continue;
                }
                let py = w.heightmap(HmKind::WorldSurface, x + dx, z + dz) - 1;
                if state_tag_contains(
                    "minecraft:beneath_bamboo_podzol_replaceable",
                    w.get(x + dx, py, z + dz),
                ) {
                    w.set(x + dx, py, z + dz, st("minecraft:podzol"));
                }
            }
        }
    }
    let stalk = |leaves, stage| {
        st_props(
            "minecraft:bamboo",
            &[("age", "1"), ("leaves", leaves), ("stage", stage)],
        )
    };
    let trunk = stalk("none", "0");
    let mut top = y;
    while top < y + height && is_air(w.get(x, top, z)) {
        w.set(x, top, z, trunk);
        top += 1;
    }
    if top - y >= 3 {
        w.set(x, top, z, stalk("large", "1"));
        w.set(x, top - 1, z, stalk("large", "0"));
        w.set(x, top - 2, z, stalk("small", "0"));
    }
    true
}

use crate::world::noise::{LegacyRandomSource, NormalNoise, VanillaRandom};

#[derive(Clone, Debug)]
pub(crate) struct FlowerNoise {
    noise: NormalNoise,
    scale: f64,
    palette: Palette,
}

#[derive(Clone, Debug)]
enum Palette {
    Single(Vec<u32>),
    Dual {
        states: Vec<u32>,
        slow: NormalNoise,
        scale: f32,
        min: i32,
        max: i32,
    },
    Threshold {
        low: Vec<u32>,
        high: Vec<u32>,
        fallback: u32,
        threshold: f32,
        chance: f32,
    },
}

impl FlowerNoise {
    pub(super) fn parse(v: &Value) -> Option<Self> {
        let seed = v["seed"].as_i64()?;
        let noise = |p: &Value| {
            Some(NormalNoise::from_vanilla_random(
                VanillaRandom::Legacy(LegacyRandomSource::new(seed)),
                p["base_octave"].as_i64()? as i32,
                p["base_amplitude"].as_f64()?,
                1,
                &[1.],
            ))
        };
        let states = |key: &str| {
            let a = v[key].as_array()?;
            (!a.is_empty()).then(|| a.iter().map(parse_simple_state_val).collect())
        };
        let palette = match v["type"].as_str()? {
            "minecraft:noise" => Palette::Single(states("states")?),
            "minecraft:dual_noise" => Palette::Dual {
                states: states("states")?,
                slow: noise(&v["slow_noise"])?,
                scale: v["slow_scale"].as_f64()? as f32,
                min: v["variety"][0].as_i64()? as i32,
                max: v["variety"][1].as_i64()? as i32,
            },
            "minecraft:noise_threshold" => Palette::Threshold {
                low: states("low_states")?,
                high: states("high_states")?,
                fallback: parse_simple_state_val(&v["default_state"]),
                threshold: v["threshold"].as_f64()? as f32,
                chance: v["high_chance"].as_f64()? as f32,
            },
            _ => return None,
        };
        Some(Self {
            noise: noise(&v["noise"])?,
            scale: v["scale"].as_f64()? as f32 as f64,
            palette,
        })
    }

    pub(super) fn sample(&self, rng: &mut WorldgenRandom, (x, y, z): Pos) -> u32 {
        let index = |n: f32, len: usize| (((1. + n) * 0.5).clamp(0., 0.9999) * len as f32) as usize;
        let n = self.noise.sample(
            x as f64 * self.scale,
            y as f64 * self.scale,
            z as f64 * self.scale,
        ) as f32;
        match &self.palette {
            Palette::Single(states) => states[index(n, states.len())],
            Palette::Dual {
                states,
                slow,
                scale,
                min,
                max,
            } => {
                let at = |i: i32| {
                    slow.sample(
                        ((x + i * 54545) as f32 * scale) as f64,
                        (y as f32 * scale) as f64,
                        ((z + i * 34234) as f32 * scale) as f64,
                    ) as f32
                };
                let count =
                    mth_clamped_map_f64(at(0) as f64, -1., 1., *min as f64, (max + 1) as f64)
                        as usize;
                // Only the chosen palette entry needs a second noise sample.
                states[index(at(index(n, count) as i32), states.len())]
            }
            Palette::Threshold {
                low,
                high,
                fallback,
                threshold,
                chance,
            } => {
                let states = if n < *threshold {
                    low
                } else if rng.next_f32() < *chance {
                    high
                } else {
                    return *fallback;
                };
                states[rng.next_u32_bounded(states.len() as u32) as usize]
            }
        }
    }
}

impl OverworldDecorPack {
    pub(in crate::world) fn place_village_features(
        &self,
        world: &mut DecoGrid<'_>,
        seed: i64,
        chunk: ChunkPos,
        start: &crate::world::jigsaw::StructureStart,
    ) {
        // Registry order in the Paper overworld structure decoration step.
        let index = match start.structure_id.as_str() {
            "minecraft:village_desert" => 39,
            "minecraft:village_plains" => 40,
            "minecraft:village_savanna" => 41,
            "minecraft:village_snowy" => 42,
            "minecraft:village_taiga" => 43,
            _ => return,
        };
        let mut rng = WorldgenRandom::new_xoroshiro(0);
        let decoration = rng.set_decoration_seed(seed, chunk.x * 16, chunk.z * 16);
        rng.set_feature_seed(decoration, index, 4);
        for piece in &start.pieces {
            let p = piece.origin;
            if p.chunk_pos() == chunk
                && let Some(id) = piece.template_id.strip_prefix("feature:")
                && let Some(cfg) = self.village_features.get(id)
            {
                eval_placed(
                    world,
                    &mut rng,
                    cfg,
                    0,
                    (p.x, p.y, p.z),
                    world.min_y,
                    world.max_y - world.min_y + 1,
                    BiomeMask::empty_ref(),
                    false,
                );
            }
        }
    }
}

#[derive(Clone, Debug)]
pub(crate) struct VegetationPatch {
    radius: IntProv,
    depth: IntProv,
    vertical: i32,
    direction: i32,
    edge: f32,
    bottom: f32,
    chance: f32,
    replaceable: Vec<u32>,
    ground: StateProvider,
    vegetation: PlacedCfg,
}

impl VegetationPatch {
    fn place(&self, w: &mut DecoGrid<'_>, rng: &mut WorldgenRandom, (x, y, z): Pos) -> bool {
        let rx = self.radius.sample(rng) + 1;
        let rz = self.radius.sample(rng) + 1;
        let mut surface: Vec<Pos> = Vec::new();
        for dx in -rx..=rx {
            for dz in -rz..=rz {
                let ex = dx.abs() == rx;
                let ez = dz.abs() == rz;
                if (ex && ez) || ((ex || ez) && (self.edge == 0. || rng.next_f32() > self.edge)) {
                    continue;
                }
                let (px, mut py, pz) = (x + dx, y, z + dz);
                for _ in 0..self.vertical {
                    if !is_air(w.get(px, py, pz)) {
                        break;
                    }
                    py += self.direction;
                }
                for _ in 0..self.vertical {
                    if is_air(w.get(px, py, pz)) {
                        break;
                    }
                    py -= self.direction;
                }
                let start = py + self.direction;
                if !is_air(w.get(px, py, pz)) || !w.solid(px, start, pz) {
                    continue;
                }
                let depth = self.depth.sample(rng)
                    + i32::from(self.bottom > 0. && rng.next_f32() < self.bottom);
                let mut gy = start;
                for i in 0..depth {
                    let Some(state) = self.ground.get_optional(w, rng, (px, gy, pz)) else {
                        break;
                    };
                    let old = w.get(px, gy, pz);
                    if state != old {
                        if !self.replaceable.contains(&old) {
                            break;
                        }
                        w.set(px, gy, pz, state);
                        gy += self.direction;
                    }
                    if i == 0 {
                        surface.push((px, start, pz));
                    }
                }
            }
        }
        if surface.is_empty() {
            return false;
        }
        for (px, py, pz) in crate::world::overworld_features::java_hashset_iter_order(&surface) {
            if self.chance > 0. && rng.next_f32() < self.chance {
                eval_placed(
                    w,
                    rng,
                    &self.vegetation,
                    0,
                    (px, py - self.direction, pz),
                    w.min_y,
                    w.max_y - w.min_y + 1,
                    BiomeMask::empty_ref(),
                    false,
                );
            }
        }
        true
    }
}
