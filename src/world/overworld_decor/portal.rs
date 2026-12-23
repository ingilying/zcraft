//! Overworld RuinedPortalStructure and RuinedPortalPiece.
use super::*;
use crate::world::{
    noise::mth_get_seed,
    structure::{StructureTemplate, resolve_biomes_field},
};

#[derive(Clone, Debug)]
pub(super) struct Portals {
    spacing: i32,
    range: u32,
    salt: i32,
    variants: Vec<(i32, String, Vec<u32>, Vec<Value>)>,
    templates: HashMap<(bool, u32), StructureTemplate>,
}

impl Portals {
    pub(super) fn load(ldr: &Loader) -> Option<Self> {
        let set = ldr.json("worldgen/structure_set/ruined_portals.json")?;
        let p = &set["placement"];
        let spacing = p["spacing"].as_i64()? as i32;
        let range = spacing - p["separation"].as_i64()? as i32;
        if spacing <= 0 || range <= 0 {
            return None;
        }
        let salt = p["salt"].as_i64()? as i32;
        let mut variants = vec![];
        let mut cache = HashMap::new();
        // Paper 26.3 surface structure registry indices, including the Nether slot.
        for (suffix, index) in [
            ("", 28),
            ("_desert", 29),
            ("_jungle", 30),
            ("_mountain", 31),
            ("_ocean", 33),
            ("_swamp", 34),
        ] {
            let Some(data) = ldr.json(&format!("worldgen/structure/ruined_portal{suffix}.json"))
            else {
                continue;
            };
            let ids = resolve_biomes_field(ldr.dir.parent()?, data.get("biomes"), &mut cache);
            let biomes = ids.iter().map(|id| biome_id(id)).collect();
            variants.push((
                index,
                format!("minecraft:ruined_portal{suffix}"),
                biomes,
                data["setups"].as_array()?.clone(),
            ));
        }
        let mut templates = HashMap::new();
        for giant in [false, true] {
            for i in 1..=if giant { 3 } else { 10 } {
                let id = format!(
                    "ruined_portal/{}portal_{i}",
                    if giant { "giant_" } else { "" }
                );
                if let Ok(t) =
                    StructureTemplate::from_file(&id, ldr.dir.join(format!("structure/{id}.nbt")))
                {
                    templates.insert((giant, i), t);
                }
            }
        }
        Some(Self {
            spacing,
            range: range as u32,
            salt,
            variants,
            templates,
        })
    }

