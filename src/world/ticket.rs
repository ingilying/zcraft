//! Moonrise-inspired chunk ticket state machine (`ChunkTicket`, `ChunkLoadLevel`, `TicketManager`).
//!
//! Tracks active tickets (`Player`, `Forced`, `Portal`, `Spawn`), derives per-chunk load levels
//! (`EntityTicking`, `Ticking`, `Border`, `Unloaded`), expires TTL tickets, and tracks idle
//! grace periods for safe chunk unloading.

use std::collections::{HashMap, HashSet};

use crate::core::ChunkPos;

/// Source of a chunk-loading ticket.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum TicketKind {
    /// Kept alive while a player is online in this dimension.
    Player(i32),
    /// Permanently forced chunk area (e.g. `/forceload`).
    Forced,
    /// Temporary ticket created around a Nether/End portal arrival (expires after TTL).
    Portal,
    /// Spawn-chunk ticket.
    Spawn,
}

/// Derived simulation level of a chunk based on all covering tickets.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum ChunkLoadLevel {
    /// Not covered by any active ticket; eligible for idle unloading after grace period.
    Unloaded = 0,
    /// Loaded and packet-cached (e.g. outer view ring), no entity ticking.
    Border = 1,
    /// Executes scheduled block/fluid ticks and light propagation.
    Ticking = 2,
    /// Fully active: executes entity physics, AI, natural spawning, and scheduled ticks.
    EntityTicking = 3,
}

/// A single active ticket anchored at `center`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChunkTicket {
    pub id: u64,
    pub kind: TicketKind,
    pub center: ChunkPos,
    /// Outer Chebyshev radius kept loaded (`Border` level).
    pub load_radius: i32,
    /// Inner Chebyshev radius kept at `EntityTicking` level (`simulation_radius + 1` = `Ticking`).
    pub simulation_radius: i32,
    /// Optional absolute server tick at which this ticket expires.
    pub expires_at_tick: Option<u64>,
}

impl ChunkTicket {
    /// Computes the load level this ticket grants to `pos`.
    #[inline]
    pub fn level_for(&self, pos: ChunkPos) -> ChunkLoadLevel {
        let dist = (pos.x - self.center.x)
            .abs()
            .max((pos.z - self.center.z).abs());
        if dist > self.load_radius {
            ChunkLoadLevel::Unloaded
        } else if dist <= self.simulation_radius {
            ChunkLoadLevel::EntityTicking
        } else if dist <= self.simulation_radius + 1 {
            ChunkLoadLevel::Ticking
        } else {
            ChunkLoadLevel::Border
        }
    }
}

/// Per-dimension chunk ticket manager driving load levels and idle unload candidates.
#[derive(Debug, Default)]
pub struct TicketManager {
    next_id: u64,
    tickets: HashMap<u64, ChunkTicket>,
    player_tickets: HashMap<i32, u64>,
    chunk_levels: HashMap<ChunkPos, ChunkLoadLevel>,
    idle_since: HashMap<ChunkPos, u64>,
    dirty: bool,
}

impl TicketManager {
    pub fn new() -> Self {
        Self::default()
    }

    /// Adds a ticket and returns its unique handle ID.
    pub fn add_ticket(
        &mut self,
        kind: TicketKind,
        center: ChunkPos,
        load_radius: i32,
        simulation_radius: i32,
        ttl_ticks: Option<u64>,
        now_tick: u64,
    ) -> u64 {
        let id = self.next_id;
        self.next_id = self.next_id.wrapping_add(1);
        let load_radius = load_radius.max(0);
        let simulation_radius = simulation_radius.clamp(0, load_radius);
        let expires_at_tick = ttl_ticks.map(|ttl| now_tick.saturating_add(ttl));

        if let TicketKind::Player(player_id) = kind
            && let Some(old_id) = self.player_tickets.insert(player_id, id)
        {
            self.tickets.remove(&old_id);
        }

        self.tickets.insert(
            id,
            ChunkTicket {
                id,
                kind,
                center,
                load_radius,
                simulation_radius,
                expires_at_tick,
            },
        );
        self.dirty = true;
        id
    }

    /// Removes a ticket by ID. Returns `true` if the ticket existed.
    pub fn remove_ticket(&mut self, id: u64) -> bool {
        let Some(removed) = self.tickets.remove(&id) else {
            return false;
        };
        if let TicketKind::Player(player_id) = removed.kind
            && self.player_tickets.get(&player_id) == Some(&id)
        {
            self.player_tickets.remove(&player_id);
        }
        self.dirty = true;
        true
    }

