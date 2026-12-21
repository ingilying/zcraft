//! Villager trading (`MerchantMenu` + `ClientboundMerchantOffersPacket (53)`) (Phase 8 Step 11).

use crate::core::GameRegistries;
use crate::entity::menu::{OpenMenu, OpenMenuKind, click_menu_slots};
use crate::entity::{EntityId, ItemStack};
use crate::protocol::packets::{MerchantOffer, encode_merchant_offers, encode_open_screen, ids};

use super::{OutboundPacket, ServerLevel};

/// Generates villager trade offers scaled by `level` and populated with persisted `uses`.
pub fn villager_offers_for(level: i32, uses: &[i32]) -> Vec<MerchantOffer> {
    let regs = GameRegistries::global();
    let emerald = regs.item_id("minecraft:emerald").unwrap_or(1);
    let wheat = regs.item_id("minecraft:wheat").unwrap_or(1);
    let stick = regs.item_id("minecraft:stick").unwrap_or(1);
    let mut offers = Vec::new();

    if let Some(bread) = ItemStack::from_name("minecraft:bread", 6) {
        offers.push(MerchantOffer {
            cost_a_item_id: emerald,
            cost_a_count: 1,
            result: bread,
            cost_b: None,
            out_of_stock: false,
            uses: 0,
            max_uses: 16,
            xp: 1,
            special_price_diff: 0,
            price_multiplier: 0.05,
            demand: 0,
        });
    }
    if let Some(em_out) = ItemStack::from_name("minecraft:emerald", 1) {
        offers.push(MerchantOffer {
            cost_a_item_id: wheat,
            cost_a_count: 20,
            result: em_out.clone(),
            cost_b: None,
            out_of_stock: false,
            uses: 0,
            max_uses: 16,
            xp: 2,
            special_price_diff: 0,
            price_multiplier: 0.05,
            demand: 0,
        });
        offers.push(MerchantOffer {
            cost_a_item_id: stick,
            cost_a_count: 32,
            result: em_out,
            cost_b: None,
            out_of_stock: false,
            uses: 0,
            max_uses: 16,
            xp: 2,
            special_price_diff: 0,
            price_multiplier: 0.05,
            demand: 0,
        });
    }
    if let Some(pick) = ItemStack::from_name("minecraft:iron_pickaxe", 1) {
        offers.push(MerchantOffer {
            cost_a_item_id: emerald,
            cost_a_count: 3,
            result: pick,
            cost_b: None,
            out_of_stock: false,
            uses: 0,
            max_uses: 12,
            xp: 5,
            special_price_diff: 0,
            price_multiplier: 0.2,
            demand: 0,
        });
    }
    // Level 2+ (Apprentice) unlocked trades
    if level >= 2
        && let Some(golden_carrot) = ItemStack::from_name("minecraft:golden_carrot", 3)
    {
        offers.push(MerchantOffer {
            cost_a_item_id: emerald,
            cost_a_count: 3,
            result: golden_carrot,
            cost_b: None,
            out_of_stock: false,
            uses: 0,
            max_uses: 12,
            xp: 10,
            special_price_diff: 0,
            price_multiplier: 0.05,
            demand: 0,
        });
    }
    // Level 3+ (Journeyman) unlocked trades
    if level >= 3
        && let Some(dpick) = ItemStack::from_name("minecraft:diamond_pickaxe", 1)
    {
        offers.push(MerchantOffer {
            cost_a_item_id: emerald,
            cost_a_count: 14,
            result: dpick,
            cost_b: None,
            out_of_stock: false,
            uses: 0,
            max_uses: 3,
            xp: 15,
            special_price_diff: 0,
            price_multiplier: 0.2,
            demand: 0,
        });
    }

    for (idx, offer) in offers.iter_mut().enumerate() {
        let u = uses.get(idx).copied().unwrap_or(0);
        offer.uses = u;
        offer.out_of_stock = u >= offer.max_uses;
    }
    offers
}

