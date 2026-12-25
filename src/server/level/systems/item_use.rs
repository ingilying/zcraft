//! Timing and eligibility for sustained item use. Only explicit release can fire a weapon.
use crate::core::{GameRegistries, GameplayTables, ItemProps};
use crate::entity::{GameMode, LivingStats, PlayerData, UsingItem};

pub(in crate::server::level) fn eligible(living: &LivingStats, player: &PlayerData) -> bool {
    !living.dead && living.health > 0.0 && player.game_mode != GameMode::Spectator
}

pub(in crate::server::level) enum UseStep {
    Continue,
    Interrupt,
    Finish { props: ItemProps, name: String },
}

pub(in crate::server::level) fn advance(
    using: &mut UsingItem,
    living: &LivingStats,
    player: &PlayerData,
) -> UseStep {
    if !eligible(living, player) || !using.matches(player) {
        return UseStep::Interrupt;
    }
    using.ticks = using.ticks.saturating_add(1);
    let props = GameplayTables::global().item_props(using.item_id);
    let name = GameRegistries::global()
        .items
        .get_key_by_id(using.item_id)
        .map(ToString::to_string)
        .unwrap_or_default();
    if ((props.nutrition > 0 || name.contains("potion"))
        && props.eat_ticks > 0
        && using.ticks >= u32::from(props.eat_ticks))
        || (name == "minecraft:milk_bucket" && using.ticks >= 32)
    {
        UseStep::Finish { props, name }
    } else {
        UseStep::Continue
    }
}

pub(in crate::server::level) enum Release {
    Cancel,
    ShootBow(f32),
    LoadCrossbow,
    ThrowTrident,
}

pub(in crate::server::level) fn release(using: &UsingItem) -> Release {
    let name = GameRegistries::global()
        .items
        .get_key_by_id(using.item_id)
        .map(ToString::to_string)
        .unwrap_or_default();
    match name.as_str() {
        "minecraft:bow" if using.ticks >= 3 => Release::ShootBow(using.ticks.min(20) as f32 / 20.0),
        "minecraft:crossbow" if using.ticks >= 5 => Release::LoadCrossbow,
        "minecraft:trident" if using.ticks >= 10 => Release::ThrowTrident,
        _ => Release::Cancel,
    }
}
