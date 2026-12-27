//! Data-driven vanilla crafting and smelting recipe engine (`data/minecraft/recipe/*.json`).

use std::collections::HashMap;
use std::fs;
use std::path::Path;

use crate::entity::ItemStack;

use super::tags::TagRegistry;

/// Compile-time generated ingredient (see `examples/asset_codegen.rs`).
pub enum IngredientStatic {
    Item(&'static str),
    Tag(&'static str),
    AnyOf(&'static [IngredientStatic]),
}

impl IngredientStatic {
    pub(crate) fn build(&self) -> Ingredient {
        match self {
            Self::Item(id) => Ingredient::Item((*id).to_owned()),
            Self::Tag(tag) => Ingredient::Tag((*tag).to_owned()),
            Self::AnyOf(items) => {
                Ingredient::AnyOf(items.iter().map(IngredientStatic::build).collect())
            }
        }
    }
}

pub struct ShapedRecipeStatic {
    pub id: &'static str,
    pub width: usize,
    pub height: usize,
    pub pattern: &'static [Option<IngredientStatic>],
    pub result_item: &'static str,
    pub result_count: u8,
}

pub struct ShapelessRecipeStatic {
    pub id: &'static str,
    pub ingredients: &'static [IngredientStatic],
    pub result_item: &'static str,
    pub result_count: u8,
}

pub struct SmeltingRecipeStatic {
    pub id: &'static str,
    pub recipe_type: &'static str,
    pub ingredient: IngredientStatic,
    pub result_item: &'static str,
    pub result_count: u8,
    pub cooking_time: u32,
    pub experience: f32,
}

pub struct StonecuttingRecipeStatic {
    pub id: &'static str,
    pub ingredient: IngredientStatic,
    pub result_item: &'static str,
    pub result_count: u8,
}

pub struct BrewingRecipeStatic {
    pub id: &'static str,
    pub input_item: IngredientStatic,
    pub input_potion: Option<&'static str>,
    pub reagent: IngredientStatic,
    pub output_item: &'static str,
    pub output_count: u8,
    pub output_potion: Option<&'static str>,
}

pub struct SmithingTransformRecipeStatic {
    pub id: &'static str,
    pub template: IngredientStatic,
    pub base: IngredientStatic,
    pub addition: IngredientStatic,
    pub result_item: &'static str,
    pub result_count: u8,
}

pub struct SmithingTrimRecipeStatic {
    pub id: &'static str,
    pub template: IngredientStatic,
    pub base: IngredientStatic,
    pub addition: IngredientStatic,
    pub pattern: &'static str,
}

pub struct TransmuteRecipeStatic {
    pub id: &'static str,
    pub input: IngredientStatic,
    pub material: IngredientStatic,
    pub result_item: Option<&'static str>,
    pub result_count: u8,
    pub material_count_min: u8,
    pub material_count_max: u8,
    pub add_material_count: bool,
}

pub struct DyeRecipeStatic {
    pub id: &'static str,
    pub target: IngredientStatic,
    pub dye: IngredientStatic,
    pub result_item: &'static str,
    pub result_count: u8,
}

pub struct ImbueRecipeStatic {
    pub id: &'static str,
    pub source: IngredientStatic,
    pub material: IngredientStatic,
    pub result_item: &'static str,
    pub result_count: u8,
}

pub struct DecoratedPotRecipeStatic {
    pub id: &'static str,
    pub back: IngredientStatic,
    pub front: IngredientStatic,
    pub left: IngredientStatic,
    pub right: IngredientStatic,
    pub result_item: &'static str,
    pub result_count: u8,
}

pub struct BannerDuplicateRecipeStatic {
    pub id: &'static str,
    pub banner: IngredientStatic,
    pub result_item: &'static str,
    pub result_count: u8,
}

pub enum SpecialRecipeKindStatic {
    RepairItem,
    FireworkRocket {
        shell: IngredientStatic,
        fuel: IngredientStatic,
        star: IngredientStatic,
        result_item: &'static str,
        result_count: u8,
    },
    FireworkStar {
        dye: IngredientStatic,
        fuel: IngredientStatic,
        shapes: &'static [IngredientStatic],
        trail: IngredientStatic,
        twinkle: IngredientStatic,
        result_item: &'static str,
    },
    FireworkStarFade {
        target: IngredientStatic,
        dye: IngredientStatic,
        result_item: &'static str,
    },
    BookCloning {
        source: IngredientStatic,
        material: IngredientStatic,
        result_item: &'static str,
    },
    MapExtending {
        map: IngredientStatic,
        material: IngredientStatic,
        result_item: Option<&'static str>,
    },
    ShieldDecoration {
        target: IngredientStatic,
        banner: IngredientStatic,
        result_item: &'static str,
    },
}

pub struct SpecialRecipeStatic {
    pub id: &'static str,
    pub kind: SpecialRecipeKindStatic,
}

include!("../generated/recipes.rs");

/// A single ingredient matcher (exact item ID, `#item_tag`, or union of alternatives).
#[derive(Debug, Clone, PartialEq)]
pub enum Ingredient {
    Item(String),
    Tag(String),
    AnyOf(Vec<Ingredient>),
}

impl Ingredient {
    pub fn from_json(v: &serde_json::Value) -> Option<Self> {
        match v {
            serde_json::Value::String(s) => {
                if s.starts_with('#') {
                    Some(Self::Tag(s.clone()))
                } else {
                    Some(Self::Item(s.clone()))
                }
            }
            serde_json::Value::Array(arr) => {
                let subs: Vec<Ingredient> = arr.iter().filter_map(Self::from_json).collect();
                if subs.is_empty() {
                    None
                } else {
                    Some(Self::AnyOf(subs))
                }
            }
            serde_json::Value::Object(map) => {
                if let Some(item) = map.get("item").and_then(|x| x.as_str()) {
                    Some(Self::Item(item.to_owned()))
                } else {
                    map.get("tag")
                        .and_then(|x| x.as_str())
                        .map(|tag| Self::Tag(format!("#{}", tag.strip_prefix('#').unwrap_or(tag))))
                }
            }
            _ => None,
        }
    }

    pub fn matches(&self, item_id: &str, tags: &TagRegistry) -> bool {
        match self {
            Self::Item(expected) => expected == item_id,
            Self::Tag(tag) => tags.has_item_tag(tag, item_id),
            Self::AnyOf(alts) => alts.iter().any(|a| a.matches(item_id, tags)),
        }
    }
}

/// Shaped crafting recipe (`minecraft:crafting_shaped`).
#[derive(Debug, Clone, PartialEq)]
pub struct ShapedRecipe {
    pub id: String,
    pub width: usize,
    pub height: usize,
    pub pattern: Vec<Option<Ingredient>>,
    pub result_item: String,
    pub result_count: u8,
}

/// Shapeless crafting recipe (`minecraft:crafting_shapeless`).
#[derive(Debug, Clone, PartialEq)]
pub struct ShapelessRecipe {
    pub id: String,
    pub ingredients: Vec<Ingredient>,
    pub result_item: String,
    pub result_count: u8,
}

/// Furnace / Blast Furnace / Smoker / Campfire cooking recipe.
#[derive(Debug, Clone, PartialEq)]
pub struct SmeltingRecipe {
    pub id: String,
    pub recipe_type: String,
    pub ingredient: Ingredient,
    pub result_item: String,
    pub result_count: u8,
    pub cooking_time: u32,
    pub experience: f32,
}

/// Single-item stonecutting recipe (`minecraft:stonecutting`).
#[derive(Debug, Clone, PartialEq)]
pub struct StonecuttingRecipe {
    pub id: String,
    pub ingredient: Ingredient,
    pub result_item: String,
    pub result_count: u8,
}

/// Potion brewing recipe (`minecraft:brewing`).
#[derive(Debug, Clone, PartialEq)]
pub struct BrewingRecipe {
    pub id: String,
    pub input_item: Ingredient,
    pub input_potion: Option<String>,
    pub reagent: Ingredient,
    pub output_item: String,
    pub output_count: u8,
    pub output_potion: Option<String>,
}

/// Smithing transform recipe (`minecraft:smithing_transform`).
#[derive(Debug, Clone, PartialEq)]
pub struct SmithingTransformRecipe {
    pub id: String,
    pub template: Ingredient,
    pub base: Ingredient,
    pub addition: Ingredient,
    pub result_item: String,
    pub result_count: u8,
}

/// Smithing armor-trim recipe (`minecraft:smithing_trim`).
#[derive(Debug, Clone, PartialEq)]
pub struct SmithingTrimRecipe {
    pub id: String,
    pub template: Ingredient,
    pub base: Ingredient,
    pub addition: Ingredient,
    pub pattern: String,
}

/// Component-preserving transmute recipe (`minecraft:crafting_transmute`).
#[derive(Debug, Clone, PartialEq)]
pub struct TransmuteRecipe {
    pub id: String,
    pub input: Ingredient,
    pub material: Ingredient,
    pub result_item: Option<String>,
    pub result_count: u8,
    pub material_count_min: u8,
    pub material_count_max: u8,
    pub add_material_count: bool,
}

/// Dye recipe (`minecraft:crafting_dye`).
#[derive(Debug, Clone, PartialEq)]
pub struct DyeRecipe {
    pub id: String,
    pub target: Ingredient,
    pub dye: Ingredient,
    pub result_item: String,
    pub result_count: u8,
}

/// Tipped-arrow imbue recipe (`minecraft:crafting_imbue`).
#[derive(Debug, Clone, PartialEq)]
pub struct ImbueRecipe {
    pub id: String,
    pub source: Ingredient,
    pub material: Ingredient,
    pub result_item: String,
    pub result_count: u8,
}

/// Decorated pot recipe (`minecraft:crafting_decorated_pot`).
#[derive(Debug, Clone, PartialEq)]
pub struct DecoratedPotRecipe {
    pub id: String,
    pub back: Ingredient,
    pub front: Ingredient,
    pub left: Ingredient,
    pub right: Ingredient,
    pub result_item: String,
    pub result_count: u8,
}

/// Banner duplicate recipe (`minecraft:crafting_special_bannerduplicate`).
#[derive(Debug, Clone, PartialEq)]
pub struct BannerDuplicateRecipe {
    pub id: String,
    pub banner: Ingredient,
    pub result_item: String,
    pub result_count: u8,
}

/// Additional vanilla special crafting recipes (repair, fireworks, cloning, map, shield).
#[derive(Debug, Clone, PartialEq)]
pub enum SpecialRecipeKind {
    RepairItem,
    FireworkRocket {
        shell: Ingredient,
        fuel: Ingredient,
        star: Ingredient,
        result_item: String,
        result_count: u8,
    },
    FireworkStar {
        dye: Ingredient,
        fuel: Ingredient,
        shapes: Vec<Ingredient>,
        trail: Ingredient,
        twinkle: Ingredient,
        result_item: String,
    },
    FireworkStarFade {
        target: Ingredient,
        dye: Ingredient,
        result_item: String,
    },
    BookCloning {
        source: Ingredient,
        material: Ingredient,
        result_item: String,
    },
    MapExtending {
        map: Ingredient,
        material: Ingredient,
        result_item: Option<String>,
    },
    ShieldDecoration {
        target: Ingredient,
        banner: Ingredient,
        result_item: String,
    },
}

#[derive(Debug, Clone, PartialEq)]
pub struct SpecialRecipe {
    pub id: String,
    pub kind: SpecialRecipeKind,
}

/// Registry of all vanilla crafting, cooking, brewing, stonecutting, and smithing recipes.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct RecipeRegistry {
    shaped: Vec<ShapedRecipe>,
    shapeless: Vec<ShapelessRecipe>,
    smelting: Vec<SmeltingRecipe>,
    stonecutting: Vec<StonecuttingRecipe>,
    brewing: Vec<BrewingRecipe>,
    smithing_transform: Vec<SmithingTransformRecipe>,
    smithing_trim: Vec<SmithingTrimRecipe>,
    transmute: Vec<TransmuteRecipe>,
    dye: Vec<DyeRecipe>,
    imbue: Vec<ImbueRecipe>,
    decorated_pot: Vec<DecoratedPotRecipe>,
    banner_duplicate: Vec<BannerDuplicateRecipe>,
    special: Vec<SpecialRecipe>,
}

impl RecipeRegistry {
    pub fn empty() -> Self {
        Self::default()
    }

    /// Builds the registry from compile-time generated vanilla recipe tables.
    pub fn embedded() -> Self {
        Self {
            shaped: SHAPED_RECIPES
                .iter()
                .map(|r| ShapedRecipe {
                    id: r.id.to_owned(),
                    width: r.width,
                    height: r.height,
                    pattern: r
                        .pattern
                        .iter()
                        .map(|p| p.as_ref().map(|i| i.build()))
                        .collect(),
                    result_item: r.result_item.to_owned(),
                    result_count: r.result_count,
                })
                .collect(),
            shapeless: SHAPELESS_RECIPES
                .iter()
                .map(|r| ShapelessRecipe {
                    id: r.id.to_owned(),
                    ingredients: r.ingredients.iter().map(IngredientStatic::build).collect(),
                    result_item: r.result_item.to_owned(),
                    result_count: r.result_count,
                })
                .collect(),
            smelting: SMELTING_RECIPES
                .iter()
                .map(|r| SmeltingRecipe {
                    id: r.id.to_owned(),
                    recipe_type: r.recipe_type.to_owned(),
                    ingredient: r.ingredient.build(),
                    result_item: r.result_item.to_owned(),
                    result_count: r.result_count,
                    cooking_time: r.cooking_time,
                    experience: r.experience,
                })
                .collect(),
            stonecutting: STONECUTTING_RECIPES
                .iter()
                .map(|r| StonecuttingRecipe {
                    id: r.id.to_owned(),
                    ingredient: r.ingredient.build(),
                    result_item: r.result_item.to_owned(),
                    result_count: r.result_count,
                })
                .collect(),
            brewing: BREWING_RECIPES
                .iter()
                .map(|r| BrewingRecipe {
                    id: r.id.to_owned(),
                    input_item: r.input_item.build(),
                    input_potion: r.input_potion.map(str::to_owned),
                    reagent: r.reagent.build(),
                    output_item: r.output_item.to_owned(),
                    output_count: r.output_count,
                    output_potion: r.output_potion.map(str::to_owned),
                })
                .collect(),
            smithing_transform: SMITHING_TRANSFORM_RECIPES
                .iter()
                .map(|r| SmithingTransformRecipe {
                    id: r.id.to_owned(),
                    template: r.template.build(),
                    base: r.base.build(),
                    addition: r.addition.build(),
                    result_item: r.result_item.to_owned(),
                    result_count: r.result_count,
                })
                .collect(),
            smithing_trim: SMITHING_TRIM_RECIPES
                .iter()
                .map(|r| SmithingTrimRecipe {
                    id: r.id.to_owned(),
                    template: r.template.build(),
                    base: r.base.build(),
                    addition: r.addition.build(),
                    pattern: r.pattern.to_owned(),
                })
                .collect(),
            transmute: TRANSMUTE_RECIPES
                .iter()
                .map(|r| TransmuteRecipe {
                    id: r.id.to_owned(),
                    input: r.input.build(),
                    material: r.material.build(),
                    result_item: r.result_item.map(str::to_owned),
                    result_count: r.result_count,
                    material_count_min: r.material_count_min,
                    material_count_max: r.material_count_max,
                    add_material_count: r.add_material_count,
                })
                .collect(),
            dye: DYE_RECIPES
                .iter()
                .map(|r| DyeRecipe {
                    id: r.id.to_owned(),
                    target: r.target.build(),
                    dye: r.dye.build(),
                    result_item: r.result_item.to_owned(),
                    result_count: r.result_count,
                })
                .collect(),
            imbue: IMBUE_RECIPES
                .iter()
                .map(|r| ImbueRecipe {
                    id: r.id.to_owned(),
                    source: r.source.build(),
                    material: r.material.build(),
                    result_item: r.result_item.to_owned(),
                    result_count: r.result_count,
                })
                .collect(),
            decorated_pot: DECORATED_POT_RECIPES
                .iter()
                .map(|r| DecoratedPotRecipe {
                    id: r.id.to_owned(),
                    back: r.back.build(),
                    front: r.front.build(),
                    left: r.left.build(),
                    right: r.right.build(),
                    result_item: r.result_item.to_owned(),
                    result_count: r.result_count,
                })
                .collect(),
            banner_duplicate: BANNER_DUPLICATE_RECIPES
                .iter()
                .map(|r| BannerDuplicateRecipe {
                    id: r.id.to_owned(),
                    banner: r.banner.build(),
                    result_item: r.result_item.to_owned(),
                    result_count: r.result_count,
                })
                .collect(),
            special: SPECIAL_RECIPES
                .iter()
                .map(|r| SpecialRecipe {
                    id: r.id.to_owned(),
                    kind: match &r.kind {
                        SpecialRecipeKindStatic::RepairItem => SpecialRecipeKind::RepairItem,
                        SpecialRecipeKindStatic::FireworkRocket {
                            shell,
                            fuel,
                            star,
                            result_item,
                            result_count,
                        } => SpecialRecipeKind::FireworkRocket {
                            shell: shell.build(),
                            fuel: fuel.build(),
                            star: star.build(),
                            result_item: (*result_item).to_owned(),
                            result_count: *result_count,
                        },
                        SpecialRecipeKindStatic::FireworkStar {
                            dye,
                            fuel,
                            shapes,
                            trail,
                            twinkle,
                            result_item,
                        } => SpecialRecipeKind::FireworkStar {
                            dye: dye.build(),
                            fuel: fuel.build(),
                            shapes: shapes.iter().map(|s| s.build()).collect(),
                            trail: trail.build(),
                            twinkle: twinkle.build(),
                            result_item: (*result_item).to_owned(),
                        },
                        SpecialRecipeKindStatic::FireworkStarFade {
                            target,
                            dye,
                            result_item,
                        } => SpecialRecipeKind::FireworkStarFade {
                            target: target.build(),
                            dye: dye.build(),
                            result_item: (*result_item).to_owned(),
                        },
                        SpecialRecipeKindStatic::BookCloning {
                            source,
                            material,
                            result_item,
                        } => SpecialRecipeKind::BookCloning {
                            source: source.build(),
                            material: material.build(),
                            result_item: (*result_item).to_owned(),
                        },
                        SpecialRecipeKindStatic::MapExtending {
                            map,
                            material,
                            result_item,
                        } => SpecialRecipeKind::MapExtending {
                            map: map.build(),
                            material: material.build(),
                            result_item: result_item.map(str::to_owned),
                        },
                        SpecialRecipeKindStatic::ShieldDecoration {
                            target,
                            banner,
                            result_item,
                        } => SpecialRecipeKind::ShieldDecoration {
                            target: target.build(),
                            banner: banner.build(),
                            result_item: (*result_item).to_owned(),
                        },
                    },
                })
                .collect(),
        }
    }

    /// Process-wide embedded recipe registry (used by standalone helpers such as enchanting,
    /// brewing, and smithing when no datapack bundle is passed explicitly).
    pub fn global() -> &'static Self {
        static GLOBAL: std::sync::OnceLock<RecipeRegistry> = std::sync::OnceLock::new();
        GLOBAL.get_or_init(Self::embedded)
    }

    /// All loaded stonecutting recipes.
    pub fn stonecutting_recipes(&self) -> &[StonecuttingRecipe] {
        &self.stonecutting
    }

    /// All loaded brewing recipes.
    pub fn brewing_recipes(&self) -> &[BrewingRecipe] {
        &self.brewing
    }

    /// All loaded smithing transform recipes.
    pub fn smithing_transform_recipes(&self) -> &[SmithingTransformRecipe] {
        &self.smithing_transform
    }

    /// All loaded smithing trim recipes.
    pub fn smithing_trim_recipes(&self) -> &[SmithingTrimRecipe] {
        &self.smithing_trim
    }

    /// All loaded transmute recipes.
    pub fn transmute_recipes(&self) -> &[TransmuteRecipe] {
        &self.transmute
    }

    /// All loaded dye recipes.
    pub fn dye_recipes(&self) -> &[DyeRecipe] {
        &self.dye
    }

    /// All loaded imbue recipes.
    pub fn imbue_recipes(&self) -> &[ImbueRecipe] {
        &self.imbue
    }

    /// All loaded decorated pot recipes.
    pub fn decorated_pot_recipes(&self) -> &[DecoratedPotRecipe] {
        &self.decorated_pot
    }

    /// All loaded banner duplicate recipes.
    pub fn banner_duplicate_recipes(&self) -> &[BannerDuplicateRecipe] {
        &self.banner_duplicate
    }

    /// All loaded special crafting recipes (repair, fireworks, book cloning, map, shield).
    pub fn special_recipes(&self) -> &[SpecialRecipe] {
        &self.special
    }

    /// All loaded shaped recipes.
    pub fn shaped_recipes(&self) -> &[ShapedRecipe] {
        &self.shaped
    }

    pub fn shapeless_recipes(&self) -> &[ShapelessRecipe] {
        &self.shapeless
    }

    pub fn smelting_recipes(&self) -> &[SmeltingRecipe] {
        &self.smelting
    }

    /// Loads all shaped, shapeless, and cooking recipes from `<data_dir>/minecraft/recipe/`.
    pub fn load_from_datapack(data_dir: impl AsRef<Path>) -> Self {
        let dir = data_dir.as_ref().join("minecraft/recipe");
        if !dir.is_dir() {
            return Self::empty();
        }

        let mut shaped = Vec::new();
        let mut shapeless = Vec::new();
        let mut smelting = Vec::new();
        let mut stonecutting = Vec::new();
        let mut brewing = Vec::new();
        let mut smithing_transform = Vec::new();
        let mut smithing_trim = Vec::new();
        let mut transmute = Vec::new();
        let mut dye = Vec::new();
        let mut imbue = Vec::new();
        let mut decorated_pot = Vec::new();
        let mut banner_duplicate = Vec::new();
        let mut special = Vec::new();

        let mut paths = Vec::new();
        collect_recipe_json_files(&dir, &mut paths);
        paths.sort();
        for path in paths {
            let Ok(rel) = path.strip_prefix(&dir) else {
                continue;
            };
            let rel = rel
                .with_extension("")
                .components()
                .map(|c| c.as_os_str().to_string_lossy())
                .collect::<Vec<_>>()
                .join("/");
            let id = format!("minecraft:{rel}");
            let Ok(text) = fs::read_to_string(&path) else {
                continue;
            };
            let Ok(json) = serde_json::from_str::<serde_json::Value>(&text) else {
                continue;
            };
            let Some(ty) = json.get("type").and_then(|v| v.as_str()) else {
                continue;
            };

            match ty {
                "minecraft:crafting_shaped" => {
                    if let Some(r) = parse_shaped(&id, &json) {
                        shaped.push(r);
                    }
                }
                "minecraft:crafting_shapeless" => {
                    if let Some(r) = parse_shapeless(&id, &json) {
                        shapeless.push(r);
                    }
                }
                "minecraft:smelting"
                | "minecraft:blasting"
                | "minecraft:smoking"
                | "minecraft:campfire_cooking" => {
                    if let Some(r) = parse_smelting(&id, ty, &json) {
                        smelting.push(r);
                    }
                }
                "minecraft:stonecutting" => {
                    if let Some(r) = parse_stonecutting(&id, &json) {
                        stonecutting.push(r);
                    }
                }
                "minecraft:brewing" => {
                    if let Some(r) = parse_brewing(&id, &json) {
                        brewing.push(r);
                    }
                }
                "minecraft:smithing_transform" => {
                    if let Some(r) = parse_smithing_transform(&id, &json) {
                        smithing_transform.push(r);
                    }
                }
                "minecraft:smithing_trim" => {
                    if let Some(r) = parse_smithing_trim(&id, &json) {
                        smithing_trim.push(r);
                    }
                }
                "minecraft:crafting_transmute" => {
                    if let Some(r) = parse_transmute(&id, &json) {
                        transmute.push(r);
                    }
                }
                "minecraft:crafting_dye" => {
                    if let Some(r) = parse_dye(&id, &json) {
                        dye.push(r);
                    }
                }
                "minecraft:crafting_imbue" => {
                    if let Some(r) = parse_imbue(&id, &json) {
                        imbue.push(r);
                    }
                }
                "minecraft:crafting_decorated_pot" => {
                    if let Some(r) = parse_decorated_pot(&id, &json) {
                        decorated_pot.push(r);
                    }
                }
                "minecraft:crafting_special_bannerduplicate" => {
                    if let Some(r) = parse_banner_duplicate(&id, &json) {
                        banner_duplicate.push(r);
                    }
                }
                "minecraft:crafting_special_repairitem"
                | "minecraft:crafting_special_firework_rocket"
                | "minecraft:crafting_special_firework_star"
                | "minecraft:crafting_special_firework_star_fade"
                | "minecraft:crafting_special_bookcloning"
                | "minecraft:crafting_special_mapextending"
                | "minecraft:crafting_special_shielddecoration" => {
                    if let Some(r) = parse_special(&id, ty, &json) {
                        special.push(r);
                    }
                }
                _ => {}
            }
        }

        shaped.sort_by(|a, b| a.id.cmp(&b.id));
        shapeless.sort_by(|a, b| a.id.cmp(&b.id));
        smelting.sort_by(|a, b| {
            a.id.cmp(&b.id)
                .then_with(|| a.recipe_type.cmp(&b.recipe_type))
        });
        stonecutting.sort_by(|a, b| a.id.cmp(&b.id));
        brewing.sort_by(|a, b| a.id.cmp(&b.id));
        smithing_transform.sort_by(|a, b| a.id.cmp(&b.id));
        smithing_trim.sort_by(|a, b| a.id.cmp(&b.id));
        transmute.sort_by(|a, b| a.id.cmp(&b.id));
        dye.sort_by(|a, b| a.id.cmp(&b.id));
        imbue.sort_by(|a, b| a.id.cmp(&b.id));
        decorated_pot.sort_by(|a, b| a.id.cmp(&b.id));
        banner_duplicate.sort_by(|a, b| a.id.cmp(&b.id));
        special.sort_by(|a, b| a.id.cmp(&b.id));

        Self {
            shaped,
            shapeless,
            smelting,
            stonecutting,
            brewing,
            smithing_transform,
            smithing_trim,
            transmute,
            dye,
            imbue,
            decorated_pot,
            banner_duplicate,
            special,
        }
    }

    pub fn shaped_count(&self) -> usize {
        self.shaped.len()
    }

    pub fn shapeless_count(&self) -> usize {
        self.shapeless.len()
    }

    pub fn smelting_count(&self) -> usize {
        self.smelting.len()
    }

    pub fn total_count(&self) -> usize {
        self.shaped.len()
            + self.shapeless.len()
            + self.smelting.len()
            + self.stonecutting.len()
            + self.brewing.len()
            + self.smithing_transform.len()
            + self.smithing_trim.len()
            + self.transmute.len()
            + self.dye.len()
            + self.imbue.len()
            + self.decorated_pot.len()
            + self.banner_duplicate.len()
            + self.special.len()
    }

    /// Matches a `width x height` crafting grid (row-major `Option<&str>` item IDs) against
    /// all loaded shaped and shapeless recipes, returning the crafted `ItemStack`.
    pub fn match_crafting(
        &self,
        width: usize,
        height: usize,
        grid: &[Option<&str>],
        tags: &TagRegistry,
    ) -> Option<ItemStack> {
        if grid.len() != width * height {
            return None;
        }
        // Compute tight bounding box of non-empty cells for shaped matching
        let mut min_x = width;
        let mut max_x = 0;
        let mut min_y = height;
        let mut max_y = 0;
        let mut items = Vec::new();

        for y in 0..height {
            for x in 0..width {
                if let Some(item) = grid[y * width + x] {
                    min_x = min_x.min(x);
                    max_x = max_x.max(x);
                    min_y = min_y.min(y);
                    max_y = max_y.max(y);
                    items.push(item);
                }
            }
        }
        if items.is_empty() {
            return None;
        }

        let box_w = max_x - min_x + 1;
        let box_h = max_y - min_y + 1;

        for recipe in &self.shaped {
            if recipe.width != box_w || recipe.height != box_h {
                continue;
            }
            if matches_shaped_box(recipe, width, grid, min_x, min_y, false, tags)
                || matches_shaped_box(recipe, width, grid, min_x, min_y, true, tags)
            {
                return ItemStack::from_name(&recipe.result_item, recipe.result_count);
            }
        }

        for recipe in &self.shapeless {
            if recipe.ingredients.len() != items.len() {
                continue;
            }
            if matches_shapeless(&recipe.ingredients, &items, tags) {
                return ItemStack::from_name(&recipe.result_item, recipe.result_count);
            }
        }

        None
    }

    /// Finds the first cooking recipe (`minecraft:smelting` preferred, or matching `recipe_type`)
    /// for `input_item`.
    pub fn match_smelting(
        &self,
        recipe_type: &str,
        input_item: &str,
        tags: &TagRegistry,
    ) -> Option<&SmeltingRecipe> {
        self.smelting
            .iter()
            .find(|r| r.recipe_type == recipe_type && r.ingredient.matches(input_item, tags))
    }

    /// All stonecutting recipes whose ingredient accepts `input`, in deterministic ID order.
    pub fn stonecutting_for<'a>(
        &'a self,
        input: &ItemStack,
        tags: &TagRegistry,
    ) -> Vec<&'a StonecuttingRecipe> {
        let Some(name) = stack_item_name(input) else {
            return Vec::new();
        };
        self.stonecutting
            .iter()
            .filter(|r| r.ingredient.matches(&name, tags))
            .collect()
    }

    /// Resolves the `selected`-th stonecutting recipe for `input` (client ButtonClick index).
    pub fn match_stonecutter(
        &self,
        input: &ItemStack,
        selected: usize,
        tags: &TagRegistry,
    ) -> Option<ItemStack> {
        let recipe = self.stonecutting_for(input, tags).get(selected).copied()?;
        ItemStack::from_name(&recipe.result_item, recipe.result_count)
    }

    /// Matches an active brewing recipe for `bottle` + `reagent` and returns the brewed stack.
    pub fn match_brewing(
        &self,
        bottle: &ItemStack,
        reagent: &ItemStack,
        tags: &TagRegistry,
    ) -> Option<ItemStack> {
        let bottle_name = stack_item_name(bottle)?;
        let reagent_name = stack_item_name(reagent)?;
        let current_potion = potion_of(bottle);
        let recipe = self.brewing.iter().find(|r| {
            r.input_item.matches(&bottle_name, tags)
                && r.input_potion
                    .as_deref()
                    .is_none_or(|p| current_potion == Some(p))
                && r.reagent.matches(&reagent_name, tags)
        })?;
        let mut out = ItemStack::from_name(&recipe.output_item, recipe.output_count)?;
        if let Some(potion) = &recipe.output_potion {
            out.components_mut().potion_id = Some(potion.clone());
        }
        Some(out)
    }

    /// Finds the matching `smithing_transform` recipe and creates its result preserving base
    /// components (enchantments, custom name, damage, etc.).
    pub fn match_smithing_transform(
        &self,
        template: &ItemStack,
        base: &ItemStack,
        addition: &ItemStack,
        tags: &TagRegistry,
    ) -> Option<ItemStack> {
        let (t, b, a) = (
            stack_item_name(template)?,
            stack_item_name(base)?,
            stack_item_name(addition)?,
        );
        let recipe = self.smithing_transform.iter().find(|r| {
            r.template.matches(&t, tags) && r.base.matches(&b, tags) && r.addition.matches(&a, tags)
        })?;
        let mut out = ItemStack::from_name(&recipe.result_item, recipe.result_count)?;
        out.clone_components_from(base);
        Some(out)
    }

    /// Finds the matching `smithing_trim` recipe for the three smithing inputs.
    pub fn match_smithing_trim<'a>(
        &'a self,
        template: &ItemStack,
        base: &ItemStack,
        addition: &ItemStack,
        tags: &TagRegistry,
    ) -> Option<&'a SmithingTrimRecipe> {
        let (t, b, a) = (
            stack_item_name(template)?,
            stack_item_name(base)?,
            stack_item_name(addition)?,
        );
        self.smithing_trim.iter().find(|r| {
            r.template.matches(&t, tags) && r.base.matches(&b, tags) && r.addition.matches(&a, tags)
        })
    }

    /// Component-aware crafting match covering shaped/shapeless recipes plus specialized
    /// transmute, dye, imbue, decorated-pot, and banner-duplicate recipes.
    pub fn match_crafting_stacks(
        &self,
        width: usize,
        height: usize,
        grid: &[ItemStack],
        tags: &TagRegistry,
    ) -> Option<ItemStack> {
        if grid.len() != width * height {
            return None;
        }
        let names: Vec<Option<String>> = grid.iter().map(stack_item_name).collect();
        let refs: Vec<Option<&str>> = names.iter().map(|n| n.as_deref()).collect();
        if let Some(out) = self.match_crafting(width, height, &refs, tags) {
            return Some(out);
        }

        let non_empty: Vec<&ItemStack> = grid.iter().filter(|s| !s.is_empty()).collect();
        if non_empty.is_empty() {
            return None;
        }

        // `minecraft:crafting_imbue`: 3x3 full grid, 8 material around a center source.
        if width == 3 && height == 3 && non_empty.len() == 9 {
            for recipe in &self.imbue {
                let center = &grid[4];
                let center_name = stack_item_name(center)?;
                if !recipe.source.matches(&center_name, tags) {
                    continue;
                }
                let all_material = grid.iter().enumerate().all(|(i, s)| {
                    let Some(name) = stack_item_name(s) else {
                        return false;
                    };
                    i == 4 || recipe.material.matches(&name, tags)
                });
                if all_material
                    && let Some(mut out) =
                        ItemStack::from_name(&recipe.result_item, recipe.result_count)
                {
                    if let Some(potion) = center.components().potion_id.clone() {
                        out.components_mut().potion_id = Some(potion);
                    }
                    return Some(out);
                }
            }
        }

        // `minecraft:crafting_decorated_pot`: 3x3 cross of four pottery ingredients.
        if width == 3 && height == 3 && non_empty.len() == 4 {
            let corners_empty = [0usize, 2, 4, 6, 8].iter().all(|&i| grid[i].is_empty());
            if corners_empty {
                for recipe in &self.decorated_pot {
                    let Some(back) = stack_item_name(&grid[1]) else {
                        continue;
                    };
                    let Some(left) = stack_item_name(&grid[3]) else {
                        continue;
                    };
                    let Some(right) = stack_item_name(&grid[5]) else {
                        continue;
                    };
                    let Some(front) = stack_item_name(&grid[7]) else {
                        continue;
                    };
                    if recipe.back.matches(&back, tags)
                        && recipe.front.matches(&front, tags)
                        && recipe.left.matches(&left, tags)
                        && recipe.right.matches(&right, tags)
                        && let Some(mut out) =
                            ItemStack::from_name(&recipe.result_item, recipe.result_count)
                    {
                        let vanilla = crate::world::VanillaRegistries::global();
                        let pattern = |item: &str| -> Option<String> {
                            let short = item.strip_prefix("minecraft:")?;
                            let stem = short.strip_suffix("_pottery_sherd")?;
                            let key = format!("minecraft:{stem}");
                            vanilla
                                .decorated_pot_pattern(&key)
                                .map(|p| p.asset_id.clone())
                        };
                        let mut custom = out.components().custom_data.clone().unwrap_or_default();
                        let decorations: Vec<crate::nbt::NbtTag> = [back, left, right, front]
                            .into_iter()
                            .map(|item| {
                                crate::nbt::NbtTag::String(
                                    pattern(&item).unwrap_or_else(|| "minecraft:brick".to_owned()),
                                )
                            })
                            .collect();
                        custom.insert("pot_decorations", crate::nbt::NbtTag::List(decorations));
                        out.components_mut().custom_data = Some(custom);
                        return Some(out);
                    }
                }
            }
        }

        // `minecraft:crafting_transmute`: one input + N materials, preserving components.
        for recipe in &self.transmute {
            if non_empty.len() < 2 {
                continue;
            }
            let mut found_input: Option<&ItemStack> = None;
            let mut material_count = 0u8;
            let mut valid = true;
            for stack in &non_empty {
                let Some(name) = stack_item_name(stack) else {
                    valid = false;
                    break;
                };
                if recipe.input.matches(&name, tags) {
                    if found_input.is_some() {
                        valid = false;
                        break;
                    }
                    found_input = Some(stack);
                } else if recipe.material.matches(&name, tags) {
                    material_count = material_count.saturating_add(1);
                } else {
                    valid = false;
                    break;
                }
            }
            let Some(input) = found_input else {
                continue;
            };
            if !valid
                || material_count < recipe.material_count_min
                || material_count > recipe.material_count_max
            {
                continue;
            }
            let input_name = stack_item_name(input)?;
            let result_name = recipe
                .result_item
                .clone()
                .unwrap_or_else(|| input_name.clone());
            let count = if recipe.add_material_count {
                recipe.result_count.saturating_add(material_count)
            } else {
                recipe.result_count
            };
            if let Some(mut out) = ItemStack::from_name(&result_name, count) {
                out.clone_components_from(input);
                return Some(out);
            }
        }

        // `minecraft:crafting_dye`: target item plus one or more dyes.
        for recipe in &self.dye {
            let mut target: Option<&ItemStack> = None;
            let mut dyes: Vec<i32> = Vec::new();
            let mut valid = true;
            for stack in &non_empty {
                let Some(name) = stack_item_name(stack) else {
                    valid = false;
                    break;
                };
                if recipe.target.matches(&name, tags) {
                    if target.is_some() {
                        valid = false;
                        break;
                    }
                    target = Some(stack);
                } else if recipe.dye.matches(&name, tags) {
                    if let Some(rgb) = dye_color_rgb(&name) {
                        dyes.push(rgb);
                    } else {
                        valid = false;
                        break;
                    }
                } else {
                    valid = false;
                    break;
                }
            }
            let (Some(target), true) = (target, valid) else {
                continue;
            };
            if dyes.is_empty() {
                continue;
            }
            let Some(rgb) = mix_dye_colors(target.components().dyed_color, &dyes) else {
                continue;
            };
            if let Some(mut out) = ItemStack::from_name(&recipe.result_item, recipe.result_count) {
                out.clone_components_from(target);
                out.components_mut().dyed_color = Some(rgb);
                return Some(out);
            }
        }

        // `minecraft:crafting_special_bannerduplicate`: two matching banners -> copy.
        if non_empty.len() == 2 && non_empty[0].item_id == non_empty[1].item_id {
            let name = stack_item_name(non_empty[0])?;
            for recipe in &self.banner_duplicate {
                if recipe.banner.matches(&name, tags) {
                    let mut out = ItemStack::from_name(&recipe.result_item, recipe.result_count)?;
                    out.clone_components_from(non_empty[1]);
                    return Some(out);
                }
            }
        }

        // Remaining data-driven special recipes.
        for recipe in &self.special {
            if let Some(out) =
                match_special_recipe(&recipe.kind, width, height, grid, &non_empty, tags)
            {
                return Some(out);
            }
        }

        None
    }
}

