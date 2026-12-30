//! Shared bucket transfers for item use and dispenser activation.
use super::super::{OutboundPacket, ServerLevel};
use super::interactions::set_prop;
use crate::core::{BlockPos, BlockStateTable, Direction, GameRegistries, GameplayTables, Vec3};
use crate::entity::{EntityId, ItemStack, MobKind};
use crate::protocol::packets::{encode_sound, ids};

#[derive(Clone, Copy)]
pub(in crate::server::level) enum Bucket<'a> {
    Empty,
    Water,
    Lava,
    PowderSnow,
    Mob(MobKind, &'a ItemStack),
}

impl<'a> Bucket<'a> {
    pub(in crate::server::level) fn from_item(name: &str, stack: &'a ItemStack) -> Option<Self> {
        Some(match name {
            "minecraft:bucket" => Self::Empty,
            "minecraft:water_bucket" => Self::Water,
            "minecraft:lava_bucket" => Self::Lava,
            "minecraft:sulfur_cube_bucket" => {
                Self::Mob(MobKind::by_name("minecraft:sulfur_cube")?, stack)
            }
            _ => Self::Mob(MobKind::from_water_bucket(name)?, stack),
        })
    }

    // SolidBucketItem uses normal block placement for players.
    pub(super) fn for_dispenser(name: &str, stack: &'a ItemStack) -> Option<Self> {
        if name == "minecraft:powder_snow_bucket" {
            Some(Self::PowderSnow)
        } else {
            Self::from_item(name, stack)
        }
    }

    fn is_water(self) -> bool {
        match self {
            Self::Water => true,
            Self::Mob(kind, _) => !kind.is_sulfur_cube(),
            _ => false,
        }
    }
}

pub(super) fn bucket_pickup(state: u32, name: &str) -> Option<(u32, &'static str)> {
    let table = BlockStateTable::global();
    if name == "minecraft:powder_snow" {
        return Some((0, "minecraft:powder_snow_bucket"));
    }
    let mut props = table.properties(state);
    if matches!(name, "minecraft:water" | "minecraft:lava") {
        if props.iter().any(|(k, v)| k == "level" && v != "0") {
            return None;
        }
        return Some((
            0,
            if name == "minecraft:water" {
                "minecraft:water_bucket"
            } else {
                "minecraft:lava_bucket"
            },
        ));
    }
    if props.iter().any(|(k, v)| k == "waterlogged" && v == "true") {
        set_prop(&mut props, "waterlogged", "false".to_owned());
        return Some((table.state_id(name, &props)?, "minecraft:water_bucket"));
    }
    None
}

pub(super) fn washed_item(item: &str, stack: &ItemStack) -> Option<ItemStack> {
    let mut cleaned = stack.clone();
    cleaned.count = 1;
    if crate::core::TagRegistry::global().has_item_tag("minecraft:cauldron_can_remove_dye", item) {
        cleaned.components_mut().dyed_color.take()?;
    } else if item.ends_with("_banner") {
        cleaned.components_mut().banner_patterns.pop()?;
    } else if item.ends_with("_shulker_box") {
        cleaned.item_id = GameRegistries::global().item_id("minecraft:shulker_box")?;
    } else {
        return None;
    }
    Some(cleaned)
}

pub(super) fn cauldron_exchange(
    state: u32,
    block: &str,
    item: &str,
    stack: &ItemStack,
) -> Option<(u32, ItemStack)> {
    let table = BlockStateTable::global();
    let level = table.get_property(state, "level").unwrap_or("0");
    let empty = "minecraft:cauldron";
    let water = "minecraft:water_cauldron";
    let snow = "minecraft:powder_snow_cauldron";
    let lava = "minecraft:lava_cauldron";
    let (next, fill, output) = match item {
        "minecraft:water_bucket" => (water, "3", "minecraft:bucket"),
        "minecraft:powder_snow_bucket" => (snow, "3", "minecraft:bucket"),
        "minecraft:lava_bucket" => (lava, "", "minecraft:bucket"),
        "minecraft:bucket" if block == lava => (empty, "", "minecraft:lava_bucket"),
        "minecraft:bucket" if block == water && level == "3" => {
            (empty, "", "minecraft:water_bucket")
        }
        "minecraft:bucket" if block == snow && level == "3" => {
            (empty, "", "minecraft:powder_snow_bucket")
        }
        "minecraft:glass_bottle" if block == water => match level {
            "1" => (empty, "", "minecraft:potion"),
            "2" => (water, "1", "minecraft:potion"),
            "3" => (water, "2", "minecraft:potion"),
            _ => return None,
        },
        "minecraft:potion"
            if stack.components().potion_id.as_deref() == Some("minecraft:water") =>
        {
            match (block, level) {
                ("minecraft:cauldron", _) => (water, "1", "minecraft:glass_bottle"),
                ("minecraft:water_cauldron", "1") => (water, "2", "minecraft:glass_bottle"),
                ("minecraft:water_cauldron", "2") => (water, "3", "minecraft:glass_bottle"),
                _ => return None,
            }
        }
        _ => return None,
    };
    let next = if fill.is_empty() {
        GameRegistries::global().block_state_id(next)?
    } else {
        table.state_id_from_str_pairs(next, &[("level", fill)])?
    };
    let mut result = ItemStack::from_name(output, 1)?;
    if output == "minecraft:potion" {
        result.components_mut().potion_id = Some("minecraft:water".into());
    }
    Some((next, result))
}

