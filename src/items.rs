//! классификация предметов по id (без namespace)
use azalea::registry::Item;

pub fn name(i: Item) -> String {
    let s = i.to_string();
    match s.strip_prefix("minecraft:") {
        Some(x) => x.to_string(),
        None => s,
    }
}

/// сколько голода восстанавливает; 0 = не еда или есть нельзя (гнилое, паук, золотые яблоки бережём)
pub fn food_value(n: &str) -> u32 {
    match n {
        "cooked_beef" | "cooked_porkchop" | "pumpkin_pie" => 8,
        "cooked_mutton" | "cooked_salmon" | "cooked_chicken" | "golden_carrot" | "rabbit_stew"
        | "mushroom_stew" | "beetroot_soup" => 6,
        "bread" | "baked_potato" | "cooked_rabbit" | "cooked_cod" => 5,
        "apple" | "chorus_fruit" => 4,
        "beef" | "porkchop" | "carrot" | "rabbit" => 3,
        "mutton" | "cod" | "salmon" | "melon_slice" | "sweet_berries" | "glow_berries" | "cookie"
        | "beetroot" => 2,
        "potato" | "dried_kelp" => 1,
        // сырая курица травит в 30% случаев: только если больше нечего
        "chicken" => 1,
        _ => 0,
    }
}

/// ценность лута для сводки надсмотрщику; 0 = не показывать
pub fn loot_value(n: &str) -> u32 {
    let gear = ["_sword", "_axe", "_pickaxe", "_helmet", "_chestplate", "_leggings", "_boots"].iter().any(|s| n.ends_with(s));
    if n.contains("netherite") {
        100
    } else if matches!(n, "elytra" | "totem_of_undying" | "enchanted_golden_apple" | "nether_star" | "beacon") {
        90
    } else if n.contains("diamond") || n == "trident" || n.ends_with("shulker_box") {
        50
    } else if matches!(n, "golden_apple" | "ender_pearl" | "emerald" | "emerald_block" | "enchanted_book" | "experience_bottle") {
        30
    } else if n.starts_with("iron_") && gear {
        15
    } else if matches!(n, "bow" | "crossbow" | "shield" | "iron_ingot" | "gold_ingot" | "raw_iron" | "raw_gold" | "arrow") {
        10
    } else {
        0
    }
}

pub fn is_golden_apple(n: &str) -> bool {
    n == "golden_apple" || n == "enchanted_golden_apple"
}

pub fn tier(n: &str) -> u32 {
    if n.starts_with("netherite_") {
        5
    } else if n.starts_with("diamond_") {
        4
    } else if n.starts_with("iron_") {
        3
    } else if n.starts_with("stone_") {
        2
    } else if n.starts_with("golden_") || n.starts_with("wooden_") {
        1
    } else {
        0
    }
}

pub fn pick_tier(n: &str) -> u32 {
    if n.ends_with("_pickaxe") { tier(n) } else { 0 }
}

pub fn sword_tier(n: &str) -> u32 {
    if n.ends_with("_sword") { tier(n) } else { 0 }
}

/// меч лучше топора того же уровня: со спамом по кулдауну у меча выше урон в секунду
pub fn weapon_score(n: &str) -> u32 {
    if n.ends_with("_sword") {
        10 + tier(n) * 2
    } else if n.ends_with("_axe") {
        9 + tier(n) * 2
    } else {
        0
    }
}

/// (слот брони в меню игрока 5..=8, уровень)
pub fn armor(n: &str) -> Option<(usize, u32)> {
    let slot = if n.ends_with("_helmet") {
        5
    } else if n.ends_with("_chestplate") {
        6
    } else if n.ends_with("_leggings") {
        7
    } else if n.ends_with("_boots") {
        8
    } else {
        return None;
    };
    let t = if n.starts_with("netherite_") {
        6
    } else if n.starts_with("diamond_") {
        5
    } else if n.starts_with("iron_") {
        4
    } else if n.starts_with("chainmail_") || n == "turtle_helmet" {
        3
    } else if n.starts_with("golden_") {
        2
    } else if n.starts_with("leather_") {
        1
    } else {
        0
    };
    Some((slot, t))
}

pub fn is_log(n: &str) -> bool {
    n.ends_with("_log") || n.ends_with("_wood") || n.ends_with("_stem") || n.ends_with("_hyphae")
}

pub fn planks_recipe(log: &str) -> String {
    let base = log
        .trim_start_matches("stripped_")
        .trim_end_matches("_log")
        .trim_end_matches("_wood")
        .trim_end_matches("_stem")
        .trim_end_matches("_hyphae");
    format!("minecraft:{base}_planks")
}

pub fn is_planks(n: &str) -> bool {
    n.ends_with("_planks")
}

pub fn is_stone(n: &str) -> bool {
    matches!(n, "cobblestone" | "cobbled_deepslate" | "blackstone")
}

/// сколько предметов переплавит одна штука топлива (брёвна не берём: печь примет их как сырьё)
pub fn fuel_value(n: &str) -> f64 {
    match n {
        "coal" | "charcoal" => 8.0,
        "coal_block" => 80.0,
        "stick" => 0.5,
        n if is_planks(n) => 1.5,
        _ => 0.0,
    }
}

pub fn is_raw_food(n: &str) -> bool {
    matches!(n, "beef" | "porkchop" | "chicken" | "mutton" | "rabbit" | "cod" | "salmon" | "potato")
}

pub fn smeltable(n: &str) -> bool {
    n == "raw_iron" || is_raw_food(n)
}