    /// Start the idle timer on departure, even for a view entered and left
    /// between sweeps. The sweep drops entries still covered by another ticket.
    pub(crate) fn note_player_departure(
        &mut self,
        id: i32,
        next: Option<(ChunkPos, i32)>,
        tick: u64,
    ) {
        let Some(ticket) = self
            .player_tickets
            .get(&id)
            .and_then(|key| self.tickets.get(key))
        else {
            return;
        };
        let r = ticket.load_radius;
        if next == Some((ticket.center, r)) {
            return;
        }
        for z in ticket.center.z - r..=ticket.center.z + r {
            for x in ticket.center.x - r..=ticket.center.x + r {
                if next.is_some_and(|(center, radius)| {
                    (x - center.x).abs().max((z - center.z).abs()) <= radius
                }) {
                    continue;
                }
                self.idle_since.insert(ChunkPos::new(x, z), tick);
            }
        }
    }

    /// Inserts or updates a player's ticket. No-ops when center and radii are unchanged.
    pub fn upsert_player_ticket(
        &mut self,
        player_id: i32,
        center: ChunkPos,
        load_radius: i32,
        simulation_radius: i32,
    ) {
        let load_radius = load_radius.max(0);
        let simulation_radius = simulation_radius.clamp(0, load_radius);
        if let Some(&ticket_id) = self.player_tickets.get(&player_id)
            && let Some(ticket) = self.tickets.get_mut(&ticket_id)
        {
            if ticket.center == center
                && ticket.load_radius == load_radius
                && ticket.simulation_radius == simulation_radius
            {
                return;
            }
            ticket.center = center;
            ticket.load_radius = load_radius;
            ticket.simulation_radius = simulation_radius;
            self.dirty = true;
            return;
        }
        self.add_ticket(
            TicketKind::Player(player_id),
            center,
            load_radius,
            simulation_radius,
            None,
            0,
        );
    }

    /// Removes a player's active ticket, if any.
    pub fn remove_player_ticket(&mut self, player_id: i32) -> bool {
        let Some(ticket_id) = self.player_tickets.remove(&player_id) else {
            return false;
        };
        self.tickets.remove(&ticket_id);
        self.dirty = true;
        true
    }

    /// Retains only player tickets whose IDs are in `active_players`.
    pub fn retain_players(&mut self, active_players: &HashSet<i32>) {
        let stale: Vec<i32> = self
            .player_tickets
            .keys()
            .copied()
            .filter(|id| !active_players.contains(id))
            .collect();
        for player_id in stale {
            self.remove_player_ticket(player_id);
        }
    }

    /// Expires all TTL tickets whose `expires_at_tick <= now_tick`. Returns count removed.
    pub fn tick_expirations(&mut self, now_tick: u64) -> usize {
        let expired: Vec<u64> = self
            .tickets
            .values()
            .filter(|t| t.expires_at_tick.is_some_and(|exp| now_tick >= exp))
            .map(|t| t.id)
            .collect();
        let count = expired.len();
        for id in expired {
            self.remove_ticket(id);
        }
        count
    }

    /// Number of currently active tickets.
    pub fn ticket_count(&self) -> usize {
        self.tickets.len()
    }

    fn ensure_rebuilt(&mut self) {
        if !self.dirty {
            return;
        }
        self.chunk_levels.clear();
        for ticket in self.tickets.values() {
            let r = ticket.load_radius;
            for dz in -r..=r {
                for dx in -r..=r {
                    let pos = ChunkPos::new(ticket.center.x + dx, ticket.center.z + dz);
                    let level = ticket.level_for(pos);
                    if level == ChunkLoadLevel::Unloaded {
                        continue;
                    }
                    self.chunk_levels
                        .entry(pos)
                        .and_modify(|cur| {
                            if level > *cur {
                                *cur = level;
                            }
                        })
                        .or_insert(level);
                }
            }
        }
        self.dirty = false;
    }

    /// Returns the effective `ChunkLoadLevel` of `pos`.
    pub fn level_of(&mut self, pos: ChunkPos) -> ChunkLoadLevel {
        self.ensure_rebuilt();
        self.chunk_levels
            .get(&pos)
            .copied()
            .unwrap_or(ChunkLoadLevel::Unloaded)
    }

    /// Returns all chunks currently at `EntityTicking` level.
    pub fn entity_ticking_chunks(&mut self) -> Vec<ChunkPos> {
        self.ensure_rebuilt();
        self.chunk_levels
            .iter()
            .filter(|(_, level)| **level == ChunkLoadLevel::EntityTicking)
            .map(|(pos, _)| *pos)
            .collect()
    }

