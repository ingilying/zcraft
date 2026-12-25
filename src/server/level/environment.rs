//! Unified environmental contact & hazard engine (Phase 8 Step 1).
//!
//! Synchronously samples `TickChunkCache` each tick for every living entity to drive:
//! - Underwater oxygen (`DATA_AIR_SUPPLY_ID`) and drowning (`minecraft:drown`)
//! - Lava/fire burning (`FLAG_ON_FIRE`, `minecraft:lava`, `minecraft:in_fire`, `minecraft:on_fire`)
//!   and water extinguishing
//! - Void damage (`y < min_y - 64`, `minecraft:out_of_world`)
//! - Solid block suffocation (`minecraft:in_wall`)
//! - Cactus, sweet berry bush, magma block (`hot_floor`), and powder snow freezing (`freeze`)

use crate::api::DamageKind;
use crate::core::{BlockPos, GameRegistries};
use crate::entity::{
    ActivationState, Collider, EntityId, EntityIdentity, GameMode, LivingStats, PlayerState,
    Transform,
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

type MetadataUpdate = (EntityId, String, Vec<(u8, EntityDataValue)>);

impl ServerLevel {
    /// Runs one tick of environmental contact checks for all living entities.
    pub(super) fn tick_environment(&mut self) {
        let targets: Vec<(EntityId, String)> = self
            .entities
            .query::<(
                &EntityIdentity,
                &ActivationState,
                &LivingStats,
                Option<&PlayerState>,
            )>()
            .iter()
            .filter(|(_, act, living, player)| {
                !living.dead
                    && (player.is_some() || act.active)
                    && !player.is_some_and(|p| p.game_mode == GameMode::Spectator)
            })
            .map(|(ident, _, _, _)| (ident.id, ident.dimension.clone()))
            .collect();

        let regs = GameRegistries::global();
        let mut damages: Vec<(EntityId, DamageKind, f32)> = Vec::new();
        self.profile
            .count(crate::server::level::TickPhase::Environment, targets.len());
        let mut metadata_updates: Vec<MetadataUpdate> = Vec::new();

        for (eid, dim) in targets {
            let min_y = self
                .dimensions
                .get(&dim)
                .map(|d| d.dimension_type.min_y)
                .unwrap_or(-64);

            let (
                pos,
                half_w,
                height,
                is_creative,
                sneaking,
                sprinting,
                has_water_breathing,
                respiration_lvl,
                has_frost_walker,
                has_leather_armor,
            ) = {
                let mut q = self
                    .entities
                    .query_one::<(&Transform, &Collider, Option<&PlayerState>)>(eid);
                let Ok((tf, col, player_opt)) = q.get() else {
                    continue;
                };
                let (
                    is_creative,
                    sneaking,
                    sprinting,
                    water_breathing,
                    respiration,
                    frost_walker,
                    leather,
                ) = if let Some(p) = player_opt {
                    let wb = crate::entity::has_effect(&p.effects, "minecraft:water_breathing")
                        || crate::entity::has_effect(&p.effects, "minecraft:conduit_power");
                    let helmet = p.inventory.get(5);
                    let resp =
                        crate::entity::mining::enchantment_level(helmet, "minecraft:respiration")
                            .unwrap_or(0);
                    let boots = p.inventory.get(8);
                    let fw =
                        crate::entity::mining::enchantment_level(boots, "minecraft:frost_walker")
                            .unwrap_or(0)
                            > 0;
                    let has_leather = [5usize, 6, 7, 8].iter().any(|&slot| {
                        let s = p.inventory.get(slot);
                        !s.is_empty()
                            && regs
                                .items
                                .get_key_by_id(s.item_id)
                                .is_some_and(|k| k.to_string().contains("leather_"))
                    });
                    (
                        p.game_mode == GameMode::Creative,
                        p.sneaking,
                        p.sprinting,
                        wb,
                        resp,
                        fw,
                        has_leather,
                    )
                } else {
                    (false, false, false, false, 0, false, false)
                };
                (
                    tf.position,
                    col.half_width,
                    col.height,
                    is_creative,
                    sneaking,
                    sprinting,
                    water_breathing,
                    respiration,
                    frost_walker,
                    leather,
                )
            };

            // 1. Void damage (applies to Creative too, per vanilla).
            if pos.y < f64::from(min_y - 64) {
                let trigger = if let Some(l) = self.entities.living_mut(eid) {
                    l.void_timer = l.void_timer.saturating_add(1);
                    if l.void_timer >= 10 {
                        l.void_timer = 0;
                        true
                    } else {
                        false
                    }
                } else {
                    false
                };
                if trigger {
                    damages.push((eid, DamageKind::OutOfWorld, 4.0));
                }
            } else if let Some(l) = self.entities.living_mut(eid) {
                l.void_timer = 0;
            }

            if is_creative {
                continue;
            }

            // Sample eye block and AABB blocks synchronously via TickChunkCache.
            let eye_y = pos.y + if sneaking { 1.27 } else { height * 0.85 };
            let eye_bp = BlockPos::new(
                pos.x.floor() as i32,
                eye_y.floor() as i32,
                pos.z.floor() as i32,
            );
            let eye_state = self.get_world_block_sync(&dim, eye_bp);
            let eye_name = regs
                .block_name_from_state(eye_state)
                .unwrap_or_else(|| "minecraft:air".to_owned());

            let min_bx = (pos.x - half_w + 0.001).floor() as i32;
            let max_bx = (pos.x + half_w - 0.001).floor() as i32;
            let min_by = (pos.y + 0.001).floor() as i32;
            let max_by = (pos.y + height - 0.001).floor() as i32;
            let min_bz = (pos.z - half_w + 0.001).floor() as i32;
            let max_bz = (pos.z + half_w - 0.001).floor() as i32;

            let mut in_water = is_water_block(&eye_name, eye_state);
            let mut in_lava = false;
            let mut in_fire = false;
            let mut in_soul_fire = false;
            let mut in_cactus = false;
            let mut in_berry = false;
            let mut in_powder_snow = false;

            for bx in min_bx..=max_bx {
                for by in min_by..=max_by {
                    for bz in min_bz..=max_bz {
                        let st = self.get_world_block_sync(&dim, BlockPos::new(bx, by, bz));
                        if st == 0 {
                            continue;
                        }
                        let Some(name) = regs.block_name_from_state(st) else {
                            continue;
                        };
                        if is_water_block(&name, st) {
                            in_water = true;
                        } else if name == "minecraft:lava" {
                            in_lava = true;
                        } else if name == "minecraft:fire" || name == "minecraft:campfire" {
                            in_fire = true;
                        } else if name == "minecraft:soul_fire" || name == "minecraft:soul_campfire"
                        {
                            in_soul_fire = true;
                        } else if name == "minecraft:cactus" {
                            in_cactus = true;
                        } else if name == "minecraft:sweet_berry_bush" {
                            in_berry = true;
                        } else if name == "minecraft:powder_snow" {
                            in_powder_snow = true;
                        }
                    }
                }
            }

            let below_bp = BlockPos::new(
                pos.x.floor() as i32,
                (pos.y - 0.1).floor() as i32,
                pos.z.floor() as i32,
            );
            let below_state = self.get_world_block_sync(&dim, below_bp);
            let on_magma = regs
                .block_name_from_state(below_state)
                .is_some_and(|n| n == "minecraft:magma_block");

            let eye_submerged = is_water_block(&eye_name, eye_state);
            let eye_suffocating = is_suffocating_block(&eye_name);

            let mut entries: Vec<(u8, EntityDataValue)> = Vec::new();
            let current_tick = self.current_tick;

            if let Some(living) = self.entities.living_mut(eid) {
                // 2. Underwater drowning
                let prev_air = living.air_supply;
                if eye_submerged && !has_water_breathing {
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
                } else if !eye_submerged && living.air_supply < MAX_AIR_SUPPLY {
                    living.air_supply = (living.air_supply + 4).min(MAX_AIR_SUPPLY);
                }
                if living.air_supply != prev_air {
                    entries.push((
                        DATA_AIR_SUPPLY_ID,
                        EntityDataValue::VarInt(living.air_supply.max(0)),
                    ));
                }

                // 3. Fire & Lava
                let was_on_fire = living.fire_ticks > 0;
                if in_water {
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
                        EntityDataValue::Byte(shared_flags(now_on_fire, sneaking, sprinting)),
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
                if on_magma && !sneaking && !has_frost_walker {
                    damages.push((eid, DamageKind::HotFloor, 1.0));
                }

                // 6. Powder snow freezing
                let prev_frozen = living.ticks_frozen;
                if in_powder_snow && !has_leather_armor {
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
                if living.ticks_frozen != prev_frozen {
                    entries.push((
                        DATA_TICKS_FROZEN,
                        EntityDataValue::VarInt(living.ticks_frozen),
                    ));
                }
            }

            if !entries.is_empty() {
                metadata_updates.push((eid, dim, entries));
            }
        }

        for (eid, dim, entries) in metadata_updates {
            if let Ok(body) = encode_set_entity_data(eid, &entries) {
                self.broadcast_in_dimension(
                    &dim,
                    OutboundPacket::new(ids::PLAY_CB_SET_ENTITY_DATA, body),
                );
            }
        }

        for (eid, kind, amount) in damages {
            self.hurt(eid, None, kind, amount);
        }
    }
}

fn is_water_block(name: &str, state_id: u32) -> bool {
    if name == "minecraft:water"
        || name == "minecraft:bubble_column"
        || name == "minecraft:kelp"
        || name == "minecraft:kelp_plant"
        || name == "minecraft:seagrass"
        || name == "minecraft:tall_seagrass"
    {
        return true;
    }
    let props = crate::core::BlockStateTable::global().properties(state_id);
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
