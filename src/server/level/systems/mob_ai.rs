//! Per-tick target candidates. Resolve handles against live components during goal selection.
use crate::core::{Aabb, GameRegistries, Vec3};
use crate::entity::ai::{AvoidSpecies, TargetClass};
use crate::entity::{
    ActivationState, Ageable, Collider, EntityId, EntityIdentity, EntityKind, EntityStore,
    GameMode, LivingStats, MobCore, MobKind, PlayerState, Transform,
};
use std::collections::HashMap;

#[inline]
pub(in crate::server::level) fn spatial_cell(pos: Vec3) -> (i32, i32) {
    ((pos.x.floor() as i32) >> 5, (pos.z.floor() as i32) >> 5)
}

pub(in crate::server::level) fn player_wearing_gold_armor_data(
    player: &crate::entity::PlayerData,
) -> bool {
    let regs = GameRegistries::global();
    for slot in 5..=8 {
        let stack = player.inventory.get(slot);
        if !stack.is_empty()
            && let Some(name) = regs.items.get_key_by_id(stack.item_id)
            && name.namespace() == "minecraft"
            && name.path().starts_with("golden_")
        {
            return true;
        }
    }
    false
}

fn cells(axis: f64, range: f64) -> std::ops::RangeInclusive<i32> {
    let block = axis.floor() as i32;
    // Include the boundary even when subtraction rounds across a cell edge.
    let radius = range.ceil() as i32 + 1;
    (block.saturating_sub(radius) >> 5)..=(block.saturating_add(radius) >> 5)
}

fn player_visibility(player: &PlayerState) -> f64 {
    let mut visibility = if player.sneaking { 0.8 } else { 1.0 };
    if player.effects.iter().any(|effect| {
        crate::core::GameplayTables::global().mob_effect_name(effect.effect_id)
            == Some("minecraft:invisibility")
    }) {
        let armor = (5..=8)
            .filter(|&slot| !player.inventory.get(slot).is_empty())
            .count();
        let cover = (armor as f32 / 4.0).max(0.1);
        visibility *= 0.7 * f64::from(cover);
    }
    visibility
}

// Vanilla MOB_VISIBILITY components only apply in the head slot.
fn disguise(player: &PlayerState) -> Option<MobKind> {
    let head = player.inventory.get(5);
    if head.is_empty() {
        return None;
    }
    let item = GameRegistries::global().items.get_key_by_id(head.item_id)?;
    match item.path() {
        "zombie_head" => Some(MobKind::Zombie),
        "skeleton_skull" => Some(MobKind::Skeleton),
        "creeper_head" => Some(MobKind::Creeper),
        "piglin_head" => Some(MobKind::Piglin),
        _ => None,
    }
}

type MobGrid = HashMap<(i32, i32), Vec<(usize, hecs::Entity)>>;

#[derive(Clone, Copy)]
struct PlayerCandidate {
    position: Vec3,
    sequence: usize,
    id: EntityId,
    attackable: bool,
    gold: bool,
    visibility: f64,
    disguise: Option<MobKind>,
}

impl PlayerCandidate {
    fn detection_range(&self, kind: MobKind, range: f64) -> f64 {
        let masked = self.disguise.is_some_and(|mask| {
            mask == kind
                || (mask == MobKind::Piglin && kind.entity_type_name() == "minecraft:piglin_brute")
        });
        let multiplier = if masked {
            self.visibility * 0.5
        } else {
            self.visibility
        };
        (range * multiplier).max(2.0)
    }
}

#[derive(Default)]
pub(in crate::server::level) struct PlayerGrid {
    cells: HashMap<(i32, i32), Vec<PlayerCandidate>>,
}

#[cfg(test)]
#[derive(Default)]
pub(in crate::server::level) struct NearestPlayers {
    pub visible: Option<(EntityId, Vec3)>,
    pub attackable: Option<(EntityId, Vec3)>,
}

impl PlayerGrid {
    #[cfg(test)]
    pub fn nearest(
        &self,
        pos: Vec3,
        kind: MobKind,
        eligible: impl FnMut(EntityId, Vec3, bool) -> bool,
    ) -> NearestPlayers {
        NearestPlayers {
            visible: self.nearest_matching(kind, pos, pos, 16., |_, _| true),
            attackable: self.nearest_attackable_player(
                kind,
                pos,
                pos,
                kind.follow_range(),
                eligible,
            ),
        }
    }

