//! AbstractSchoolingFish and FollowFlockLeaderGoal. Links last only for the
//! lifetime of the two entities, including when a fish is picked up in a bucket.
use super::*;
use crate::entity::aquatic::FishSchool;

impl ServerLevel {
    fn school_member(&self, handle: hecs::Entity, dim: &str) -> Option<(EntityId, Vec3)> {
        let mut query = self
            .entities
            .query_handle::<(&EntityIdentity, &LivingStats, &Transform)>(handle);
        let (identity, living, tf) = query.get().ok()?;
        (!living.dead && identity.dimension == dim).then_some((identity.id, tf.position))
    }

    /// Current leader and school size, including the queried fish itself.
    /// Like Paper, followers report size one.
    pub fn fish_school(&self, id: EntityId) -> Option<(Option<EntityId>, usize)> {
        let dim = self.entity_dimension(id);
        let school = self.entities.get_comp::<FishSchool>(id)?;
        let leader = school
            .leader
            .and_then(|h| self.school_member(h, &dim))
            .map(|(id, _)| id);
        let count = school
            .followers
            .iter()
            .filter(|&&h| self.school_member(h, &dim).is_some())
            .count();
        Some((leader, 1 + count))
    }

    pub(super) fn leave_school(&self, id: EntityId) {
        let Some(member) = self.entities.handle(id) else {
            return;
        };
        let leader = self
            .entities
            .get_comp_mut::<FishSchool>(id)
            .and_then(|mut school| {
                school.repath = 0;
                school.leader.take()
            });
        if let Some(leader) = leader
            && let Ok(school) = self.entities.query_handle::<&mut FishSchool>(leader).get()
        {
            school.followers.retain(|&h| h != member);
        }
    }

    pub(super) fn update_school(
        &self,
        i: &ActionGoalInputs<'_>,
        rng: &mut LegacyRandomSource,
    ) -> Option<Vec3> {
        let id = i.mob_id;
        let capacity = i.kind.max_school_size()?;
        let member = self.entities.handle(id)?;
        let leader = self.entities.get_comp::<FishSchool>(id)?.leader;
        if let Some(h) = leader {
            if let Some((_, pos)) = self.school_member(h, i.dim)
                && i.pos.distance_squared(pos) <= 121.
            {
                return Some(pos);
            }
            self.leave_school(id);
            return None;
        }
        {
            let mut school = self.entities.get_comp_mut::<FishSchool>(id)?;
            school
                .followers
                .retain(|&h| self.school_member(h, i.dim).is_some());
            if !school.followers.is_empty() {
                return None;
            }
            let mut delay = || reduced_tick_delay(200 + rng.next_u32_bounded(200) % 20);
            let remaining = school.search_delay.get_or_insert_with(&mut delay);
            if *remaining > 0 {
                *remaining -= 1;
                return None;
            }
            *remaining = delay();
        }

        let bb = self.entities.get_comp::<Collider>(id)?.bounding_box(i.pos);
        let area = crate::core::Aabb::new(
            bb.min_x - 8.,
            bb.min_y - 8.,
            bb.min_z - 8.,
            bb.max_x + 8.,
            bb.max_y + 8.,
            bb.max_z + 8.,
        );
        let mut candidates = Vec::new();
        let mut head = None;
        for handle in i.perception.nearby_school_fish(i.pos) {
            let mut query = self.entities.query_handle::<(
                &EntityIdentity,
                &MobCore,
                &Transform,
                &Collider,
                &FishSchool,
                &MobNavigation,
            )>(handle);
            let Ok((identity, core, tf, collider, school, nav)) = query.get() else {
                continue;
            };
            if identity.dimension != i.dim
                || core.mob_kind != i.kind
                || school.leader.is_some()
                || !area.intersects(&collider.bounding_box(tf.position))
                || !active_mob_goal_definitions(i.kind, false).iter().any(|d| {
                    d.goal == MobGoal::FollowFlockLeader
                        && nav.removed_goal_slots & (1 << d.slot) == 0
                })
            {
                continue;
            }
            if school.followers.is_empty() {
                candidates.push(handle);
            } else if school.followers.len() + 1 < capacity {
                head.get_or_insert((handle, identity.id, tf.position, school.followers.len() + 1));
            }
        }
        // Prefer an existing school. Never turn another leader into a follower.
        let (leader, leader_id, pos, size) = head.unwrap_or((member, id, i.pos, 1));
        let mut following = false;
        for follower in candidates
            .into_iter()
            .filter(|&h| h != leader)
            .take(capacity - size)
        {
            if let Ok(school) = self
                .entities
                .query_handle::<&mut FishSchool>(follower)
                .get()
            {
                school.leader = Some(leader);
                school.repath = 0;
            } else {
                continue;
            }
            self.entities
                .get_comp_mut::<FishSchool>(leader_id)?
                .followers
                .push(follower);
            following |= follower == member;
        }
        following.then_some(pos)
    }
}