fn match_special_recipe(
    kind: &SpecialRecipeKind,
    width: usize,
    height: usize,
    grid: &[ItemStack],
    non_empty: &[&ItemStack],
    tags: &TagRegistry,
) -> Option<ItemStack> {
    let names: Vec<String> = non_empty
        .iter()
        .filter_map(|s| stack_item_name(s))
        .collect();
    match kind {
        SpecialRecipeKind::RepairItem => {
            if non_empty.len() != 2
                || non_empty[0].item_id != non_empty[1].item_id
                || non_empty[0].count != 1
                || non_empty[1].count != 1
            {
                return None;
            }
            let first = non_empty[0];
            let second = non_empty[1];
            let max1 = first.max_damage()?;
            let max2 = second.max_damage()?;
            let dmg1 = first.components().damage?;
            let dmg2 = second.components().damage?;
            if dmg1 <= 0 && dmg2 <= 0 {
                return None;
            }
            let durability = max1.max(max2);
            let remaining1 = max1 - dmg1;
            let remaining2 = max2 - dmg2;
            let remaining = remaining1 + remaining2 + durability * 5 / 100;
            let mut out = ItemStack::new(first.item_id, 1);
            out.components_mut().max_damage = Some(durability);
            out.components_mut().damage = Some((durability - remaining).max(0));
            // Preserve only curse enchantments from both inputs.
            let tables = crate::core::GameplayTables::global();
            let mut merged: Vec<(u16, u8)> = Vec::new();
            for &(eid, lvl) in first
                .components()
                .enchantments
                .iter()
                .chain(second.components().enchantments.iter())
            {
                let is_curse = tables
                    .enchantment_name(u32::from(eid))
                    .is_some_and(|n| tags.has_tag("enchantment", "minecraft:curse", n));
                if !is_curse {
                    continue;
                }
                if let Some(slot) = merged.iter_mut().find(|(id, _)| *id == eid) {
                    slot.1 = slot.1.max(lvl);
                } else {
                    merged.push((eid, lvl));
                }
            }
            merged.sort_by_key(|(id, _)| *id);
            if !merged.is_empty() {
                out.components_mut().enchantments = merged;
            }
            Some(out)
        }
        SpecialRecipeKind::FireworkRocket {
            shell,
            fuel,
            star,
            result_item,
            result_count,
        } => {
            let mut has_shell = false;
            let mut fuel_count = 0u8;
            for name in &names {
                if shell.matches(name, tags) {
                    if has_shell {
                        return None;
                    }
                    has_shell = true;
                } else if fuel.matches(name, tags) {
                    fuel_count = fuel_count.saturating_add(1);
                    if fuel_count > 3 {
                        return None;
                    }
                } else if !star.matches(name, tags) {
                    return None;
                }
            }
            if has_shell && fuel_count >= 1 {
                let mut rocket = ItemStack::from_name(result_item, *result_count)?;
                let mut data = crate::nbt::NbtCompound::new();
                data.insert(
                    "flight_duration",
                    crate::nbt::NbtTag::Byte(fuel_count as i8),
                );
                rocket.components_mut().fireworks = Some(Box::new(data));
                Some(rocket)
            } else {
                None
            }
        }
        SpecialRecipeKind::FireworkStar {
            dye,
            fuel,
            shapes,
            trail,
            twinkle,
            result_item,
        } => {
            let mut has_fuel = false;
            let mut has_dye = false;
            let mut has_shape = false;
            let mut has_trail = false;
            let mut has_twinkle = false;
            for name in &names {
                if twinkle.matches(name, tags) {
                    if has_twinkle {
                        return None;
                    }
                    has_twinkle = true;
                } else if trail.matches(name, tags) {
                    if has_trail {
                        return None;
                    }
                    has_trail = true;
                } else if fuel.matches(name, tags) {
                    if has_fuel {
                        return None;
                    }
                    has_fuel = true;
                } else if dye.matches(name, tags) {
                    has_dye = true;
                } else if shapes.iter().any(|s| s.matches(name, tags)) {
                    if has_shape {
                        return None;
                    }
                    has_shape = true;
                } else {
                    return None;
                }
            }
            if has_fuel && has_dye {
                ItemStack::from_name(result_item, 1)
            } else {
                None
            }
        }
        SpecialRecipeKind::FireworkStarFade {
            target,
            dye,
            result_item,
        } => {
            let mut target_stack: Option<&ItemStack> = None;
            let mut has_dye = false;
            for stack in non_empty {
                let name = stack_item_name(stack)?;
                if dye.matches(&name, tags) {
                    has_dye = true;
                } else if target.matches(&name, tags) {
                    if target_stack.is_some() {
                        return None;
                    }
                    target_stack = Some(stack);
                } else {
                    return None;
                }
            }
            let target_stack = target_stack?;
            if !has_dye {
                return None;
            }
            let mut out = ItemStack::from_name(result_item, 1)?;
            out.clone_components_from(target_stack);
            Some(out)
        }
        SpecialRecipeKind::BookCloning {
            source,
            material,
            result_item,
        } => {
            let mut has_source = false;
            let mut material_count = 0u8;
            for name in &names {
                if source.matches(name, tags) {
                    if has_source {
                        return None;
                    }
                    has_source = true;
                } else if material.matches(name, tags) {
                    material_count = material_count.saturating_add(1);
                } else {
                    return None;
                }
            }
            if has_source && material_count >= 1 {
                ItemStack::from_name(result_item, 2.min(material_count + 1))
            } else {
                None
            }
        }
        SpecialRecipeKind::MapExtending {
            map,
            material,
            result_item,
        } => {
            if width != 3 || height != 3 || non_empty.len() != 9 {
                return None;
            }
            let center = &grid[4];
            let center_name = stack_item_name(center)?;
            if !map.matches(&center_name, tags) {
                return None;
            }
            for (i, stack) in grid.iter().enumerate() {
                if i == 4 {
                    continue;
                }
                let name = stack_item_name(stack)?;
                if !material.matches(&name, tags) {
                    return None;
                }
            }
            let result_name = result_item.clone().unwrap_or(center_name);
            let mut out = ItemStack::from_name(&result_name, 1)?;
            out.clone_components_from(center);
            Some(out)
        }
        SpecialRecipeKind::ShieldDecoration {
            target,
            banner,
            result_item,
        } => {
            let mut target_stack: Option<&ItemStack> = None;
            let mut has_banner = false;
            for stack in non_empty {
                let name = stack_item_name(stack)?;
                if target.matches(&name, tags) {
                    if target_stack.is_some() {
                        return None;
                    }
                    target_stack = Some(stack);
                } else if banner.matches(&name, tags) {
                    if has_banner {
                        return None;
                    }
                    has_banner = true;
                } else {
                    return None;
                }
            }
            let target_stack = target_stack?;
            if !has_banner {
                return None;
            }
            let mut out = ItemStack::from_name(result_item, 1)?;
            out.clone_components_from(target_stack);
            Some(out)
        }
    }
}