    /// Paper `NearestAttackableTargetGoal.findTarget()` for players:
    /// `TargetingConditions` checks distance from the mob's feet (`pos`) with
    /// visibility/disguise modifiers, while candidates are ranked by distance
    /// from the mob's eye position (`origin`).
    pub fn nearest_attackable_player(
        &self,
        kind: MobKind,
        pos: Vec3,
        origin: Vec3,
        range: f64,
        mut predicate: impl FnMut(EntityId, Vec3, bool) -> bool,
    ) -> Option<(EntityId, Vec3)> {
        self.nearest_candidate(kind, pos, origin, range, |player| {
            player.attackable && predicate(player.id, player.position, player.gold)
        })
    }

    /// Paper `PhantomAttackPlayerTargetGoal`: nearby players in the phantom's
    /// `boundingBox.inflate(16, 64, 16)` scanned by their highest Y first.
    /// Range is `TargetingConditions.forCombat().range(64)` from mob feet.
    #[allow(clippy::too_many_arguments)]
    pub fn phantom_attack_players(
        &self,
        kind: MobKind,
        pos: Vec3,
        half_width: f64,
        height: f64,
        range: f64,
        mut predicate: impl FnMut(EntityId, Vec3) -> bool,
    ) -> Option<(EntityId, Vec3)> {
        let x_radius = 16.0 + half_width + 0.3;
        let z_radius = x_radius;
        let min_y = pos.y - 64.0 - 1.8;
        let max_y = pos.y + height + 64.0;
        let mut candidates: Vec<(usize, EntityId, Vec3)> = Vec::new();
        for nx in cells(pos.x, x_radius) {
            for nz in cells(pos.z, z_radius) {
                let Some(players) = self.cells.get(&(nx, nz)) else {
                    continue;
                };
                for player in players {
                    let p = player.position;
                    if !player.attackable
                        || (p.x - pos.x).abs() > x_radius
                        || (p.z - pos.z).abs() > z_radius
                        || p.y + 1.8 < min_y
                        || p.y > max_y
                    {
                        continue;
                    }
                    let detection = player.detection_range(kind, range);
                    if p.distance_squared(pos) <= detection * detection {
                        candidates.push((player.sequence, player.id, p));
                    }
                }
            }
        }
        candidates.sort_by(|a, b| {
            b.2.y
                .total_cmp(&a.2.y)
                .then_with(|| a.0.cmp(&b.0))
                .then_with(|| a.1.cmp(&b.1))
        });
        for (_, id, p) in candidates {
            if predicate(id, p) {
                return Some((id, p));
            }
        }
        None
    }

    /// TargetingConditions checks distance from the mob's feet. The query
    /// origin used to rank eligible players can instead be at eye height.
    pub fn nearest_matching(
        &self,
        kind: MobKind,
        pos: Vec3,
        origin: Vec3,
        range: f64,
        mut predicate: impl FnMut(EntityId, Vec3) -> bool,
    ) -> Option<(EntityId, Vec3)> {
        self.nearest_candidate(kind, pos, origin, range, |player| {
            predicate(player.id, player.position)
        })
    }

    fn nearest_candidate(
        &self,
        kind: MobKind,
        pos: Vec3,
        origin: Vec3,
        range: f64,
        mut predicate: impl FnMut(&PlayerCandidate) -> bool,
    ) -> Option<(EntityId, Vec3)> {
        let mut best: Option<(f64, &PlayerCandidate)> = None;
        let search_range = range.max(2.);
        for nx in cells(pos.x, search_range) {
            for nz in cells(pos.z, search_range) {
                let Some(players) = self.cells.get(&(nx, nz)) else {
                    continue;
                };
                for player in players {
                    let d2 = player.position.distance_squared(origin);
                    if player.position.distance_squared(pos)
                        <= player.detection_range(kind, range).powi(2)
                        && best.is_none_or(|(dist, other)| {
                            d2.total_cmp(&dist)
                                .then_with(|| player.sequence.cmp(&other.sequence))
                                .is_lt()
                        })
                        && predicate(player)
                    {
                        best = Some((d2, player));
                    }
                }
            }
        }
        best.map(|(_, p)| (p.id, p.position))
    }
}

