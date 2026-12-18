use zcraft::core::{MC_VERSION, PROTOCOL_VERSION, TICKS_PER_SECOND, WORLD_VERSION};

fn main() {
    println!(
        "ZCraft Server (target Minecraft {MC_VERSION}, protocol {PROTOCOL_VERSION}, world data {WORLD_VERSION}, {TICKS_PER_SECOND} TPS)"
    );
}