    pub(super) fn place(
        &self,
        w: &mut DecoGrid<'_>,
        seed: i64,
        cx: i32,
        cz: i32,
        column: impl Fn(i32, i32) -> Vec<u32>,
    ) {
        // A mirrored template can have its center in the preceding chunk.
        for ax in cx - 1..=cx + 1 {
            for az in cz - 1..=cz + 1 {
                let (gx, gz) = (ax.div_euclid(self.spacing), az.div_euclid(self.spacing));
                let mut rng = WorldgenRandom::new_legacy(0);
                rng.set_large_feature_with_salt(seed, gx, gz, self.salt);
                if gx * self.spacing + rng.next_u32_bounded(self.range) as i32 != ax
                    || gz * self.spacing + rng.next_u32_bounded(self.range) as i32 != az
                {
                    continue;
                }
                let (x, z) = (16 * ax, 16 * az);
                if !w.in_bounds(x, w.min_y, z) {
                    continue;
                }
                for (idx, id, biomes, setups) in &self.variants {
                    rng.set_large_feature_seed(seed, ax, az);
                    let Some(mut setup) = setups.first() else {
                        continue;
                    };
                    if setups.len() > 1 {
                        let mut pick = rng.next_f32()
                            * setups
                                .iter()
                                .map(|s| parse_f32(s, "weight", 1.))
                                .sum::<f32>();
                        for s in setups {
                            pick -= parse_f32(s, "weight", 1.);
                            if pick < 0. {
                                setup = s;
                                break;
                            }
                        }
                    }
                    let chance = parse_f32(setup, "air_pocket_probability", 0.);
                    let air = chance == 1. || (chance > 0. && rng.next_f32() < chance);
                    let giant = rng.next_f32() < 0.05;
                    let i = 1 + rng.next_u32_bounded(if giant { 3 } else { 10 });
                    let Some(t) = self.templates.get(&(giant, i)) else {
                        continue;
                    };
                    let [sx, sy, sz] = t.size;
                    let rot = rng.next_u32_bounded(4);
                    let mirror = rng.next_f32() >= 0.5;
                    let transform = |u: i32, v: i32| {
                        let a = (if mirror { -u } else { u }) - sx / 2;
                        let b = v - sz / 2;
                        let (dx, dz) = match rot {
                            0 => (a, b),
                            1 => (-b, a),
                            2 => (-a, -b),
                            _ => (b, -a),
                        };
                        (x + sx / 2 + dx, z + sz / 2 + dz)
                    };
                    let (a, b) = transform(0, 0);
                    let (c, d) = transform(sx - 1, sz - 1);
                    let (left, right, near, far) = (a.min(c), a.max(c), b.min(d), b.max(d));
                    let (mx, mz) = (left + (right - left + 1) / 2, near + (far - near + 1) / 2);
                    if mx >> 4 != cx || mz >> 4 != cz {
                        continue;
                    }
                    let mode = setup["placement"].as_str().unwrap_or_default();
                    let ocean = mode == "on_ocean_floor";
                    let hm = if ocean {
                        HmKind::OceanFloorWg
                    } else {
                        HmKind::WorldSurfaceWg
                    };
                    // RuinedPortalStructure samples the noise column without
                    // beardifier, carvers, earlier structures or decoration.
                    let opaque = |s: u32| !is_air(s) && (!ocean || !is_fluid(s));
                    let surface = column(mx, mz)
                        .into_iter()
                        .rposition(opaque)
                        .map_or(w.min_y - 1, |i| w.min_y + i as i32);
                    let min = w.min_y + 15;
                    let mut y = match mode {
                        "underground" | "in_mountain" => {
                            let low = if mode == "underground" { min } else { 70 };
                            if low < surface - sy {
                                random_between_inclusive(&mut rng, low, surface - sy)
                            } else {
                                surface - sy
                            }
                        }
                        "partly_buried" => surface - sy + random_between_inclusive(&mut rng, 2, 8),
                        _ => surface,
                    };
                    let corners = [(left, near), (left, far), (right, near), (right, far)]
                        .map(|(px, pz)| column(px, pz));
                    while y > min
                        && corners
                            .iter()
                            .filter(|c| opaque(c[(y - w.min_y) as usize]))
                            .count()
                            < 3
                    {
                        y -= 1;
                    }
                    let chunk = &w.grid[((az - w.min_cz) * w.dim + ax - w.min_cx) as usize];
                    let ry = (y - w.min_y).clamp(0, w.max_y - w.min_y) as usize;
                    let biome = chunk.sections()[ry >> 4].get_biome(0, (ry >> 2) & 3, 0);
                    if !biomes.contains(&biome) {
                        continue;
                    }
                    let bbox = crate::world::jigsaw::BoundingBox::new(
                        left,
                        y,
                        near,
                        right,
                        y + sy - 1,
                        far,
                    );
                    let origin = ChunkPos::new(ax, az);
                    for chunk in w.grid.iter_mut() {
                        let pos = chunk.pos();
                        if pos == origin {
                            chunk.set_structure_start(id.clone(), bbox);
                        }
                        if (left >> 4..=right >> 4).contains(&pos.x)
                            && (near >> 4..=far >> 4).contains(&pos.z)
                        {
                            chunk.add_structure_reference(id, origin);
                        }
                    }
                    let cold = setup["can_be_cold"] == true && biome_should_freeze(w, x, y, z);
                    let mut random = WorldgenRandom::new_xoroshiro(0);
                    let dec = random.set_decoration_seed(seed, cx * 16, cz * 16);
                    random.set_feature_seed(dec, *idx, 4);
                    let mut dry = Vec::new();
                    let mut locked = HashSet::new();
                    for block in &t.blocks {
                        let (px, pz) = transform(block.x, block.z);
                        let py = y + block.y;
                        let old = w.get(px, py, pz);
                        if state_tag_contains("minecraft:features_cannot_replace", old) {
                            continue;
                        }
                        let mut s = block.state_id;
                        if is_air(s) && !air {
                            continue;
                        }
                        let mut local = WorldgenRandom::new_legacy(mth_get_seed(px, py, pz));
                        let roll = local.next_f32();
                        match block_name(s).as_str() {
                            "minecraft:gold_block" if roll < 0.3 => s = 0,
                            "minecraft:lava" if ocean || (!cold && roll < 0.2) => {
                                s = st("minecraft:magma_block")
                            }
                            "minecraft:lava" if cold => s = st("minecraft:netherrack"),
                            "minecraft:netherrack" if !cold && roll < 0.07 => {
                                s = st("minecraft:magma_block")
                            }
                            "minecraft:obsidian" if roll < 0.15 => {
                                s = st("minecraft:crying_obsidian")
                            }
                            _ => {}
                        }
                        s = age(
                            s,
                            mth_get_seed(px, py, pz),
                            parse_f32(setup, "mossiness", 0.),
                        );
                        let rotation =
                            crate::world::structure::StructureRotation::from_hash(rot as u64);
                        if is_water(s) || state_prop(s, "waterlogged").as_deref() == Some("true") {
                            locked.insert((px, py, pz));
                        } else if !is_water(old) && state_prop(s, "waterlogged").is_some() {
                            dry.push((px, py, pz));
                        }
                        w.set(
                            px,
                            py,
                            pz,
                            rotation.transform_state(s, mirror, is_water(old)),
                        );
                        // StructureTemplate.placeInWorld: a template block entity with NBT in a
                        // RandomizableContainer consumes `random.nextLong()` for LootTableSeed.
                        if t.chests
                            .iter()
                            .any(|c| c.loot_table.is_some() && c.pos == [block.x, block.y, block.z])
                        {
                            let _ = random.next_i64();
                        }
                    }
                    // StructureTemplate retries liquid containers after neighbouring
                    // source blocks have been restored. Template fluids stay locked.
                    loop {
                        let count = dry.len();
                        dry.retain(|&(x, y, z)| {
                            let source = [
                                (x, y + 1, z),
                                (x, y, z - 1),
                                (x + 1, y, z),
                                (x, y, z + 1),
                                (x - 1, y, z),
                            ]
                            .into_iter()
                            .any(|p| {
                                let s = w.get(p.0, p.1, p.2);
                                !locked.contains(&p)
                                    && (s == st("minecraft:water")
                                        || state_prop(s, "waterlogged").as_deref() == Some("true"))
                            });
                            if source {
                                let state = crate::world::structure::StructureRotation::None
                                    .transform_state(w.get(x, y, z), false, true);
                                w.set(x, y, z, state);
                            }
                            !source
                        });
                        if dry.len() == count {
                            break;
                        }
                    }
                    let follow = ocean || mode == "on_land_surface";
                    let odds = [
                        1f32, 1., 1., 1., 1., 1., 1., 0.9, 0.9, 0.8, 0.7, 0.6, 0.4, 0.2,
                    ];
                    let adj = random.next_u32_bounded((8 - (sx + sz) / 4).max(1) as u32) as i32;
                    for px in mx - 14..=mx + 14 {
                        for pz in mz - 14..=mz + 14 {
                            let dist = ((px - mx).abs() + (pz - mz).abs() + adj) as usize;
                            if dist >= odds.len() || random.next_f64() >= odds[dist] as f64 {
                                continue;
                            }
                            let surface = w.heightmap(hm, px, pz) - 1;
                            let py = if follow { surface } else { surface.min(y) };
                            if (py - y).abs() <= 3 && replace(w, &mut random, px, py, pz, cold) {
                                if setup["overgrown"] == true
                                    && random.next_f32() < 0.5
                                    && w.get(px, py, pz) == st("minecraft:netherrack")
                                    && is_air(w.get(px, py + 1, pz))
                                {
                                    w.set(
                                        px,
                                        py + 1,
                                        pz,
                                        st_props(
                                            "minecraft:jungle_leaves",
                                            &[("persistent", "true")],
                                        ),
                                    );
                                }
                                drip(w, &mut random, px, py - 1, pz, cold);
                            }
                        }
                    }
                    for px in left + 1..right {
                        for pz in near + 1..far {
                            if w.get(px, y, pz) == st("minecraft:netherrack") {
                                drip(w, &mut random, px, y - 1, pz, cold);
                            }
                        }
                    }
                    let vines = setup["vines"] == true;
                    let overgrown = setup["overgrown"] == true;
                    if vines || overgrown {
                        let leaves = st_props("minecraft:jungle_leaves", &[("persistent", "true")]);
                        let rock = st("minecraft:netherrack");
                        for pz in near..=far {
                            for py in y..y + sy {
                                for px in left..=right {
                                    let state = w.get(px, py, pz);
                                    if vines
                                        && !is_air(state)
                                        && block_name(state) != "minecraft:vine"
                                    {
                                        let (dx, dz, face) = [
                                            (0, -1, "south"),
                                            (1, 0, "west"),
                                            (0, 1, "north"),
                                            (-1, 0, "east"),
                                        ]
                                            [random.next_u32_bounded(4) as usize];
                                        if is_air(w.get(px + dx, py, pz + dz))
                                            && mf_full_face(w, (px, py, pz))
                                        {
                                            w.set(
                                                px + dx,
                                                py,
                                                pz + dz,
                                                st_props("minecraft:vine", &[(face, "true")]),
                                            );
                                        }
                                    }
                                    if overgrown
                                        && random.next_f32() < 0.5
                                        && state == rock
                                        && is_air(w.get(px, py + 1, pz))
                                    {
                                        w.set(px, py + 1, pz, leaves);
                                    }
                                }
                            }
                        }
                    }
                    break;
                }
            }
        }
    }
}