pub(in crate::server::level) struct Perception {
    pub players: super::PlayerGroups<PlayerGrid>,
    pub active_mobs: Vec<(EntityId, hecs::Entity)>,
    pub inactive_mobs: Vec<(EntityId, hecs::Entity)>,
    armadillos: MobGrid,
    wolves: MobGrid,
    polar_bears: MobGrid,
    ageable: MobGrid,
    llamas: MobGrid,
    turtles: MobGrid,
    rabbits: MobGrid,
    foxes: MobGrid,
    monsters: MobGrid,
    skeletons: MobGrid,
    zombie_prey: MobGrid,
    illagers: MobGrid,
    fox_land: MobGrid,
    guardian_prey: MobGrid,
    fox_fish: MobGrid,
    wolf_prey: MobGrid,
    farm_animals: MobGrid,
    pub villagers_grid: MobGrid,
    pub golems_grid: MobGrid,
    pub axolotls_grid: MobGrid,
    pub endermites_grid: MobGrid,
    pub piglins_grid: MobGrid,
    pub ocelots_grid: MobGrid,
    pub cats_grid: MobGrid,
    pub hostile_grid: MobGrid,
}

impl Perception {
    pub(in crate::server::level) fn collect(entities: &EntityStore) -> Self {
        let mut players = super::PlayerGroups::<PlayerGrid>::default();
        for (sequence, (ident, tf, living, player)) in entities
            .query::<(&EntityIdentity, &Transform, &LivingStats, &PlayerState)>()
            .iter()
            .enumerate()
        {
            if living.dead || player.game_mode == GameMode::Spectator {
                continue;
            }
            let attackable = matches!(player.game_mode, GameMode::Survival | GameMode::Adventure);
            players
                .group_mut(&ident.dimension)
                .cells
                .entry(spatial_cell(tf.position))
                .or_default()
                .push(PlayerCandidate {
                    position: tf.position,
                    sequence,
                    id: ident.id,
                    attackable,
                    visibility: player_visibility(player),
                    disguise: disguise(player),
                    gold: attackable && player_wearing_gold_armor_data(player),
                });
        }

        // Species and handles are stable until deferred effects run. Use live transforms
        // and preserve query-order ties across 32x32-block cells.
        let mut active_mobs: Vec<(EntityId, hecs::Entity)> = Vec::new();
        let mut inactive_mobs: Vec<(EntityId, hecs::Entity)> = Vec::new();
        let mut armadillos = MobGrid::new();
        let mut wolves = MobGrid::new();
        let mut polar_bears = MobGrid::new();
        let mut ageable = MobGrid::new();
        let mut llamas = MobGrid::new();
        let mut rabbits = MobGrid::new();
        let mut foxes = MobGrid::new();
        let mut monsters = MobGrid::new();
        let mut skeletons = MobGrid::new();
        let mut zombie_prey = MobGrid::new();
        let mut illagers = MobGrid::new();
        let mut fox_land = MobGrid::new();
        let mut guardian_prey = MobGrid::new();
        let mut fox_fish = MobGrid::new();
        let mut wolf_prey = MobGrid::new();
        let mut turtles = MobGrid::new();
        let mut farm_animals: MobGrid = HashMap::new();
        let mut villagers_grid: MobGrid = HashMap::new();
        let mut golems_grid: MobGrid = HashMap::new();
        let mut axolotls_grid: MobGrid = HashMap::new();
        let mut endermites_grid: MobGrid = HashMap::new();
        let mut piglins_grid: MobGrid = HashMap::new();
        let mut ocelots_grid: MobGrid = HashMap::new();
        let mut cats_grid: MobGrid = HashMap::new();
        let mut has_active_golem = false;
        for (seq, (handle, ident, tf, act, living, core)) in entities
            .query::<(
                hecs::Entity,
                &EntityIdentity,
                &Transform,
                &ActivationState,
                &LivingStats,
                &MobCore,
            )>()
            .iter()
            .enumerate()
        {
            if ident.kind == EntityKind::Mob {
                if act.active {
                    active_mobs.push((ident.id, handle));
                    if core.mob_kind == MobKind::IronGolem {
                        has_active_golem = true;
                    }
                } else if !living.dead {
                    inactive_mobs.push((ident.id, handle));
                    if core.mob_kind == MobKind::IronGolem {
                        has_active_golem = true;
                    }
                }
            }
            if !living.dead {
                if matches!(
                    core.mob_kind.entity_type_name(),
                    "minecraft:squid" | "minecraft:glow_squid" | "minecraft:axolotl"
                ) {
                    guardian_prey
                        .entry(spatial_cell(tf.position))
                        .or_default()
                        .push((seq, handle));
                }
                if matches!(
                    core.mob_kind.entity_type_name(),
                    "minecraft:cod" | "minecraft:salmon" | "minecraft:tropical_fish"
                ) {
                    fox_fish
                        .entry(spatial_cell(tf.position))
                        .or_default()
                        .push((seq, handle));
                }
                if matches!(
                    core.mob_kind.entity_type_name(),
                    "minecraft:chicken" | "minecraft:rabbit"
                ) {
                    fox_land
                        .entry(spatial_cell(tf.position))
                        .or_default()
                        .push((seq, handle));
                }
                if matches!(
                    core.mob_kind.entity_type_name(),
                    "minecraft:evoker"
                        | "minecraft:pillager"
                        | "minecraft:vindicator"
                        | "minecraft:illusioner"
                ) {
                    illagers
                        .entry(spatial_cell(tf.position))
                        .or_default()
                        .push((seq, handle));
                }
                if core.mob_kind.is_zombie_family() && core.mob_kind != MobKind::ZombifiedPiglin {
                    zombie_prey
                        .entry(spatial_cell(tf.position))
                        .or_default()
                        .push((seq, handle));
                }
                if matches!(
                    core.mob_kind.entity_type_name(),
                    "minecraft:sheep" | "minecraft:rabbit" | "minecraft:fox"
                ) {
                    wolf_prey
                        .entry(spatial_cell(tf.position))
                        .or_default()
                        .push((seq, handle));
                } else if core.mob_kind.is_abstract_skeleton() {
                    skeletons
                        .entry(spatial_cell(tf.position))
                        .or_default()
                        .push((seq, handle));
                }
                if entities.get_comp::<Ageable>(ident.id).is_some() {
                    ageable
                        .entry(spatial_cell(tf.position))
                        .or_default()
                        .push((seq, handle));
                }
                match core.mob_kind {
                    MobKind::Pig
                    | MobKind::Cow
                    | crate::entity::ai::MOOSHROOM
                    | MobKind::Sheep
                    | MobKind::Chicken => {
                        farm_animals
                            .entry(spatial_cell(tf.position))
                            .or_default()
                            .push((seq, handle));
                    }
                    // AbstractVillager includes wandering traders.
                    kind if kind == MobKind::Villager
                        || kind.entity_type_name() == "minecraft:wandering_trader" =>
                    {
                        villagers_grid
                            .entry(spatial_cell(tf.position))
                            .or_default()
                            .push((seq, handle));
                    }
                    MobKind::IronGolem => {
                        golems_grid
                            .entry(spatial_cell(tf.position))
                            .or_default()
                            .push((seq, handle));
                    }
                    kind if kind.entity_type_name() == "minecraft:axolotl" => {
                        axolotls_grid
                            .entry(spatial_cell(tf.position))
                            .or_default()
                            .push((seq, handle));
                    }
                    MobKind::Endermite => {
                        endermites_grid
                            .entry(spatial_cell(tf.position))
                            .or_default()
                            .push((seq, handle));
                    }
                    // AbstractPiglin includes piglin brutes (WitherSkeleton.registerGoals:39).
                    kind if kind == MobKind::Piglin
                        || kind.entity_type_name() == "minecraft:piglin_brute" =>
                    {
                        piglins_grid
                            .entry(spatial_cell(tf.position))
                            .or_default()
                            .push((seq, handle));
                    }
                    crate::entity::ai::ARMADILLO => armadillos
                        .entry(spatial_cell(tf.position))
                        .or_default()
                        .push((seq, handle)),
                    k if matches!(
                        k.entity_type_name(),
                        "minecraft:llama" | "minecraft:trader_llama"
                    ) =>
                    {
                        llamas
                            .entry(spatial_cell(tf.position))
                            .or_default()
                            .push((seq, handle))
                    }
                    crate::entity::ai::POLAR_BEAR => polar_bears
                        .entry(spatial_cell(tf.position))
                        .or_default()
                        .push((seq, handle)),
                    MobKind::Wolf => wolves
                        .entry(spatial_cell(tf.position))
                        .or_default()
                        .push((seq, handle)),
                    k if k.entity_type_name() == "minecraft:turtle"
                        && entities
                            .get_comp::<Ageable>(ident.id)
                            .is_some_and(|a| a.is_baby) =>
                    {
                        turtles
                            .entry(spatial_cell(tf.position))
                            .or_default()
                            .push((seq, handle))
                    }
                    k if k.entity_type_name() == "minecraft:rabbit" => rabbits
                        .entry(spatial_cell(tf.position))
                        .or_default()
                        .push((seq, handle)),
                    k if k.entity_type_name() == "minecraft:fox" => foxes
                        .entry(spatial_cell(tf.position))
                        .or_default()
                        .push((seq, handle)),
                    k if k.is_hostile() => monsters
                        .entry(spatial_cell(tf.position))
                        .or_default()
                        .push((seq, handle)),
                    MobKind::Cat => {
                        cats_grid
                            .entry(spatial_cell(tf.position))
                            .or_default()
                            .push((seq, handle));
                    }
                    MobKind::Generic(_)
                        if core.mob_kind.entity_type_name() == "minecraft:ocelot" =>
                    {
                        ocelots_grid
                            .entry(spatial_cell(tf.position))
                            .or_default()
                            .push((seq, handle));
                    }
                    _ => {}
                }
            }
        }
        let hostile_grid: MobGrid = if has_active_golem {
            let mut grid: MobGrid = HashMap::new();
            for (seq, (handle, tf, living, core)) in entities
                .query::<(hecs::Entity, &Transform, &LivingStats, &MobCore)>()
                .iter()
                .enumerate()
            {
                if !living.dead
                    && core.mob_kind.is_hostile()
                    && !matches!(core.mob_kind, MobKind::Creeper | MobKind::Ghast)
                {
                    grid.entry(spatial_cell(tf.position))
                        .or_default()
                        .push((seq, handle));
                }
            }
            grid
        } else {
            HashMap::new()
        };

        // Receiving damage can move a mob to another ECS archetype. Keep the
        // order of shared random draws and same-tick alerts independent of it.
        // Server-assigned entity IDs increase in spawn order.
        active_mobs.sort_unstable_by_key(|&(id, _)| id);
        inactive_mobs.sort_unstable_by_key(|&(id, _)| id);

        Self {
            players,
            active_mobs,
            inactive_mobs,
            armadillos,
            wolves,
            polar_bears,
            ageable,
            llamas,
            turtles,
            rabbits,
            foxes,
            monsters,
            skeletons,
            zombie_prey,
            illagers,
            fox_land,
            guardian_prey,
            fox_fish,
            wolf_prey,
            farm_animals,
            villagers_grid,
            golems_grid,
            axolotls_grid,
            endermites_grid,
            piglins_grid,
            ocelots_grid,
            cats_grid,
            hostile_grid,
        }
    }

