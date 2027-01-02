//! Unified environmental contact & hazard engine (Phase 8 Step 1).
//!
//! Synchronously samples `TickChunkCache` each tick for every living entity to drive:
//! - Underwater oxygen (`DATA_AIR_SUPPLY_ID`) and drowning (`minecraft:drown`)
//! - Lava/fire burning (`FLAG_ON_FIRE`, `minecraft:lava`, `minecraft:in_fire`, `minecraft:on_fire`)
//!   and water extinguishing
//! - Void damage (`y < min_y - 64`, `minecraft:out_of_world`)
//! - Solid block suffocation (`minecraft:in_wall`)
//! - Cactus, sweet berry bush, magma block (`hot_floor`), and powder snow freezing (`freeze`)

use std::sync::OnceLock;

use crate::api::DamageKind;
use crate::core::BlockStateTable;
use crate::core::{BlockPos, GameRegistries, TagRegistry};
use crate::entity::physics::{eyes_in_water, fluid_cell, fluid_positions, fluid_surface, is_water};
use crate::entity::{
    ActivationState, Collider, EntityId, EntityIdentity, GameMode, LivingStats, MobCore,
    PlayerState, Transform,
};
use crate::protocol::entity_data::{
    DATA_AIR_SUPPLY_ID, DATA_SHARED_FLAGS, DATA_TICKS_FROZEN, EntityDataValue,
    encode_set_entity_data, shared_flags,
};
use crate::protocol::packets::ids;
use crate::world::noise::coord_hash;

use super::{OutboundPacket, ServerLevel};

const MAX_AIR_SUPPLY: i32 = 300;
const MAX_FREEZE_TICKS: i32 = 140;

const ENV_WATER: u16 = 1 << 0;
const ENV_LAVA: u16 = 1 << 1;
const ENV_FIRE: u16 = 1 << 2;
const ENV_SOUL_FIRE: u16 = 1 << 3;
const ENV_CACTUS: u16 = 1 << 4;
const ENV_BERRY: u16 = 1 << 5;
const ENV_POWDER_SNOW: u16 = 1 << 6;
const ENV_MAGMA: u16 = 1 << 7;
const ENV_SUFFOCATING: u16 = 1 << 8;
const ENV_CAULDRON: u16 = 1 << 9;

/// Dense per-`BlockState` hazard/fluid/suffocation flags avoiding per-tick string and property allocations.
fn env_block_flags(state_id: u32) -> u16 {
    static TABLE: OnceLock<Vec<u16>> = OnceLock::new();
    let table = TABLE.get_or_init(|| {
        let regs = GameRegistries::global();
        let total = regs.total_block_states() as usize;
        let mut flags = vec![0u16; total];
        for block_id in 0..regs.blocks.len() as u32 {
            let Some(ident) = regs.blocks.get_key_by_id(block_id) else {
                continue;
            };
            let name = ident.to_string();
            let Some((start, count, _)) = regs.block_state_range(&name) else {
                continue;
            };
            let mut base = 0u16;
            match name.as_str() {
                "minecraft:lava" => base |= ENV_LAVA,
                "minecraft:fire" | "minecraft:campfire" => base |= ENV_FIRE,
                "minecraft:soul_fire" | "minecraft:soul_campfire" => base |= ENV_SOUL_FIRE,
                "minecraft:cactus" => base |= ENV_CACTUS,
                "minecraft:sweet_berry_bush" => base |= ENV_BERRY,
                "minecraft:powder_snow" => base |= ENV_POWDER_SNOW,
                "minecraft:magma_block" => base |= ENV_MAGMA,
                "minecraft:water_cauldron"
                | "minecraft:powder_snow_cauldron"
                | "minecraft:lava_cauldron" => base |= ENV_CAULDRON,
                _ => {}
            }
            if is_suffocating_block(&name) {
                base |= ENV_SUFFOCATING;
            }
            let end = (start + count) as usize;
            for (offset, slot) in flags[start as usize..end].iter_mut().enumerate() {
                let st = start + offset as u32;
                let mut f = base;
                if is_water(st) {
                    f |= ENV_WATER;
                }
                *slot = f;
            }
        }
        flags
    });
    table.get(state_id as usize).copied().unwrap_or(0)
}