fn replace(
    w: &mut DecoGrid<'_>,
    rng: &mut WorldgenRandom,
    x: i32,
    y: i32,
    z: i32,
    cold: bool,
) -> bool {
    let s = w.get(x, y, z);
    if s == 0
        || s == st("minecraft:obsidian")
        || is_lava(s)
        || state_tag_contains("minecraft:features_cannot_replace", s)
    {
        return false;
    }
    w.set(
        x,
        y,
        z,
        st(if !cold && rng.next_f32() < 0.07 {
            "minecraft:magma_block"
        } else {
            "minecraft:netherrack"
        }),
    );
    true
}

fn drip(w: &mut DecoGrid<'_>, rng: &mut WorldgenRandom, x: i32, y: i32, z: i32, cold: bool) {
    replace(w, rng, x, y, z, cold);
    for depth in 1..=8 {
        if rng.next_f32() >= 0.5 {
            break;
        }
        replace(w, rng, x, y - depth, z, cold);
    }
}

// RuleProcessor and BlockAgeProcessor each start a new positional random stream.
fn age(s: u32, seed: i64, moss: f32) -> u32 {
    let mut rng = WorldgenRandom::new_legacy(seed);
    let name = block_name(s);
    let copy = |to: &str| {
        BlockStateTable::global()
            .state_id(to, &BlockStateTable::global().properties(s))
            .unwrap_or(s)
    };
    if matches!(
        name.as_str(),
        "minecraft:stone_bricks" | "minecraft:stone" | "minecraft:chiseled_stone_bricks"
    ) {
        if rng.next_f32() >= 0.5 {
            return s;
        }
        let mut stairs = |id| {
            st_props(
                id,
                &[
                    (
                        "facing",
                        ["north", "east", "south", "west"][rng.next_u32_bounded(4) as usize],
                    ),
                    ("half", ["top", "bottom"][rng.next_u32_bounded(2) as usize]),
                ],
            )
        };
        let dry = [
            st("minecraft:cracked_stone_bricks"),
            stairs("minecraft:stone_brick_stairs"),
        ];
        let aged = [
            st("minecraft:mossy_stone_bricks"),
            stairs("minecraft:mossy_stone_brick_stairs"),
        ];
        let choices = if rng.next_f32() < moss { aged } else { dry };
        return choices[rng.next_u32_bounded(2) as usize];
    }
    if name.ends_with("_stairs") && rng.next_f32() < 0.5 {
        return match (rng.next_f32() < moss, rng.next_u32_bounded(2)) {
            (true, 0) => copy("minecraft:mossy_stone_brick_stairs"),
            (true, _) => st("minecraft:mossy_stone_brick_slab"),
            (false, 0) => st("minecraft:stone_slab"),
            _ => st("minecraft:stone_brick_slab"),
        };
    }
    if name.ends_with("_slab") && rng.next_f32() < moss {
        return copy("minecraft:mossy_stone_brick_slab");
    }
    if name.ends_with("_wall") && rng.next_f32() < moss {
        return copy("minecraft:mossy_stone_brick_wall");
    }
    s
}