impl ServerLevel {
    /// Restocks all villagers' trade use counters once per Minecraft day.
    pub(super) fn tick_villager_restock(&mut self) {
        if !self.day_time.rem_euclid(24000).eq(&2000) {
            return;
        }
        for entity in self.entities.values_mut() {
            if let Some(mob) = entity.mob.as_mut()
                && mob.mob_kind == crate::entity::MobKind::Villager
            {
                mob.trade_uses.clear();
            }
        }
    }

    /// Opens a villager's `MerchantMenu` for `entity_id` and sends `OpenScreen` +
    /// `ClientboundMerchantOffersPacket (53)`.
    pub(super) async fn open_villager_merchant(
        &mut self,
        entity_id: EntityId,
        villager_id: EntityId,
    ) {
        let container_id = {
            let Some(player) = self
                .entities
                .get_mut(&entity_id)
                .and_then(|e| e.player.as_mut())
            else {
                return;
            };
            let id = i32::from(player.next_container_id.max(1));
            player.next_container_id = if id >= 100 { 1 } else { (id + 1) as u8 };
            id
        };

        let menu = OpenMenu {
            container_id,
            kind: OpenMenuKind::Merchant {
                villager_id,
                slots: [ItemStack::empty(), ItemStack::empty(), ItemStack::empty()],
                selected_trade: 0,
            },
        };
        let menu_type_id = menu.menu_type_id();
        let title = menu.title();
        if let Some(player) = self
            .entities
            .get_mut(&entity_id)
            .and_then(|e| e.player.as_mut())
        {
            player.open_menu = Some(menu);
        }
        if let Ok(body) = encode_open_screen(container_id, menu_type_id, title) {
            self.send_to(
                entity_id,
                OutboundPacket::new(ids::PLAY_CB_OPEN_SCREEN, body),
            );
        }
        let (vlevel, vxp, vuses) = self
            .entities
            .get(&villager_id)
            .and_then(|e| e.mob.as_ref())
            .map(|m| (m.villager_level.max(1), m.villager_xp, m.trade_uses.clone()))
            .unwrap_or((1, 0, Vec::new()));
        let offers = villager_offers_for(vlevel, &vuses);
        self.send_to(
            entity_id,
            OutboundPacket::new(
                ids::PLAY_CB_MERCHANT_OFFERS,
                encode_merchant_offers(container_id, &offers, vlevel, vxp, true, true),
            ),
        );
        self.sync_menu_content(entity_id).await;
    }

    /// Handles `ServerboundSelectTrade (52)`.
    pub(super) async fn handle_select_trade(&mut self, entity_id: EntityId, trade_slot: i32) {
        let idx = trade_slot.max(0) as usize;
        let villager_id = self
            .entities
            .get(&entity_id)
            .and_then(|e| e.player.as_ref())
            .and_then(|p| p.open_menu.as_ref())
            .and_then(|m| match m.kind {
                OpenMenuKind::Merchant { villager_id, .. } => Some(villager_id),
                _ => None,
            });
        let (vlevel, vuses) = villager_id
            .and_then(|vid| self.entities.get(&vid))
            .and_then(|e| e.mob.as_ref())
            .map(|m| (m.villager_level.max(1), m.trade_uses.clone()))
            .unwrap_or((1, Vec::new()));
        let offers = villager_offers_for(vlevel, &vuses);
        if let Some(OpenMenuKind::Merchant {
            slots,
            selected_trade,
            ..
        }) = self
            .entities
            .get_mut(&entity_id)
            .and_then(|e| e.player.as_mut())
            .and_then(|p| p.open_menu.as_mut())
            .map(|m| &mut m.kind)
        {
            *selected_trade = idx;
            slots[2] = compute_merchant_output(&slots[0], offers.get(idx));
        }
        self.sync_menu_content(entity_id).await;
    }