fn stack_item_name(stack: &ItemStack) -> Option<String> {
    if stack.is_empty() {
        return None;
    }
    crate::core::GameRegistries::global()
        .items
        .get_key_by_id(stack.item_id)
        .map(ToString::to_string)
}

fn potion_of(stack: &ItemStack) -> Option<&str> {
    let name = stack_item_name(stack)?;
    if matches!(
        name.as_str(),
        "minecraft:potion" | "minecraft:splash_potion" | "minecraft:lingering_potion"
    ) {
        stack
            .components()
            .potion_id
            .as_deref()
            .or(Some("minecraft:water"))
    } else {
        stack.components().potion_id.as_deref()
    }
}

fn dye_color_rgb(item_name: &str) -> Option<i32> {
    let color = item_name.strip_prefix("minecraft:")?.strip_suffix("_dye")?;
    Some(match color {
        "white" => 16383998,
        "orange" => 16351261,
        "magenta" => 13061821,
        "light_blue" => 3847130,
        "yellow" => 16701501,
        "lime" => 8439583,
        "pink" => 15961002,
        "gray" => 4673362,
        "light_gray" => 10329495,
        "cyan" => 1481884,
        "purple" => 8991416,
        "blue" => 3949738,
        "brown" => 8606770,
        "green" => 6192150,
        "red" => 11546150,
        "black" => 1908001,
        _ => return None,
    })
}