    /// Paper scans the child's inflated box, then tests the closest adult's distance.
    /// The last equally close candidate wins, even across spatial cell boundaries.
    pub(in crate::server::level) fn nearest_parent(
        &self,
        entities: &EntityStore,
        kind: MobKind,
        dimension: &str,
        origin: Vec3,
        child: Collider,
    ) -> Option<EntityId> {
        let bb = child.bounding_box(origin);
        let scan = Aabb::new(
            bb.min_x - 8.,
            bb.min_y - 4.,
            bb.min_z - 8.,
            bb.max_x + 8.,
            bb.max_y + 4.,
            bb.max_z + 8.,
        );
        let mut best: Option<(f64, usize, EntityId)> = None;
        for x in cells(origin.x, 9.) {
            for z in cells(origin.z, 9.) {
                let Some(bucket) = self.ageable.get(&(x, z)) else {
                    continue;
                };
                for &(seq, handle) in bucket {
                    let mut query = entities.query_handle::<(
                        &EntityIdentity,
                        &MobCore,
                        &Transform,
                        &Ageable,
                        &Collider,
                        &LivingStats,
                    )>(handle);
                    let Ok((ident, core, tf, age, collider, living)) = query.get() else {
                        continue;
                    };
                    if core.mob_kind != kind
                        || ident.dimension != dimension
                        || age.age_ticks < 0
                        || living.dead
                        || !scan.intersects(&collider.bounding_box(tf.position))
                    {
                        continue;
                    }
                    let distance = origin.distance_squared(tf.position);
                    if best.is_none_or(|(d, s, _)| distance < d || (distance == d && seq > s)) {
                        best = Some((distance, seq, ident.id));
                    }
                }
            }
        }
        best.filter(|(d, _, _)| *d >= 9.).map(|(_, _, id)| id)
    }