    /// Handles container slot clicks inside an open `MerchantMenu`.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn handle_merchant_click(
        &mut self,
        entity_id: EntityId,
        villager_id: EntityId,
        selected_trade: usize,
        slots: &mut [ItemStack],
        carried: &mut ItemStack,
        slot: i16,
        button: u8,
        mode: u8,
    ) {
        let (vlevel, vuses) = self
            .entities
            .get(&villager_id)
            .and_then(|e| e.mob.as_ref())
            .map(|m| (m.villager_level.max(1), m.trade_uses.clone()))
            .unwrap_or((1, Vec::new()));
        let offers = villager_offers_for(vlevel, &vuses);
        let offer = offers.get(selected_trade);
        let mut traded_xp: Option<i32> = None;

        if slot == 2 && !slots[2].is_empty() && carried.is_empty() {
            if let Some(offer) = offer
                && !offer.out_of_stock
                && !slots[0].is_empty()
                && slots[0].item_id == offer.cost_a_item_id
                && slots[0].count >= offer.cost_a_count
            {
                slots[0].split(offer.cost_a_count);
                *carried = std::mem::take(&mut slots[2]);
                traded_xp = Some(offer.xp.max(1));
            }
        } else {
            let _ = click_menu_slots(slots, carried, i32::from(slot), button, mode, 0, 2, 3, &[2]);
        }

        if let Some(gain_xp) = traded_xp {
            if let Some(mob) = self
                .entities
                .get_mut(&villager_id)
                .and_then(|e| e.mob.as_mut())
            {
                if mob.trade_uses.len() <= selected_trade {
                    mob.trade_uses.resize(selected_trade + 1, 0);
                }
                mob.trade_uses[selected_trade] += 1;
                mob.villager_xp += gain_xp;
                if mob.villager_xp >= 70 && mob.villager_level < 3 {
                    mob.villager_level = 3;
                } else if mob.villager_xp >= 10 && mob.villager_level < 2 {
                    mob.villager_level = 2;
                }
            }
            let dim = self.entity_dimension(entity_id).to_owned();
            let pos = self.player_pos(entity_id);
            self.spawn_experience_orbs(&dim, pos, 3);

            // Push refreshed offers (updated uses / level / unlocked trades) to client.
            if let Some(cid) = self
                .entities
                .get(&entity_id)
                .and_then(|e| e.player.as_ref())
                .and_then(|p| p.open_menu.as_ref())
                .map(|m| m.container_id)
            {
                let (nlvl, nxp, nuses) = self
                    .entities
                    .get(&villager_id)
                    .and_then(|e| e.mob.as_ref())
                    .map(|m| (m.villager_level.max(1), m.villager_xp, m.trade_uses.clone()))
                    .unwrap_or((1, 0, Vec::new()));
                let updated_offers = villager_offers_for(nlvl, &nuses);
                self.send_to(
                    entity_id,
                    OutboundPacket::new(
                        ids::PLAY_CB_MERCHANT_OFFERS,
                        encode_merchant_offers(cid, &updated_offers, nlvl, nxp, true, true),
                    ),
                );
                slots[2] = compute_merchant_output(&slots[0], updated_offers.get(selected_trade));
            }
        } else {
            slots[2] = compute_merchant_output(&slots[0], offer);
        }

        if let Some(OpenMenuKind::Merchant { slots: ms, .. }) = self
            .entities
            .get_mut(&entity_id)
            .and_then(|e| e.player.as_mut())
            .and_then(|p| p.open_menu.as_mut())
            .map(|m| &mut m.kind)
        {
            ms[0] = slots[0].clone();
            ms[1] = slots[1].clone();
            ms[2] = slots[2].clone();
        }
        if let Some(player) = self
            .entities
            .get_mut(&entity_id)
            .and_then(|e| e.player.as_mut())
        {
            for (i, st) in slots[3..39].iter().enumerate() {
                player.inventory.set(9 + i, st.clone());
            }
            player.inventory.carried = carried.clone();
        }
    }
}

fn compute_merchant_output(input_a: &ItemStack, offer: Option<&MerchantOffer>) -> ItemStack {
    let Some(offer) = offer else {
        return ItemStack::empty();
    };
    if !offer.out_of_stock
        && !input_a.is_empty()
        && input_a.item_id == offer.cost_a_item_id
        && input_a.count >= offer.cost_a_count
    {
        offer.result.clone()
    } else {
        ItemStack::empty()
    }
}