impl ServerLevel {
    /// Extinguishing also melts any remaining powder snow into water.
    pub(in crate::server::level) fn lower_cauldron(state: u32) -> Option<u32> {
        let table = BlockStateTable::global();
        let regs = GameRegistries::global();
        if !matches!(
            regs.block_name_static_from_state(state)?,
            "minecraft:water_cauldron" | "minecraft:powder_snow_cauldron"
        ) {
            return None;
        }
        let level = match table.get_property(state, "level")? {
            "1" => return regs.block_state_id("minecraft:cauldron"),
            "2" => "1",
            "3" => "2",
            _ => return None,
        };
        table.state_id_from_str_pairs("minecraft:water_cauldron", &[("level", level)])
    }

    /// Return the replacement stack only after the world change succeeds.
    pub(in crate::server::level) async fn use_bucket(
        &mut self,
        entity_id: EntityId,
        dim: &str,
        bucket: Bucket<'_>,
        eye: Vec3,
        dir: Vec3,
        survival: bool,
    ) -> Option<&'static str> {
        let world = self.dimensions.get(dim)?;
        let min_y = world.dimension_type.min_y;
        let max_y = min_y + world.dimension_type.height;
        let reach = if survival { 4.5 } else { 5.0 };
        let end = Vec3::new(
            eye.x + dir.x * reach,
            eye.y + dir.y * reach,
            eye.z + dir.z * reach,
        );
        let empty = matches!(bucket, Bucket::Empty);
        let mut cache = super::ChunkReadCache::new(&world.chunks);
        let (_, pos, face) =
            crate::entity::physics::first_block_face(eye, end, empty, |bp| cache.get_block(bp))?;
        if !super::placement::is_in_world_bounds(pos, min_y, max_y) {
            return None;
        }
        let state = cache.get_block(pos);
        let target = if empty
            || (bucket.is_water()
                && super::fluid_redstone::waterloggable(state)
                && !self.with_player(entity_id, |p| p.sneaking).unwrap_or(false))
        {
            pos
        } else {
            pos.relative(face)
        };
        self.apply_bucket(Some(entity_id), dim, bucket, target, face)
            .await
    }

    /// A dispenser supplies its front cell directly. Players first raycast the clicked face.
    pub(super) async fn apply_bucket(
        &mut self,
        player: Option<EntityId>,
        dim: &str,
        bucket: Bucket<'_>,
        target: BlockPos,
        face: Direction,
    ) -> Option<&'static str> {
        let regs = GameRegistries::global();
        let world = self.dimensions.get(dim)?;
        let min_y = world.dimension_type.min_y;
        if !super::placement::is_in_world_bounds(target, min_y, min_y + world.dimension_type.height)
            || world.chunks.get_loaded_sync(target.chunk_pos()).is_none()
        {
            return None;
        }
        let previous_block = self.get_world_block_sync(dim, target);
        if matches!(bucket, Bucket::Empty) {
            let name = regs.block_name_static_from_state(previous_block)?;
            let (new_state, filled) = bucket_pickup(previous_block, name)?;
            self.set_world_block_in(dim, target, new_state).await;
            return Some(filled);
        }
        if matches!(bucket, Bucket::PowderSnow) {
            if previous_block != 0 {
                return None;
            }
            self.set_world_block_in(dim, target, regs.block_state_id("minecraft:powder_snow")?)
                .await;
            return Some("minecraft:bucket");
        }
        let water = bucket.is_water();
        let fluid = if water {
            "minecraft:water"
        } else {
            "minecraft:lava"
        };
        let spawn = Vec3::new(
            f64::from(target.x) + 0.5,
            f64::from(target.y),
            f64::from(target.z) + 0.5,
        );
        if let Bucket::Mob(kind, stack) = bucket
            && kind.is_sulfur_cube()
        {
            if !self.can_spawn_at(dim, spawn) {
                return None;
            }
            self.spawn_mob_initialized(dim, kind, spawn, |builder| {
                crate::entity::components::release_sulfur_cube_from_bucket(builder, kind, stack)
            })?;
            return Some("minecraft:bucket");
        }
        if matches!(bucket, Bucket::Mob(..)) && !self.can_spawn_at(dim, spawn) {
            return None;
        }
        let block_state_id = if water && super::fluid_redstone::waterloggable(previous_block) {
            super::fluid_redstone::waterlogged_state(previous_block)?
        } else {
            if !crate::world::placement::can_be_replaced(previous_block, fluid, face, 0.5, false) {
                return None;
            }
            regs.block_state_id(fluid)?
        };
        let mut placed = block_state_id;
        if let Some(entity_id) = player {
            let mut event = crate::api::BlockPlaceEvent {
                entity_id,
                pos: target,
                block_state_id,
                previous_block,
                cancelled: false,
            };
            self.events.dispatch(&mut event);
            if event.cancelled {
                return None;
            }
            placed = event.block_state_id;
        }
        if !(water && placed == block_state_id && self.evaporate_water(dim, target)) {
            self.set_world_block_in(dim, target, placed).await;
        }
        if let Bucket::Mob(kind, stack) = bucket {
            self.spawn_mob_initialized(dim, kind, spawn, |builder| {
                crate::entity::aquatic::AquaticMob::release(builder, kind, stack)
            })?;
        }
        Some("minecraft:bucket")
    }

    pub(super) fn evaporate_water(&self, dim: &str, pos: BlockPos) -> bool {
        if !self
            .dimensions
            .get(dim)
            .is_some_and(|d| d.dimension_type.water_evaporates)
        {
            return false;
        }
        use crate::protocol::packets::{
            ParticleRandomization, encode_level_particles_with_randomization,
        };
        let tables = GameplayTables::global();
        let origin = Vec3::new(pos.x.into(), pos.y.into(), pos.z.into());
        if let Some(id) = tables.sound_event_id("minecraft:block.fire.extinguish") {
            let pitch = 2.6 + (rand::random::<f32>() - rand::random::<f32>()) * 0.8;
            let center = Vec3::new(origin.x + 0.5, origin.y + 0.5, origin.z + 0.5);
            let body = encode_sound(id, 4, center, 0.5, pitch, self.current_tick as i64);
            self.broadcast_within_range_in_dimension(
                dim,
                center,
                -1,
                16. * 16.,
                OutboundPacket::new(ids::PLAY_CB_SOUND, body),
            );
        }
        if let Some(id) = tables.particle_type_id("minecraft:large_smoke") {
            let body = encode_level_particles_with_randomization(
                false,
                false,
                origin,
                [1.; 3],
                0.,
                8,
                id as i32,
                ParticleRandomization::Alternative,
            );
            self.broadcast_within_range_in_dimension(
                dim,
                origin,
                -1,
                32. * 32.,
                OutboundPacket::new(ids::PLAY_CB_LEVEL_PARTICLES, body),
            );
        }
        true
    }

    pub(in crate::server::level) fn replace_bucket_item(
        &mut self,
        entity_id: EntityId,
        slot_idx: usize,
        is_survival: bool,
        filled_item: &str,
    ) {
        if !is_survival {
            return;
        }
        let Some(filled_stack) = ItemStack::from_name(filled_item, 1) else {
            return;
        };
        self.exchange_bucket(entity_id, slot_idx, filled_stack, true);
    }

    pub(in crate::server::level) fn exchange_bucket(
        &mut self,
        entity_id: EntityId,
        slot_idx: usize,
        filled_stack: ItemStack,
        consume: bool,
    ) {
        let mut overflow = ItemStack::empty();
        if let Some(player) = self.entities.player_mut(entity_id) {
            let mut cur = player.inventory.get(slot_idx).clone();
            if consume {
                cur.split(1);
            }
            if cur.is_empty() {
                player.inventory.set(slot_idx, filled_stack);
            } else {
                player.inventory.set(slot_idx, cur);
                overflow = player.inventory.add_item(filled_stack);
            }
        }
        if !overflow.is_empty()
            && let Some(pos) = self.entities.position(entity_id)
        {
            let dim = self.entity_dimension(entity_id);
            self.spawn_item_entity_in(&dim, overflow, pos, 10);
        }
        self.sync_inventory(entity_id);
        self.broadcast_player_equipment(entity_id);
    }
}
