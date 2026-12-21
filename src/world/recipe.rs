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
    fn build(&self) -> Ingredient {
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

/// Registry of all vanilla crafting & smelting recipes loaded from `data/minecraft/recipe/`.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct RecipeRegistry {
    shaped: Vec<ShapedRecipe>,
    shapeless: Vec<ShapelessRecipe>,
    smelting: Vec<SmeltingRecipe>,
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
        }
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
        let Ok(entries) = fs::read_dir(&dir) else {
            return Self::empty();
        };

        let mut shaped = Vec::new();
        let mut shapeless = Vec::new();
        let mut smelting = Vec::new();

        for entry in entries.flatten() {
            let path = entry.path();
            if path.extension().and_then(|e| e.to_str()) != Some("json") {
                continue;
            }
            let Some(stem) = path.file_stem().and_then(|s| s.to_str()) else {
                continue;
            };
            let id = format!("minecraft:{stem}");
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
                _ => {}
            }
        }

        shaped.sort_by(|a, b| a.id.cmp(&b.id));
        shapeless.sort_by(|a, b| a.id.cmp(&b.id));
        smelting.sort_by(|a, b| {
            a.id.cmp(&b.id)
                .then_with(|| a.recipe_type.cmp(&b.recipe_type))
        });

        Self {
            shaped,
            shapeless,
            smelting,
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
        self.shaped.len() + self.shapeless.len() + self.smelting.len()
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
    }
}