type MetadataUpdate = (EntityId, String, Vec<(u8, EntityDataValue)>);

impl ServerLevel {
    /// Runs one tick of environmental contact checks for all living entities.
    pub(super) async fn tick_environment(&mut self) {
        let regs = GameRegistries::global();
        let mut damages: Vec<(EntityId, DamageKind, f32)> = Vec::new();
        let mut metadata_updates: Vec<MetadataUpdate> = Vec::new();
        let mut checked = 0usize;
        // Track the remaining levels during the ECS borrow so two entities
        // cannot both extinguish themselves with the last level.
        let mut pots = std::collections::HashMap::new();

        {
            let dimensions = &self.dimensions;
            let fallback_chunks = &self.chunks;
            let current_tick = self.current_tick;
            let mut chunk_cache = super::world_sim::DimChunkCache::new(dimensions, fallback_chunks);

            for (ident, act, tf, col, living, player_opt, mob_opt, effects, cat, dolphin) in
                self.entities.query_mut::<(
                    &EntityIdentity,
                    &ActivationState,
                    &Transform,
                    &Collider,
                    &mut LivingStats,
                    Option<&PlayerState>,
                    Option<&MobCore>,
                    Option<&super::effects::MobMotionEffects>,
                    Option<&crate::entity::components::FelineState>,
                    Option<&mut crate::entity::aquatic::DolphinState>,
                )>()
            {
                if living.dead
                    || (player_opt.is_none() && !act.active)
                    || player_opt.is_some_and(|p| p.game_mode == GameMode::Spectator)
                {
                    continue;
                }
                checked += 1;

                let eid = ident.id;
                let dim = ident.dimension.as_str();
                let min_y = dimensions
                    .get(dim)
                    .map(|d| d.dimension_type.min_y)
                    .unwrap_or(-64);
                let pos = tf.position;
                let height = col.height;
                let mob_eye_height = mob_opt.as_ref().map_or(height * 0.85, |core| {
                    let base = core.mob_kind.dimensions().1;
                    if base > 0.0 {
                        core.mob_kind.eye_height() * (height / base)
                    } else {
                        height * 0.85
                    }
                });
                let (is_creative, sneaking, sprinting) = player_opt
                    .map_or((false, false, false), |p| {
                        (p.game_mode == GameMode::Creative, p.sneaking, p.sprinting)
                    });
                let fire_immune = mob_opt
                    .as_ref()
                    .is_some_and(|m| m.mob_kind.is_fire_immune());

                // 1. Void damage (applies to Creative too, per vanilla).
                if pos.y < f64::from(min_y - 64) {
                    living.void_timer = living.void_timer.saturating_add(1);
                    if living.void_timer >= 10 {
                        living.void_timer = 0;
                        damages.push((eid, DamageKind::OutOfWorld, 4.0));
                    }
                } else {
                    living.void_timer = 0;
                }

                if is_creative {
                    continue;
                }

                // Sample eye block and AABB blocks synchronously via local chunk cache.
                let body = col.bounding_box(pos);
                let eye_y = pos.y + player_opt.map_or(mob_eye_height, |p| p.eye_height());
                let eye_bp = BlockPos::new(
                    pos.x.floor() as i32,
                    eye_y.floor() as i32,
                    pos.z.floor() as i32,
                );
                let cache = chunk_cache.for_dim(dim);
                let eye_state = cache.get_block(eye_bp);
                let eye_flags = env_block_flags(eye_state);

                let mut body_flags = 0;
                let mut extinguish = false;
                let burning = living.fire_ticks > 0;
                for bp in fluid_positions(body) {
                    let st = cache.get_block(bp);
                    if st == 0 {
                        continue;
                    }
                    let mut flags = env_block_flags(st);
                    if flags & ENV_CAULDRON != 0 {
                        let key = (dim.to_owned(), bp);
                        let current = *pots.get(&key).unwrap_or(&st);
                        let level = match BlockStateTable::global().get_property(current, "level") {
                            Some("1") => 1.,
                            Some("2") => 2.,
                            _ => 3.,
                        };
                        let (x, y, z) = (f64::from(bp.x), f64::from(bp.y), f64::from(bp.z));
                        let contents = crate::core::Aabb::new(
                            x + 0.125,
                            y + 0.25,
                            z + 0.125,
                            x + 0.875,
                            y + (6. + 3. * level) / 16.,
                            z + 0.875,
                        );
                        if body.intersects(&contents) {
                            if GameRegistries::global().block_name_static_from_state(current)
                                == Some("minecraft:lava_cauldron")
                            {
                                flags |= ENV_LAVA;
                            } else if burning
                                && !extinguish
                                && let Some(next) = Self::lower_cauldron(current)
                            {
                                pots.insert(key, next);
                                extinguish = true;
                            }
                        }
                    }
                    if let Some(cell) = fluid_cell(st)
                        && fluid_surface(cell, bp, cache.get_block(bp.offset(0, 1, 0)))
                            < body.min_y + 0.001
                    {
                        flags &= !(ENV_WATER | ENV_LAVA);
                    }
                    body_flags |= flags;
                }

                let below_bp = BlockPos::new(
                    pos.x.floor() as i32,
                    (pos.y - 0.1).floor() as i32,
                    pos.z.floor() as i32,
                );
                let below_state = cache.get_block(below_bp);
                let on_magma = (env_block_flags(below_state) & ENV_MAGMA) != 0;

                let eye_submerged = eyes_in_water(eye_y, eye_bp, eye_state, || {
                    cache.get_block(eye_bp.offset(0, 1, 0))
                }) && !fluid_cell(eye_state)
                    .is_some_and(|c| c.bubble_down.is_some());
                let eye_suffocating = (eye_flags & ENV_SUFFOCATING) != 0
                    && crate::world::BlockCollisionTable::global().intersects(
                        eye_state,
                        eye_bp,
                        &crate::core::Aabb::new(
                            pos.x - 0.001,
                            eye_y - 0.001,
                            pos.z - 0.001,
                            pos.x + 0.001,
                            eye_y + 0.001,
                            pos.z + 0.001,
                        ),
                    );
                let in_water = (body_flags & ENV_WATER) != 0;
                let in_lava = (body_flags & ENV_LAVA) != 0;
                let in_fire = (body_flags & ENV_FIRE) != 0;
                let in_soul_fire = (body_flags & ENV_SOUL_FIRE) != 0;
                let in_cactus = (body_flags & ENV_CACTUS) != 0;
                let in_berry = (body_flags & ENV_BERRY) != 0;
                let in_powder_snow = (body_flags & ENV_POWDER_SNOW) != 0;

                let mut entries: Vec<(u8, EntityDataValue)> = Vec::new();

                // 2. Underwater drowning
                let prev_air = living.air_supply;
                if let Some(d) = dolphin {
                    let no_ai = mob_opt.is_some_and(|m| m.no_ai);
                    if no_ai
                        || !eye_submerged
                        || effects.is_some_and(|e| {
                            crate::entity::has_effect(&e.0, "minecraft:water_breathing")
                        })
                    {
                        living.air_supply = 4800;
                    } else {
                        living.air_supply -= 1;
                        if living.air_supply <= -20 {
                            living.air_supply = 0;
                            damages.push((eid, DamageKind::Drown, 2.));
                        }
                    }
                    if !no_ai {
                        let old = d.moisture;
                        let wet = in_water
                            || (dim == crate::world::DIM_OVERWORLD
                                && self.level_data.raining
                                && (cache.exposed_to_rain(pos.block_pos())
                                    || cache.exposed_to_rain(eye_bp)));
                        d.moisture = if wet { 2400 } else { old.saturating_sub(1) };
                        if d.moisture <= 0 {
                            damages.push((eid, DamageKind::DryOut, 1.));
                        }
                        if d.moisture != old {
                            entries.push((18, EntityDataValue::VarInt(d.moisture)));
                        }
                    }
                } else if let Some(max_air) =
                    mob_opt.as_ref().and_then(|m| m.mob_kind.aquatic_air())
                {
                    if in_water
                        || (max_air == 6000
                            && dim == crate::world::DIM_OVERWORLD
                            && self.level_data.raining
                            && (cache.exposed_to_rain(pos.block_pos())
                                || cache.exposed_to_rain(eye_bp)))
                    {
                        living.air_supply = max_air;
                    } else {
                        living.air_supply -= 1;
                        if living.air_supply <= -20 {
                            living.air_supply = 0;
                            damages.push((eid, DamageKind::Drown, 2.));
                        }
                    }
                } else if eye_submerged {
                    let active_effects = player_opt
                        .map(|p| p.effects.as_slice())
                        .or_else(|| effects.map(|e| e.0.as_slice()))
                        .unwrap_or_default();
                    let has_water_breathing =
                        crate::entity::has_effect(active_effects, "minecraft:water_breathing")
                            || crate::entity::has_effect(active_effects, "minecraft:conduit_power");
                    // Breath of the Nautilus prevents air loss without refilling the supply.
                    if has_water_breathing {
                        living.air_supply = (living.air_supply + 4).min(MAX_AIR_SUPPLY);
                    } else if !breathes_underwater(ident.entity_type_id)
                        && !crate::entity::has_effect(
                            active_effects,
                            "minecraft:breath_of_the_nautilus",
                        )
                    {
                        let respiration_lvl = player_opt
                            .and_then(|p| {
                                crate::entity::mining::enchantment_level(
                                    p.inventory.get(5),
                                    "minecraft:respiration",
                                )
                            })
                            .unwrap_or(0);
                        let should_dec = if respiration_lvl > 0 {
                            coord_hash(
                                current_tick as i64,
                                eid,
                                prev_air,
                                i32::from(respiration_lvl),
                            )
                            .is_multiple_of(u64::from(respiration_lvl) + 1)
                        } else {
                            true
                        };
                        if should_dec {
                            living.air_supply -= 1;
                        }
                        if living.air_supply <= -20 {
                            living.air_supply = 0;
                            damages.push((eid, DamageKind::Drown, 2.0));
                        }
                    }
                } else if living.air_supply < MAX_AIR_SUPPLY {
                    living.air_supply = (living.air_supply + 4).min(MAX_AIR_SUPPLY);
                }
                if living.air_supply != prev_air {
                    entries.push((
                        DATA_AIR_SUPPLY_ID,
                        EntityDataValue::VarInt(living.air_supply.max(0)),
                    ));
                }

                // 3. Fire & Lava
                let was_on_fire = living.fire_ticks > 0 || extinguish;
                if fire_immune || in_water || extinguish {
                    living.fire_ticks = 0;
                } else {
                    if in_lava {
                        living.fire_ticks = living.fire_ticks.max(300);
                        damages.push((eid, DamageKind::Lava, 4.0));
                    } else if in_soul_fire {
                        living.fire_ticks = living.fire_ticks.max(160);
                        damages.push((eid, DamageKind::InFire, 2.0));
                    } else if in_fire {
                        living.fire_ticks = living.fire_ticks.max(160);
                        damages.push((eid, DamageKind::InFire, 1.0));
                    }

                    if living.fire_ticks > 0 {
                        living.fire_ticks -= 1;
                        if living.fire_ticks > 0 && living.fire_ticks % 20 == 0 && !in_lava {
                            damages.push((eid, DamageKind::OnFire, 1.0));
                        }
                    }
                }
                let now_on_fire = living.fire_ticks > 0;
                if was_on_fire != now_on_fire {
                    entries.push((
                        DATA_SHARED_FLAGS,
                        EntityDataValue::Byte(player_opt.map_or_else(
                            || {
                                shared_flags(
                                    now_on_fire,
                                    sneaking,
                                    sprinting || cat.is_some_and(|c| c.sprinting),
                                )
                            },
                            |p| p.shared_flags(now_on_fire),
                        )),
                    ));
                }

                // 4. Suffocation
                if eye_suffocating {
                    living.suffocate_timer = living.suffocate_timer.saturating_add(1);
                    if living.suffocate_timer >= 10 {
                        living.suffocate_timer = 0;
                        damages.push((eid, DamageKind::InWall, 1.0));
                    }
                } else {
                    living.suffocate_timer = 0;
                }

                // 5. Block contact hazards
                if in_cactus {
                    damages.push((eid, DamageKind::Cactus, 1.0));
                }
                if in_berry {
                    damages.push((eid, DamageKind::SweetBerryBush, 1.0));
                }
                if on_magma && !sneaking {
                    let has_frost_walker = player_opt.is_some_and(|p| {
                        crate::entity::mining::enchantment_level(
                            p.inventory.get(8),
                            "minecraft:frost_walker",
                        )
                        .unwrap_or(0)
                            > 0
                    });
                    if !has_frost_walker {
                        damages.push((eid, DamageKind::HotFloor, 1.0));
                    }
                }

                // 6. Powder snow freezing
                let prev_frozen = living.ticks_frozen;
                if in_powder_snow {
                    let has_leather_armor = player_opt.is_some_and(|p| {
                        [5usize, 6, 7, 8].iter().any(|&slot| {
                            let s = p.inventory.get(slot);
                            !s.is_empty()
                                && regs
                                    .items
                                    .get_key_by_id(s.item_id)
                                    .is_some_and(|k| k.to_string().contains("leather_"))
                        })
                    });
                    if !has_leather_armor {
                        living.ticks_frozen = (living.ticks_frozen + 1).min(MAX_FREEZE_TICKS);
                        if living.ticks_frozen >= MAX_FREEZE_TICKS {
                            living.freeze_timer = living.freeze_timer.saturating_add(1);
                            if living.freeze_timer >= 40 {
                                living.freeze_timer = 0;
                                damages.push((eid, DamageKind::Freeze, 1.0));
                            }
                        }
                    } else {
                        living.ticks_frozen = (living.ticks_frozen - 2).max(0);
                        living.freeze_timer = 0;
                    }
                } else {
                    living.ticks_frozen = (living.ticks_frozen - 2).max(0);
                    living.freeze_timer = 0;
                }
                if living.ticks_frozen != prev_frozen {
                    entries.push((
                        DATA_TICKS_FROZEN,
                        EntityDataValue::VarInt(living.ticks_frozen),
                    ));
                }

                if !entries.is_empty() {
                    metadata_updates.push((eid, ident.dimension.clone(), entries));
                }
            }
        }
        self.profile
            .count(crate::server::level::TickPhase::Environment, checked);

        for ((dim, pos), state) in pots {
            self.set_world_block_in(&dim, pos, state).await;
        }
        for (eid, dim, entries) in metadata_updates {
            if let Ok(body) = encode_set_entity_data(eid, &entries) {
                self.broadcast_to_observers(
                    &dim,
                    eid,
                    true,
                    OutboundPacket::new(ids::PLAY_CB_SET_ENTITY_DATA, body),
                );
            }
        }

        for (eid, kind, amount) in damages {
            self.hurt(eid, None, kind, amount);
        }
    }
}