    pub(in crate::server::level) fn nearby_school_fish(
        &self,
        pos: Vec3,
    ) -> impl Iterator<Item = hecs::Entity> + '_ {
        // Fox fish prey and schoolable fish share the same spatial index.
        cells(pos.x, 9.)
            .flat_map(move |x| cells(pos.z, 9.).filter_map(move |z| self.fox_fish.get(&(x, z))))
            .flatten()
            .map(|&(_, handle)| handle)
    }

    /// Queries the nearest threat of `species` within `AvoidEntityGoal`'s `(max_dist, 3.0, max_dist)` box.
    #[allow(clippy::too_many_arguments)]
    pub(in crate::server::level) fn nearest_threat(
        &self,
        species: AvoidSpecies,
        entities: &EntityStore,
        dimension: &str,
        mob_box: Aabb,
        origin: Vec3,
        max_dist: f64,
        mut eligible: impl FnMut(EntityId, Vec3) -> bool,
    ) -> Option<(EntityId, Vec3)> {
        let grid = match species {
            AvoidSpecies::Player => {
                return self.players.get(dimension)?.nearest_attackable_player(
                    crate::entity::ai::OCELOT,
                    origin,
                    origin,
                    max_dist,
                    |id, pos, _| {
                        pos.y < mob_box.max_y + 3.
                            && pos.y + 1.8 > mob_box.min_y - 3.
                            && eligible(id, pos)
                    },
                );
            }
            AvoidSpecies::Ocelot => &self.ocelots_grid,
            AvoidSpecies::Cat => &self.cats_grid,
            AvoidSpecies::Armadillo => &self.armadillos,
            AvoidSpecies::PolarBear => &self.polar_bears,
            AvoidSpecies::Wolf => &self.wolves,
            AvoidSpecies::Llama => &self.llamas,
            AvoidSpecies::Monster => &self.monsters,
        };
        if grid.is_empty() {
            return None;
        }
        let scan = Aabb {
            min_x: mob_box.min_x - max_dist,
            min_y: mob_box.min_y - 3.0,
            min_z: mob_box.min_z - max_dist,
            max_x: mob_box.max_x + max_dist,
            max_y: mob_box.max_y + 3.0,
            max_z: mob_box.max_z + max_dist,
        };
        let mut best: Option<(f64, usize, EntityId, Vec3)> = None;
        for nx in cells(origin.x, max_dist) {
            for nz in cells(origin.z, max_dist) {
                let Some(bucket) = grid.get(&(nx, nz)) else {
                    continue;
                };
                for &(seq, handle) in bucket {
                    let mut query = entities
                        .query_handle::<(&EntityIdentity, &Transform, &LivingStats, &Collider)>(
                            handle,
                        );
                    let Ok((ident, tf, living, collider)) = query.get() else {
                        continue;
                    };
                    if ident.dimension != dimension
                        || living.dead
                        || !scan.intersects(&collider.bounding_box(tf.position))
                    {
                        continue;
                    }
                    let d2 = tf.position.distance_squared(origin);
                    if d2 <= max_dist * max_dist
                        && best.is_none_or(|(d, s, _, _)| {
                            d2.total_cmp(&d).then_with(|| seq.cmp(&s)).is_lt()
                        })
                        && eligible(ident.id, tf.position)
                    {
                        best = Some((d2, seq, ident.id, tf.position));
                    }
                }
            }
        }
        best.map(|(_, _, id, pos)| (id, pos))
    }

    /// Paper `NearestAttackableTargetGoal.findTarget()` for non-player mobs:
    /// searches `mob_box.inflate(range, range, range)`, checks `TargetingConditions`
    /// range from the mob's feet (`pos`), and ranks by distance from `origin` (`eye`).
    #[allow(clippy::too_many_arguments)]
    pub(in crate::server::level) fn nearest_mob(
        &self,
        class: TargetClass,
        entities: &EntityStore,
        dimension: &str,
        mob_box: Aabb,
        pos: Vec3,
        origin: Vec3,
        range: f64,
        mut eligible: impl FnMut(EntityId, Vec3) -> bool,
    ) -> Option<(EntityId, Vec3)> {
        let grid = match class {
            TargetClass::Villager => &self.villagers_grid,
            TargetClass::Rabbit => &self.rabbits,
            TargetClass::Fox => &self.foxes,
            TargetClass::Wolf => &self.wolves,
            TargetClass::AbstractSkeleton => &self.skeletons,
            TargetClass::ZombieFamily => &self.zombie_prey,
            TargetClass::Illager => &self.illagers,
            TargetClass::FoxLand => &self.fox_land,
            TargetClass::GuardianPrey => &self.guardian_prey,
            TargetClass::FoxFish => &self.fox_fish,
            TargetClass::WolfPrey => &self.wolf_prey,
            TargetClass::Chicken => &self.farm_animals,
            TargetClass::BabyTurtle => &self.turtles,
            TargetClass::IronGolem => &self.golems_grid,
            TargetClass::Axolotl => &self.axolotls_grid,
            TargetClass::Endermite => &self.endermites_grid,
            TargetClass::Piglin => &self.piglins_grid,
            TargetClass::Hostile => &self.hostile_grid,
            TargetClass::Player => unreachable!("players use PlayerGrid"),
        };
        let player = if class == TargetClass::GuardianPrey {
            self.players.get(dimension).and_then(|g| {
                g.nearest_attackable_player(MobKind::Guardian, pos, origin, range, |id, p, _| {
                    pos.distance_squared(p) > 9. && eligible(id, p)
                })
            })
        } else {
            None
        };
        if grid.is_empty() {
            return player;
        }
        let search_box = Aabb {
            min_x: mob_box.min_x - range,
            min_y: mob_box.min_y - range,
            min_z: mob_box.min_z - range,
            max_x: mob_box.max_x + range,
            max_y: mob_box.max_y + range,
            max_z: mob_box.max_z + range,
        };
        let cell_range =
            range + (mob_box.max_x - mob_box.min_x).max(mob_box.max_z - mob_box.min_z) * 0.5 + 1.0;
        let mut best: Option<(f64, usize, EntityId, Vec3)> =
            player.map(|(id, p)| (origin.distance_squared(p), 0, id, p));
        for nx in cells(pos.x, cell_range) {
            for nz in cells(pos.z, cell_range) {
                let Some(bucket) = grid.get(&(nx, nz)) else {
                    continue;
                };
                for &(seq, handle) in bucket {
                    let mut query = entities
                        .query_handle::<(&EntityIdentity, &Transform, &Collider, &LivingStats)>(
                            handle,
                        );
                    let Ok((ident, tf, collider, living)) = query.get() else {
                        continue;
                    };
                    if ident.dimension != dimension
                        || living.dead
                        || (class == TargetClass::Chicken
                            && !entities
                                .get_comp::<MobCore>(ident.id)
                                .is_some_and(|m| m.mob_kind == MobKind::Chicken))
                        || !search_box.intersects(&collider.bounding_box(tf.position))
                    {
                        continue;
                    }
                    let d2 = tf.position.distance_squared(origin);
                    if tf.position.distance_squared(pos) <= range * range
                        && (class != TargetClass::GuardianPrey
                            || tf.position.distance_squared(pos) > 9.)
                        && best.is_none_or(|(d, s, _, _)| {
                            d2.total_cmp(&d).then_with(|| seq.cmp(&s)).is_lt()
                        })
                        && eligible(ident.id, tf.position)
                    {
                        best = Some((d2, seq, ident.id, tf.position));
                    }
                }
            }
        }
        best.map(|(_, _, id, pos)| (id, pos))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn player_search_filters_from_feet_and_ranks_from_query_origin() {
        let mut grid = PlayerGrid::default();
        for (sequence, (x, y)) in [(4., 0.), (3.9, 1.5), (5.9, 1.5), (5., 0.)]
            .into_iter()
            .enumerate()
        {
            grid.cells.entry((0, 0)).or_default().push(PlayerCandidate {
                position: Vec3::new(x, y, 0.),
                sequence,
                id: sequence as EntityId,
                attackable: true,
                visibility: 1.,
                disguise: (sequence == 3).then_some(MobKind::Zombie),
                gold: false,
            });
        }
        let eye = Vec3::new(0., 1.5, 0.);
        let nearest = |kind, origin, range, minimum| {
            grid.nearest_matching(kind, Vec3::ZERO, origin, range, |id, _| id >= minimum)
                .map(|(id, _)| id)
        };
        assert_eq!(nearest(MobKind::Cow, Vec3::ZERO, 6., 0), Some(0));
        assert_eq!(nearest(MobKind::Cow, eye, 6., 0), Some(1));
        assert!(
            grid.nearest_matching(MobKind::Cow, Vec3::ZERO, eye, 6., |id, _| id == 2)
                .is_none()
        );
        assert_eq!(nearest(MobKind::Cow, eye, 6., 3), Some(3));
        assert_eq!(nearest(MobKind::Zombie, eye, 8., 3), None);
    }

    #[test]
    fn excluded_player_does_not_mask_a_farther_combat_target() {
        let mut grid = PlayerGrid::default();
        for (sequence, gold) in [true, false].into_iter().enumerate() {
            grid.cells.entry((0, 0)).or_default().push(PlayerCandidate {
                position: Vec3::new(sequence as f64 + 1.0, 0., 0.),
                sequence,
                id: sequence as EntityId,
                attackable: true,
                visibility: 1.0,
                disguise: None,
                gold,
            });
        }
        let result = grid.nearest(Vec3::ZERO, MobKind::Skeleton, |_, _, gold| !gold);
        assert_eq!(result.visible.unwrap().0, 0);
        assert_eq!(result.attackable.unwrap().0, 1);
    }

    #[test]
    fn player_grid_matches_linear_search_across_cell_boundaries() {
        let mut grid = PlayerGrid::default();
        let mut players = Vec::new();
        for (sequence, x) in [32.0, -32.0, -0.0000000000000001, 0.0, 64.0]
            .into_iter()
            .enumerate()
        {
            let player = PlayerCandidate {
                position: Vec3::new(x, 0., -32.),
                sequence,
                id: sequence as EntityId,
                attackable: sequence % 2 == 0,
                visibility: 1.0,
                disguise: None,
                gold: sequence == 2,
            };
            grid.cells
                .entry(spatial_cell(player.position))
                .or_default()
                .push(player);
            players.push(player);
        }
        for x in -100..=164 {
            for z in [-48., -32.5, -32., -31.5, -16.] {
                let pos = Vec3::new(f64::from(x) * 0.5, 0., z);
                let nearest = grid.nearest(pos, MobKind::Skeleton, |_, _, _| true);
                let linear = |combat: bool| {
                    players
                        .iter()
                        .filter(|p| !combat || p.attackable)
                        .filter(|p| p.position.distance_squared(pos) <= 256.0)
                        .min_by(|a, b| {
                            a.position
                                .distance_squared(pos)
                                .total_cmp(&b.position.distance_squared(pos))
                        })
                };
                assert_eq!(nearest.visible, linear(false).map(|p| (p.id, p.position)));
                assert_eq!(nearest.attackable, linear(true).map(|p| (p.id, p.position)));
            }
        }
    }
}