    /// Returns all chunks at `Ticking` or `EntityTicking` level.
    pub fn ticking_chunks(&mut self) -> Vec<ChunkPos> {
        self.ensure_rebuilt();
        self.chunk_levels
            .iter()
            .filter(|(_, level)| **level >= ChunkLoadLevel::Ticking)
            .map(|(pos, _)| *pos)
            .collect()
    }

    /// Returns every chunk covered by at least one active ticket (`Border` or higher).
    pub fn active_chunks(&mut self) -> HashSet<ChunkPos> {
        self.ensure_rebuilt();
        self.chunk_levels.keys().copied().collect()
    }

    /// Updates idle timestamps for all currently loaded chunks and returns those whose
    /// idle duration has reached `delay_ticks`.
    pub fn drain_unload_candidates(
        &mut self,
        currently_loaded: &HashSet<ChunkPos>,
        now_tick: u64,
        delay_ticks: u64,
    ) -> Vec<ChunkPos> {
        self.ensure_rebuilt();

        // Remove idle tracking for chunks that are no longer loaded or became active again.
        self.idle_since.retain(|pos, _| {
            currently_loaded.contains(pos) && !self.chunk_levels.contains_key(pos)
        });

        for pos in currently_loaded {
            if !self.chunk_levels.contains_key(pos) {
                self.idle_since.entry(*pos).or_insert(now_tick);
            }
        }

        self.idle_since
            .iter()
            .filter(|(_, since)| now_tick.saturating_sub(**since) >= delay_ticks)
            .map(|(pos, _)| *pos)
            .collect()
    }

    /// Marks `pos` as unloaded so its idle entry is cleared.
    pub fn mark_unloaded(&mut self, pos: ChunkPos) {
        self.idle_since.remove(&pos);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn player_ticket_transitions_between_load_levels_and_unloads() {
        let mut tm = TicketManager::new();
        // Player at (0, 0) with load_radius = 4, simulation_radius = 2
        tm.upsert_player_ticket(1, ChunkPos::new(0, 0), 4, 2);

        assert_eq!(
            tm.level_of(ChunkPos::new(0, 0)),
            ChunkLoadLevel::EntityTicking
        );
        assert_eq!(
            tm.level_of(ChunkPos::new(2, -2)),
            ChunkLoadLevel::EntityTicking
        );
        assert_eq!(tm.level_of(ChunkPos::new(3, 0)), ChunkLoadLevel::Ticking);
        assert_eq!(tm.level_of(ChunkPos::new(4, 0)), ChunkLoadLevel::Border);
        assert_eq!(tm.level_of(ChunkPos::new(5, 0)), ChunkLoadLevel::Unloaded);

        // Move player to (10, 0)
        tm.upsert_player_ticket(1, ChunkPos::new(10, 0), 4, 2);
        assert_eq!(tm.level_of(ChunkPos::new(0, 0)), ChunkLoadLevel::Unloaded);
        assert_eq!(
            tm.level_of(ChunkPos::new(10, 0)),
            ChunkLoadLevel::EntityTicking
        );

        let loaded: HashSet<ChunkPos> = [ChunkPos::new(0, 0), ChunkPos::new(10, 0)]
            .into_iter()
            .collect();
        // Grace period not elapsed yet
        assert!(tm.drain_unload_candidates(&loaded, 100, 40).is_empty());
        // Grace period elapsed for (0, 0), while (10, 0) remains active
        let due = tm.drain_unload_candidates(&loaded, 140, 40);
        assert_eq!(due, vec![ChunkPos::new(0, 0)]);
    }

    #[test]
    fn portal_ticket_expires_after_ttl() {
        let mut tm = TicketManager::new();
        tm.add_ticket(
            TicketKind::Portal,
            ChunkPos::new(5, 5),
            2,
            1,
            Some(300),
            1000,
        );
        assert_eq!(
            tm.level_of(ChunkPos::new(5, 5)),
            ChunkLoadLevel::EntityTicking
        );
        assert_eq!(tm.tick_expirations(1299), 0);
        assert_eq!(
            tm.level_of(ChunkPos::new(5, 5)),
            ChunkLoadLevel::EntityTicking
        );

        assert_eq!(tm.tick_expirations(1300), 1);
        assert_eq!(tm.level_of(ChunkPos::new(5, 5)), ChunkLoadLevel::Unloaded);
    }
}