fn mix_dye_colors(current: Option<i32>, dyes: &[i32]) -> Option<i32> {
    if dyes.is_empty() {
        return current;
    }
    let mut red_total = 0i64;
    let mut green_total = 0i64;
    let mut blue_total = 0i64;
    let mut intensity_total = 0i64;
    let mut count = 0i64;
    let mut push = |rgb: i32| {
        let r = i64::from((rgb >> 16) & 0xFF);
        let g = i64::from((rgb >> 8) & 0xFF);
        let b = i64::from(rgb & 0xFF);
        intensity_total += r.max(g).max(b);
        red_total += r;
        green_total += g;
        blue_total += b;
        count += 1;
    };
    if let Some(current) = current {
        push(current);
    }
    for &dye in dyes {
        push(dye);
    }
    if count == 0 {
        return None;
    }
    let mut red = red_total / count;
    let mut green = green_total / count;
    let mut blue = blue_total / count;
    let average_intensity = intensity_total as f64 / count as f64;
    let intensity = red.max(green).max(blue) as f64;
    if intensity > 0.0 {
        red = (red as f64 * average_intensity / intensity) as i64;
        green = (green as f64 * average_intensity / intensity) as i64;
        blue = (blue as f64 * average_intensity / intensity) as i64;
    }
    Some(((red as i32) << 16) | ((green as i32) << 8) | blue as i32)
}

