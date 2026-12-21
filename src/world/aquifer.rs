//! Local aquifer fluid-level & barrier solver (`net.minecraft.world.level.levelgen.Aquifer`).
//!
//! Parses the top-level `"aquifers"` object from MC 26.3 `worldgen/noise_settings/*.json`
//! and classifies every air cavity (`final_density <= 0.0`) as dry cave air, local water
//! pocket, deep lava pool (`Y < -54`), ocean/river water, or an inter-aquifer stone barrier.

use serde_json::Value;

use crate::core::GameRegistries;

use super::density::{ChunkDensityContext, DensityArena, DensityDataPack, NodeId};
use super::noise::coord_hash;

/// Compiled aquifer density-function handles from `noise_settings/*.json`.
#[derive(Debug, Clone)]
pub struct AquiferConfig {
    pub barrier: NodeId,
    pub exclusion: Option<NodeId>,
    pub fluid_level_floodedness: NodeId,
    pub fluid_level_spread: NodeId,
    pub lava: NodeId,
    pub surface_level: NodeId,
    pub sea_level: i32,
    pub default_block: u32,
    pub default_fluid: u32,
    pub lava_fluid: u32,
}

impl AquiferConfig {
    /// Compiles the `"aquifers"` section of a `noise_settings/*.json` document into `arena`.
    pub fn compile_from_noise_settings(
        seed: i64,
        pack: &DensityDataPack,
        arena: &mut DensityArena,
        settings_json: &Value,
    ) -> Result<Option<Self>, String> {
        let Some(aq) = settings_json.get("aquifers").and_then(Value::as_object) else {
            return Ok(None);
        };
        let compile_req = |arena: &mut DensityArena, key: &str| -> Result<NodeId, String> {
            let v = aq
                .get(key)
                .ok_or_else(|| format!("missing aquifers.{key} in noise_settings"))?;
            arena.compile_inline(seed, pack, v)
        };
        let barrier = compile_req(arena, "barrier")?;
        let exclusion = match aq.get("exclusion") {
            Some(v) => Some(arena.compile_inline(seed, pack, v)?),
            None => None,
        };
        let fluid_level_floodedness = compile_req(arena, "fluid_level_floodedness")?;
        let fluid_level_spread = compile_req(arena, "fluid_level_spread")?;
        let lava = compile_req(arena, "lava")?;
        let surface_level = compile_req(arena, "surface_level")?;

        let sea_level = settings_json
            .get("sea_level")
            .and_then(Value::as_i64)
            .unwrap_or(63) as i32;
        let regs = GameRegistries::global();
        let default_block_name = settings_json
            .get("default_block")
            .and_then(Value::as_str)
            .unwrap_or("minecraft:stone");
        let default_fluid_name = settings_json
            .get("default_fluid")
            .and_then(Value::as_str)
            .unwrap_or("minecraft:water");
        let default_block = regs.block_state_id(default_block_name).unwrap_or(1);
        let default_fluid = regs.block_state_id(default_fluid_name).unwrap_or(0);
        let lava_fluid = regs.block_state_id("minecraft:lava").unwrap_or(0);

        Ok(Some(Self {
            barrier,
            exclusion,
            fluid_level_floodedness,
            fluid_level_spread,
            lava,
            surface_level,
            sea_level,
            default_block,
            default_fluid,
            lava_fluid,
        }))
    }

    /// Computes the block state for an empty/cavity cell (`final_density <= 0.0`) at `(x, y, z)`.
    /// Returns `0` for dry air, `default_fluid` for water, `lava_fluid` for deep lava,
    /// or `default_block` if an aquifer barrier wall separates differing fluid levels.
    pub fn compute_fluid_or_barrier(
        &self,
        seed: i64,
        ctx: &mut ChunkDensityContext<'_>,
        x: i32,
        y: i32,
        z: i32,
        preliminary_surface: i32,
    ) -> u32 {
        // Above preliminary surface: ocean/river below sea level, open sky air above.
        if y > preliminary_surface {
            return if y < self.sea_level {
                self.default_fluid
            } else {
                0
            };
        }

        // Deep lava floor (vanilla lava aquifer threshold Y < -54).
        if y < -54 {
            return self.lava_fluid;
        }

        // Check exclusion zone (e.g. near rivers/erosion or shallow depth).
        if let Some(excl) = self.exclusion
            && ctx.eval(excl, x, y, z) <= 0.0
        {
            return if y < self.sea_level {
                self.default_fluid
            } else {
                0
            };
        }

        // Quantize to 16x40x16 aquifer cells matching vanilla NoiseBasedAquifer grid.
        let cell_x = x.div_euclid(16);
        let cell_y = y.div_euclid(40);
        let cell_z = z.div_euclid(16);
        let center_x = cell_x * 16 + 8;
        let center_y = cell_y * 40 + 20;
        let center_z = cell_z * 16 + 8;

        let floodedness = ctx.eval(self.fluid_level_floodedness, center_x, center_y, center_z);
        if floodedness < -0.5 {
            // Dry underground cavern
            return 0;
        }

        let spread = ctx.eval(self.fluid_level_spread, center_x, center_y, center_z);
        let local_fluid_level = if floodedness > 0.4 {
            self.sea_level
        } else {
            let base = center_y + (spread * 16.0).round() as i32;
            base.min(self.sea_level)
        };

        if y >= local_fluid_level {
            return 0;
        }

        // Check if this cell sits on a boundary between adjacent aquifer cells with
        // different fluid heights; if barrier noise is high, place a stone dam wall.
        let on_cell_edge = (x & 15) == 0 || (z & 15) == 0;
        if on_cell_edge {
            let barrier = ctx.eval(self.barrier, x, y, z);
            if barrier > 0.35 {
                let h = coord_hash(seed ^ 0xA001_F3E7, cell_x, cell_y, cell_z);
                if (h & 3) != 0 {
                    return self.default_block;
                }
            }
        }

        // Deep underground lava pockets when lava noise triggers below Y = -10.
        if y < -10 && ctx.eval(self.lava, center_x, center_y, center_z).abs() > 0.3 {
            return self.lava_fluid;
        }

        self.default_fluid
    }
}