fn breathes_underwater(id: u32) -> bool {
    static TABLE: OnceLock<Vec<bool>> = OnceLock::new();
    let table = TABLE.get_or_init(|| {
        let types = &GameRegistries::global().entity_types;
        (0..types.len() as u32)
            .map(|i| {
                types.get_key_by_id(i).is_some_and(|name| {
                    TagRegistry::global()
                        .has_entity_tag("minecraft:can_breathe_under_water", &name.to_string())
                })
            })
            .collect()
    });
    table.get(id as usize).copied().unwrap_or(false)
}

#[cfg(test)]
fn is_inherent_water_block(name: &str) -> bool {
    matches!(
        name,
        "minecraft:water"
            | "minecraft:bubble_column"
            | "minecraft:kelp"
            | "minecraft:kelp_plant"
            | "minecraft:seagrass"
            | "minecraft:tall_seagrass"
    )
}

#[cfg(test)]
fn is_water_block(name: &str, state_id: u32) -> bool {
    if is_inherent_water_block(name) {
        return true;
    }
    let props = BlockStateTable::global().properties(state_id);
    props.iter().any(|(k, v)| k == "waterlogged" && v == "true")
}

fn is_suffocating_block(name: &str) -> bool {
    !(name == "minecraft:air"
        || name == "minecraft:cave_air"
        || name == "minecraft:void_air"
        || name == "minecraft:water"
        || name == "minecraft:lava"
        || name == "minecraft:fire"
        || name == "minecraft:soul_fire"
        || name == "minecraft:powder_snow"
        || name == "minecraft:cobweb"
        || name == "minecraft:nether_portal"
        || name == "minecraft:end_portal"
        || name == "minecraft:cactus"
        || name == "minecraft:sweet_berry_bush"
        || name == "minecraft:scaffolding"
        || name == "minecraft:vine"
        || name == "minecraft:ladder"
        || name == "minecraft:torch"
        || name == "minecraft:wall_torch"
        || name == "minecraft:soul_torch"
        || name == "minecraft:redstone_torch"
        || name == "minecraft:redstone_wire"
        || name == "minecraft:lever"
        || name == "minecraft:snow"
        || name == "minecraft:tall_grass"
        || name == "minecraft:short_grass"
        || name == "minecraft:fern"
        || name == "minecraft:wheat"
        || name == "minecraft:carrots"
        || name == "minecraft:potatoes"
        || name == "minecraft:beetroots"
        || name == "minecraft:sugar_cane"
        || name == "minecraft:glass"
        || name.ends_with("_glass")
        || name.ends_with("_glass_pane")
        || name.ends_with("_leaves")
        || name.ends_with("_slab")
        || name.ends_with("_stairs")
        || name.ends_with("_fence")
        || name.ends_with("_fence_gate")
        || name.ends_with("_door")
        || name.ends_with("_trapdoor")
        || name.ends_with("_button")
        || name.ends_with("_pressure_plate")
        || name.ends_with("_sign")
        || name.ends_with("_carpet")
        || name.ends_with("_bed")
        || name.ends_with("_sapling")
        || name.contains("rail")
        || name.contains("campfire")
        || name.contains("chest")
        || name.contains("lantern")
        || name.contains("flower"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cached_env_flags_match_all_registered_states() {
        let regs = GameRegistries::global();
        for state in 0..regs.total_block_states() {
            let name = regs
                .block_name_from_state(state)
                .unwrap_or_else(|| "minecraft:air".to_owned());
            let mut expected = 0u16;
            if is_water_block(&name, state) {
                expected |= ENV_WATER;
            }
            match name.as_str() {
                "minecraft:lava" => expected |= ENV_LAVA,
                "minecraft:fire" | "minecraft:campfire" => expected |= ENV_FIRE,
                "minecraft:soul_fire" | "minecraft:soul_campfire" => expected |= ENV_SOUL_FIRE,
                "minecraft:cactus" => expected |= ENV_CACTUS,
                "minecraft:sweet_berry_bush" => expected |= ENV_BERRY,
                "minecraft:powder_snow" => expected |= ENV_POWDER_SNOW,
                "minecraft:magma_block" => expected |= ENV_MAGMA,
                "minecraft:water_cauldron"
                | "minecraft:powder_snow_cauldron"
                | "minecraft:lava_cauldron" => expected |= ENV_CAULDRON,
                _ => {}
            }
            if is_suffocating_block(&name) {
                expected |= ENV_SUFFOCATING;
            }
            assert_eq!(env_block_flags(state), expected, "state {state} ({name})");
        }
    }
}