fn collect_recipe_json_files(dir: &Path, out: &mut Vec<std::path::PathBuf>) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            collect_recipe_json_files(&path, out);
        } else if path.extension().and_then(|e| e.to_str()) == Some("json") {
            out.push(path);
        }
    }
}

fn parse_stonecutting(id: &str, json: &serde_json::Value) -> Option<StonecuttingRecipe> {
    let ingredient = Ingredient::from_json(json.get("ingredient")?)?;
    let (result_item, result_count) = parse_result(json)?;
    Some(StonecuttingRecipe {
        id: id.to_owned(),
        ingredient,
        result_item,
        result_count,
    })
}

fn parse_brewing(id: &str, json: &serde_json::Value) -> Option<BrewingRecipe> {
    let input = json.get("input")?;
    let input_item = Ingredient::from_json(input.get("item")?)?;
    let input_potion = input
        .get("potion_contents")
        .and_then(|p| p.get("potions"))
        .and_then(|v| v.as_str())
        .map(str::to_owned);
    let reagent = Ingredient::from_json(json.get("reagent")?.get("item")?)?;
    let output = json.get("output")?;
    let output_item = output.get("id")?.as_str()?.to_owned();
    let output_count = output
        .get("count")
        .and_then(|v| v.as_u64())
        .unwrap_or(1)
        .clamp(1, 255) as u8;
    let output_potion = output
        .get("components")
        .and_then(|c| c.get("minecraft:potion_contents"))
        .and_then(|p| p.get("potion"))
        .and_then(|v| v.as_str())
        .map(str::to_owned);
    Some(BrewingRecipe {
        id: id.to_owned(),
        input_item,
        input_potion,
        reagent,
        output_item,
        output_count,
        output_potion,
    })
}

