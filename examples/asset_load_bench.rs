//! Measures runtime vanilla asset loading (release): `cargo run --release --example asset_load_bench`

use std::time::Instant;

use zcraft::core::{BlockStateTable, GameRegistries, RuntimeSynchronizedData};
use zcraft::world::dimension::{DimensionNoiseSettings, DimensionTypeRegistry};
use zcraft::world::{
    BlockLightTable, DamageTypeRegistry, GameplayDataPack, LootTableRegistry, OverworldDataPack,
    RecipeRegistry, StructureRegistry, TagRegistry,
};

fn time<T>(label: &str, f: impl FnOnce() -> T) -> T {
    let t = Instant::now();
    let out = f();
    println!("{label:40} {:>8.2} ms", t.elapsed().as_secs_f64() * 1000.0);
    out
}

fn main() {
    let data = std::path::Path::new("assets/vanilla/26.3/data");

    println!("=== Static tables (compile-time generated Rust) ===");
    time("GameRegistries::global()", GameRegistries::global);
    time("BlockLightTable::global()", BlockLightTable::global);
    time("BlockStateTable::global()", BlockStateTable::global);

    println!("\n=== Embedded gameplay tables (generated Rust) ===");
    time("TagRegistry::embedded()", TagRegistry::embedded);
    time(
        "DamageTypeRegistry::embedded()",
        DamageTypeRegistry::embedded,
    );
    time("RecipeRegistry::embedded()", RecipeRegistry::embedded);
    time("LootTableRegistry::embedded()", LootTableRegistry::embedded);
    time("StructureRegistry::embedded()", StructureRegistry::embedded);
    time(
        "DimensionTypeRegistry::embedded()",
        DimensionTypeRegistry::embedded,
    );
    time("OverworldDataPack::embedded()", OverworldDataPack::embedded);
    time(
        "RuntimeSynchronizedData::from_embedded",
        RuntimeSynchronizedData::from_embedded,
    );
    time("GameplayDataPack::embedded()", GameplayDataPack::embedded);
    time("DimensionNoiseSettings::embedded(nether)", || {
        DimensionNoiseSettings::embedded("nether")
    });

    if !data.is_dir() {
        println!("\n(no vanilla datapack at {})", data.display());
        return;
    }

    println!("\n=== Runtime datapack loaders (JSON/NBT parsing) ===");
    let tags = time("TagRegistry::load_from_datapack", || {
        TagRegistry::load_from_datapack(data)
    });
    time("DamageTypeRegistry::load_from_datapack", || {
        DamageTypeRegistry::load_from_datapack(data, &tags)
    });
    time("RecipeRegistry::load_from_datapack", || {
        RecipeRegistry::load_from_datapack(data)
    });
    time("LootTableRegistry::load_all_from_datapack", || {
        LootTableRegistry::load_all_from_datapack(data)
    });
    time("StructureRegistry::load_from_vanilla", || {
        StructureRegistry::load_from_vanilla_datapack(data)
    });
    time("DimensionTypeRegistry::load_from_datapack", || {
        DimensionTypeRegistry::load_from_datapack(data)
    });
    time("OverworldDataPack::load_from_datapack", || {
        OverworldDataPack::load_from_datapack(data)
    });
    time("RuntimeSynchronizedData::load_from_datapack", || {
        RuntimeSynchronizedData::load_from_datapack(data)
    });
    time("GameplayDataPack::load_from_datapack", || {
        GameplayDataPack::load_from_datapack(data)
    });
}