fn parse_smithing_transform(id: &str, json: &serde_json::Value) -> Option<SmithingTransformRecipe> {
    let (result_item, result_count) = parse_result(json)?;
    Some(SmithingTransformRecipe {
        id: id.to_owned(),
        template: Ingredient::from_json(json.get("template")?)?,
        base: Ingredient::from_json(json.get("base")?)?,
        addition: Ingredient::from_json(json.get("addition")?)?,
        result_item,
        result_count,
    })
}

fn parse_smithing_trim(id: &str, json: &serde_json::Value) -> Option<SmithingTrimRecipe> {
    Some(SmithingTrimRecipe {
        id: id.to_owned(),
        template: Ingredient::from_json(json.get("template")?)?,
        base: Ingredient::from_json(json.get("base")?)?,
        addition: Ingredient::from_json(json.get("addition")?)?,
        pattern: json.get("pattern")?.as_str()?.to_owned(),
    })
}

fn parse_transmute(id: &str, json: &serde_json::Value) -> Option<TransmuteRecipe> {
    let result = json.get("result")?;
    let result_item = result.get("id").and_then(|v| v.as_str()).map(str::to_owned);
    let result_count = result
        .get("count")
        .and_then(|v| v.as_u64())
        .unwrap_or(1)
        .clamp(1, 255) as u8;
    let material_count_min = json
        .get("material_count")
        .and_then(|v| v.get("min"))
        .and_then(|v| v.as_u64())
        .unwrap_or(1)
        .clamp(1, 255) as u8;
    let material_count_max = json
        .get("material_count")
        .and_then(|v| v.get("max"))
        .and_then(|v| v.as_u64())
        .unwrap_or(8)
        .clamp(1, 255) as u8;
    Some(TransmuteRecipe {
        id: id.to_owned(),
        input: Ingredient::from_json(json.get("input")?)?,
        material: Ingredient::from_json(json.get("material")?)?,
        result_item,
        result_count,
        material_count_min,
        material_count_max,
        add_material_count: json
            .get("add_material_count_to_result")
            .and_then(|v| v.as_bool())
            .unwrap_or(false),
    })
}

fn parse_dye(id: &str, json: &serde_json::Value) -> Option<DyeRecipe> {
    let (result_item, result_count) = parse_result(json)?;
    Some(DyeRecipe {
        id: id.to_owned(),
        target: Ingredient::from_json(json.get("target")?)?,
        dye: Ingredient::from_json(json.get("dye")?)?,
        result_item,
        result_count,
    })
}

fn parse_imbue(id: &str, json: &serde_json::Value) -> Option<ImbueRecipe> {
    let (result_item, result_count) = parse_result(json)?;
    Some(ImbueRecipe {
        id: id.to_owned(),
        source: Ingredient::from_json(json.get("source")?)?,
        material: Ingredient::from_json(json.get("material")?)?,
        result_item,
        result_count,
    })
}

fn parse_decorated_pot(id: &str, json: &serde_json::Value) -> Option<DecoratedPotRecipe> {
    let (result_item, result_count) = parse_result(json)?;
    Some(DecoratedPotRecipe {
        id: id.to_owned(),
        back: Ingredient::from_json(json.get("back")?)?,
        front: Ingredient::from_json(json.get("front")?)?,
        left: Ingredient::from_json(json.get("left")?)?,
        right: Ingredient::from_json(json.get("right")?)?,
        result_item,
        result_count,
    })
}

fn parse_banner_duplicate(id: &str, json: &serde_json::Value) -> Option<BannerDuplicateRecipe> {
    let (result_item, result_count) = parse_result(json)?;
    Some(BannerDuplicateRecipe {
        id: id.to_owned(),
        banner: Ingredient::from_json(json.get("banner")?)?,
        result_item,
        result_count,
    })
}

fn parse_special(id: &str, ty: &str, json: &serde_json::Value) -> Option<SpecialRecipe> {
    let kind = match ty {
        "minecraft:crafting_special_repairitem" => SpecialRecipeKind::RepairItem,
        "minecraft:crafting_special_firework_rocket" => {
            let (result_item, result_count) = parse_result(json)?;
            SpecialRecipeKind::FireworkRocket {
                shell: Ingredient::from_json(json.get("shell")?)?,
                fuel: Ingredient::from_json(json.get("fuel")?)?,
                star: Ingredient::from_json(json.get("star")?)?,
                result_item,
                result_count,
            }
        }
        "minecraft:crafting_special_firework_star" => {
            let (result_item, _) = parse_result(json)?;
            let shapes = json
                .get("shapes")?
                .as_object()?
                .values()
                .filter_map(Ingredient::from_json)
                .collect::<Vec<_>>();
            SpecialRecipeKind::FireworkStar {
                dye: Ingredient::from_json(json.get("dye")?)?,
                fuel: Ingredient::from_json(json.get("fuel")?)?,
                shapes,
                trail: Ingredient::from_json(json.get("trail")?)?,
                twinkle: Ingredient::from_json(json.get("twinkle")?)?,
                result_item,
            }
        }
        "minecraft:crafting_special_firework_star_fade" => {
            let (result_item, _) = parse_result(json)?;
            SpecialRecipeKind::FireworkStarFade {
                target: Ingredient::from_json(json.get("target")?)?,
                dye: Ingredient::from_json(json.get("dye")?)?,
                result_item,
            }
        }
        "minecraft:crafting_special_bookcloning" => {
            let (result_item, _) = parse_result(json)?;
            SpecialRecipeKind::BookCloning {
                source: Ingredient::from_json(json.get("source")?)?,
                material: Ingredient::from_json(json.get("material")?)?,
                result_item,
            }
        }
        "minecraft:crafting_special_mapextending" => SpecialRecipeKind::MapExtending {
            map: Ingredient::from_json(json.get("map")?)?,
            material: Ingredient::from_json(json.get("material")?)?,
            result_item: json
                .get("result")
                .and_then(|r| r.get("id"))
                .and_then(|v| v.as_str())
                .map(str::to_owned),
        },
        "minecraft:crafting_special_shielddecoration" => {
            let (result_item, _) = parse_result(json)?;
            SpecialRecipeKind::ShieldDecoration {
                target: Ingredient::from_json(json.get("target")?)?,
                banner: Ingredient::from_json(json.get("banner")?)?,
                result_item,
            }
        }
        _ => return None,
    };
    Some(SpecialRecipe {
        id: id.to_owned(),
        kind,
    })
}

fn matches_shaped_box(
    recipe: &ShapedRecipe,
    grid_w: usize,
    grid: &[Option<&str>],
    off_x: usize,
    off_y: usize,
    mirrored: bool,
    tags: &TagRegistry,
) -> bool {
    for ry in 0..recipe.height {
        for rx in 0..recipe.width {
            let pat_x = if mirrored { recipe.width - 1 - rx } else { rx };
            let expected = &recipe.pattern[ry * recipe.width + pat_x];
            let actual = grid[(off_y + ry) * grid_w + (off_x + rx)];
            match (expected, actual) {
                (None, None) => {}
                (Some(ing), Some(item)) if ing.matches(item, tags) => {}
                _ => return false,
            }
        }
    }
    true
}

fn matches_shapeless(ingredients: &[Ingredient], items: &[&str], tags: &TagRegistry) -> bool {
    let mut used = vec![false; items.len()];
    fn backtrack(
        idx: usize,
        ingredients: &[Ingredient],
        items: &[&str],
        used: &mut [bool],
        tags: &TagRegistry,
    ) -> bool {
        if idx == ingredients.len() {
            return true;
        }
        for i in 0..items.len() {
            if !used[i] && ingredients[idx].matches(items[i], tags) {
                used[i] = true;
                if backtrack(idx + 1, ingredients, items, used, tags) {
                    return true;
                }
                used[i] = false;
            }
        }
        false
    }
    backtrack(0, ingredients, items, &mut used, tags)
}

fn parse_result(json: &serde_json::Value) -> Option<(String, u8)> {
    let res = json.get("result")?;
    let id = res.get("id")?.as_str()?.to_owned();
    let count = res
        .get("count")
        .and_then(|v| v.as_u64())
        .unwrap_or(1)
        .clamp(1, 64) as u8;
    Some((id, count))
}

fn parse_shaped(id: &str, json: &serde_json::Value) -> Option<ShapedRecipe> {
    let (result_item, result_count) = parse_result(json)?;
    let pattern_rows: Vec<&str> = json
        .get("pattern")?
        .as_array()?
        .iter()
        .filter_map(|v| v.as_str())
        .collect();
    if pattern_rows.is_empty() {
        return None;
    }
    let height = pattern_rows.len();
    let width = pattern_rows.iter().map(|r| r.chars().count()).max()?;
    if width == 0 {
        return None;
    }

    let key_obj = json.get("key")?.as_object()?;
    let mut key_map: HashMap<char, Ingredient> = HashMap::new();
    for (k, v) in key_obj {
        if let Some(ch) = k.chars().next()
            && let Some(ing) = Ingredient::from_json(v)
        {
            key_map.insert(ch, ing);
        }
    }

    let mut pattern = Vec::with_capacity(width * height);
    for row in &pattern_rows {
        let chars: Vec<char> = row.chars().collect();
        for x in 0..width {
            let ch = chars.get(x).copied().unwrap_or(' ');
            if ch == ' ' {
                pattern.push(None);
            } else {
                pattern.push(Some(key_map.get(&ch)?.clone()));
            }
        }
    }

    Some(ShapedRecipe {
        id: id.to_owned(),
        width,
        height,
        pattern,
        result_item,
        result_count,
    })
}

fn parse_shapeless(id: &str, json: &serde_json::Value) -> Option<ShapelessRecipe> {
    let (result_item, result_count) = parse_result(json)?;
    let ing_arr = json.get("ingredients")?.as_array()?;
    let mut ingredients = Vec::with_capacity(ing_arr.len());
    for v in ing_arr {
        ingredients.push(Ingredient::from_json(v)?);
    }
    if ingredients.is_empty() {
        return None;
    }
    Some(ShapelessRecipe {
        id: id.to_owned(),
        ingredients,
        result_item,
        result_count,
    })
}

fn parse_smelting(id: &str, recipe_type: &str, json: &serde_json::Value) -> Option<SmeltingRecipe> {
    let (result_item, result_count) = parse_result(json)?;
    let ingredient = Ingredient::from_json(json.get("ingredient")?)?;
    let cooking_time = json
        .get("cookingtime")
        .and_then(|v| v.as_u64())
        .unwrap_or(200) as u32;
    let experience = json
        .get("experience")
        .and_then(|v| v.as_f64())
        .unwrap_or(0.0) as f32;
    Some(SmeltingRecipe {
        id: id.to_owned(),
        recipe_type: recipe_type.to_owned(),
        ingredient,
        result_item,
        result_count,
        cooking_time,
        experience,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn loads_and_matches_real_vanilla_recipes_if_present() {
        let data_dir = Path::new("assets/vanilla/26.3/data");
        let tags = TagRegistry::load_from_datapack(data_dir);
        let recipes = RecipeRegistry::load_from_datapack(data_dir);
        assert_eq!(
            recipes,
            RecipeRegistry::embedded(),
            "generated recipes must match datapack"
        );
        assert!(
            recipes.total_count() >= 1000,
            "expected >=1000 vanilla recipes, got {}",
            recipes.total_count()
        );

        // 1. Shapeless: 1 oak_log -> 4 oak_planks
        let planks = recipes
            .match_crafting(2, 2, &[Some("minecraft:oak_log"), None, None, None], &tags)
            .expect("oak_log -> oak_planks");
        assert_eq!(
            planks,
            ItemStack::from_name("minecraft:oak_planks", 4).unwrap()
        );

        // 2. Shaped: 2x2 planks anywhere in a 3x3 grid -> 1 crafting_table
        let grid_3x3 = [
            None,
            Some("minecraft:oak_planks"),
            Some("minecraft:oak_planks"),
            None,
            Some("minecraft:oak_planks"),
            Some("minecraft:oak_planks"),
            None,
            None,
            None,
        ];
        let table = recipes
            .match_crafting(3, 3, &grid_3x3, &tags)
            .expect("2x2 planks -> crafting_table");
        assert_eq!(
            table,
            ItemStack::from_name("minecraft:crafting_table", 1).unwrap()
        );

        // 3. Smelting: raw_iron -> iron_ingot (200 ticks, 0.7 xp)
        let smelt = recipes
            .match_smelting("minecraft:smelting", "minecraft:raw_iron", &tags)
            .expect("smelt raw_iron");
        assert_eq!(smelt.result_item, "minecraft:iron_ingot");
        assert_eq!(smelt.cooking_time, 200);

        assert_eq!(recipes.stonecutting_recipes().len(), 351);
        assert_eq!(recipes.brewing_recipes().len(), 279);
        assert_eq!(recipes.smithing_transform_recipes().len(), 12);
        assert_eq!(recipes.smithing_trim_recipes().len(), 18);
        assert_eq!(recipes.transmute_recipes().len(), 33);
        assert_eq!(recipes.dye_recipes().len(), 6);
        assert_eq!(recipes.imbue_recipes().len(), 1);
        assert_eq!(recipes.decorated_pot_recipes().len(), 1);
        assert_eq!(recipes.banner_duplicate_recipes().len(), 16);
        assert_eq!(recipes.special_recipes().len(), 7);
        assert_eq!(recipes.total_count(), 2042);

        let powder = ItemStack::from_name("minecraft:gunpowder", 1).unwrap();
        let paper = ItemStack::from_name("minecraft:paper", 1).unwrap();
        let rocket = recipes
            .match_crafting_stacks(
                2,
                2,
                &[paper, powder.clone(), powder.clone(), powder],
                &tags,
            )
            .unwrap();
        assert_eq!(
            rocket
                .components()
                .fireworks
                .as_ref()
                .unwrap()
                .get_byte("flight_duration"),
            Some(3)
        );

        // Special recipe: combine two damaged diamond pickaxes.
        let mut pick1 = ItemStack::from_name("minecraft:diamond_pickaxe", 1).unwrap();
        pick1.components_mut().damage = Some(1000);
        let mut pick2 = ItemStack::from_name("minecraft:diamond_pickaxe", 1).unwrap();
        pick2.components_mut().damage = Some(1000);
        let repaired = recipes
            .match_crafting_stacks(
                2,
                2,
                &[pick1, pick2, ItemStack::empty(), ItemStack::empty()],
                &tags,
            )
            .expect("repair two pickaxes");
        assert_eq!(
            crate::core::GameRegistries::global()
                .items
                .get_key_by_id(repaired.item_id)
                .map(ToString::to_string)
                .as_deref(),
            Some("minecraft:diamond_pickaxe")
        );
        assert!(repaired.components().damage.unwrap() < 1000);

        // 4. Brewing: water + nether_wart -> awkward; awkward + gunpowder -> splash awkward
        let mut water = ItemStack::from_name("minecraft:potion", 1).unwrap();
        water.components_mut().potion_id = Some("minecraft:water".to_owned());
        let wart = ItemStack::from_name("minecraft:nether_wart", 1).unwrap();
        let awkward = recipes
            .match_brewing(&water, &wart, &tags)
            .expect("water + nether_wart");
        assert_eq!(
            awkward.components().potion_id.as_deref(),
            Some("minecraft:awkward")
        );
        let gunpowder = ItemStack::from_name("minecraft:gunpowder", 1).unwrap();
        let splash = recipes
            .match_brewing(&awkward, &gunpowder, &tags)
            .expect("awkward + gunpowder");
        assert_eq!(
            stack_item_name(&splash).as_deref(),
            Some("minecraft:splash_potion")
        );
        assert_eq!(
            splash.components().potion_id.as_deref(),
            Some("minecraft:awkward")
        );

        // 5. Stonecutting: stone -> stone slab x2 (first sorted recipe)
        let stone = ItemStack::from_name("minecraft:stone", 1).unwrap();
        let cuts = recipes.stonecutting_for(&stone, &tags);
        assert!(!cuts.is_empty());
        let first = cuts[0];
        let cut_out = recipes.match_stonecutter(&stone, 0, &tags).unwrap();
        assert_eq!(
            stack_item_name(&cut_out).as_deref(),
            Some(first.result_item.as_str())
        );
        assert_eq!(cut_out.count, first.result_count);

        // 6. Smithing transform: diamond pickaxe -> netherite pickaxe preserving enchantments
        let mut pick = ItemStack::from_name("minecraft:diamond_pickaxe", 1).unwrap();
        let efficiency_id = crate::core::GameplayTables::global()
            .enchantment_id("minecraft:efficiency")
            .unwrap() as u16;
        pick.components_mut().enchantments.push((efficiency_id, 4));
        let template =
            ItemStack::from_name("minecraft:netherite_upgrade_smithing_template", 1).unwrap();
        let ingot = ItemStack::from_name("minecraft:netherite_ingot", 1).unwrap();
        let upgraded = recipes
            .match_smithing_transform(&template, &pick, &ingot, &tags)
            .expect("netherite upgrade");
        assert_eq!(
            stack_item_name(&upgraded).as_deref(),
            Some("minecraft:netherite_pickaxe")
        );
        assert_eq!(
            upgraded.components().enchantments,
            pick.components().enchantments
        );

        // 7. Smithing trim: sentry pattern + amethyst material
        let helmet = ItemStack::from_name("minecraft:diamond_helmet", 1).unwrap();
        let trim_template =
            ItemStack::from_name("minecraft:sentry_armor_trim_smithing_template", 1).unwrap();
        let amethyst = ItemStack::from_name("minecraft:amethyst_shard", 1).unwrap();
        let trim = recipes
            .match_smithing_trim(&trim_template, &helmet, &amethyst, &tags)
            .expect("sentry trim");
        assert_eq!(trim.pattern, "minecraft:sentry");

        // 8. Component crafting: shulker transmute, dye, imbue, decorated pot
        let mut shulker = ItemStack::from_name("minecraft:purple_shulker_box", 1).unwrap();
        shulker.components_mut().custom_name = Some("Storage".to_owned());
        let white_dye = ItemStack::from_name("minecraft:white_dye", 1).unwrap();
        let transmuted = recipes
            .match_crafting_stacks(
                2,
                2,
                &[shulker, white_dye, ItemStack::empty(), ItemStack::empty()],
                &tags,
            )
            .expect("shulker transmute");
        assert_eq!(
            stack_item_name(&transmuted).as_deref(),
            Some("minecraft:white_shulker_box")
        );
        assert_eq!(
            transmuted.components().custom_name.as_deref(),
            Some("Storage")
        );

        let leather = ItemStack::from_name("minecraft:leather_chestplate", 1).unwrap();
        let red_dye = ItemStack::from_name("minecraft:red_dye", 1).unwrap();
        let dyed = recipes
            .match_crafting_stacks(
                2,
                2,
                &[leather, red_dye, ItemStack::empty(), ItemStack::empty()],
                &tags,
            )
            .expect("leather dye");
        assert_eq!(dyed.components().dyed_color, Some(11546150));

        let mut lingering = ItemStack::from_name("minecraft:lingering_potion", 1).unwrap();
        lingering.components_mut().potion_id = Some("minecraft:swiftness".to_owned());
        let arrow = ItemStack::from_name("minecraft:arrow", 1).unwrap();
        let mut grid = Vec::new();
        for i in 0..9 {
            grid.push(if i == 4 {
                lingering.clone()
            } else {
                arrow.clone()
            });
        }
        let tipped = recipes
            .match_crafting_stacks(3, 3, &grid, &tags)
            .expect("tipped arrow imbue");
        assert_eq!(
            stack_item_name(&tipped).as_deref(),
            Some("minecraft:tipped_arrow")
        );
        assert_eq!(tipped.count, 8);
        assert_eq!(
            tipped.components().potion_id.as_deref(),
            Some("minecraft:swiftness")
        );

        let sherd = ItemStack::from_name("minecraft:angler_pottery_sherd", 1).unwrap();
        let pot = recipes
            .match_crafting_stacks(
                3,
                3,
                &[
                    ItemStack::empty(),
                    sherd.clone(),
                    ItemStack::empty(),
                    sherd.clone(),
                    ItemStack::empty(),
                    sherd.clone(),
                    ItemStack::empty(),
                    sherd.clone(),
                    ItemStack::empty(),
                ],
                &tags,
            )
            .expect("decorated pot");
        assert_eq!(
            stack_item_name(&pot).as_deref(),
            Some("minecraft:decorated_pot")
        );
    }
}
