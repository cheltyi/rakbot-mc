//! быт: броня, хотбар, дерево технологий крафта, плавка
use crate::inv::{self, View};
use crate::items::*;
use crate::params::p;
use crate::shared::Need;
use azalea::prelude::*;
use parking_lot::Mutex;
use std::collections::HashMap;
use std::sync::OnceLock;
use std::time::{Duration, Instant};

static FAILS: OnceLock<Mutex<HashMap<(String, String), Instant>>> = OnceLock::new();

fn fails() -> &'static Mutex<HashMap<(String, String), Instant>> {
    FAILS.get_or_init(Default::default)
}

fn failed_recently(me: &str, what: &str) -> bool {
    fails()
        .lock()
        .get(&(me.to_string(), what.to_string()))
        .is_some_and(|t| t.elapsed() < Duration::from_secs(60))
}

fn mark_fail(me: &str, what: &str) {
    fails().lock().insert((me.to_string(), what.to_string()), Instant::now());
}

/// (предмет, нужен ли верстак)
type Step = (String, bool);

fn plan(v: &View, table_near: bool, me: &str) -> Option<Step> {
    let planks = v.count(is_planks);
    let sticks = v.count(|n| n == "stick");
    let stone = v.count(is_stone);
    let iron = v.count(|n| n == "iron_ingot");
    let dia = v.count(|n| n == "diamond");
    let wheat = v.count(|n| n == "wheat");
    let raw = v.count(smeltable);
    let furnaces = v.count(|n| n == "furnace");
    let tables = v.count(|n| n == "crafting_table");
    let pick = v.best(pick_tier);
    let sword = v.best(sword_tier);
    let a = |s: usize| v.armor_tier(s);
    let log_name = v.slots.iter().find(|s| (9..=44).contains(&s.0) && is_log(&s.1)).map(|s| s.1.clone());
    // шаг пропускаем, если он недавно не удался
    let ok = |item: String, table: bool| (!failed_recently(me, &item)).then_some((item, table));
    let planks_from_log = || {
        log_name.as_deref().and_then(|l| ok(planks_recipe(l).trim_start_matches("minecraft:").to_string(), false))
    };

    // (предмет, нужен ли, палок, досок)
    let goals: [(&str, bool, i32, i32); 16] = [
        ("wooden_pickaxe", pick == 0, 2, 3),
        ("stone_pickaxe", pick < 2 && stone >= 3, 2, 0),
        ("stone_sword", sword < 2 && pick >= 2 && stone >= 2, 1, 0),
        ("iron_pickaxe", pick < 3 && iron >= 3, 2, 0),
        ("iron_sword", sword < 3 && pick >= 3 && iron >= 2, 1, 0),
        ("iron_chestplate", a(6) < 4 && pick >= 3 && iron >= 8, 0, 0),
        ("iron_leggings", a(7) < 4 && pick >= 3 && iron >= 7, 0, 0),
        ("iron_helmet", a(5) < 4 && pick >= 3 && iron >= 5, 0, 0),
        ("iron_boots", a(8) < 4 && pick >= 3 && iron >= 4, 0, 0),
        ("diamond_pickaxe", pick < 4 && dia >= 3, 2, 0),
        ("diamond_sword", sword < 4 && pick >= 4 && dia >= 2, 1, 0),
        ("diamond_chestplate", a(6) < 5 && pick >= 4 && dia >= 8, 0, 0),
        ("diamond_leggings", a(7) < 5 && pick >= 4 && dia >= 7, 0, 0),
        ("diamond_helmet", a(5) < 5 && pick >= 4 && dia >= 5, 0, 0),
        ("furnace", furnaces == 0 && stone >= 8 && raw > 0, 0, 0),
        ("bread", wheat >= 3, 0, 0),
    ];
    for (item, want, need_sticks, need_planks) in goals {
        if !want || failed_recently(me, item) {
            continue;
        }
        let step = if !table_near && tables == 0 {
            if planks >= 4 { ok("crafting_table".into(), false) } else { planks_from_log() }
        } else if sticks < need_sticks {
            if planks >= 2 { ok("stick".into(), false) } else { planks_from_log() }
        } else if planks < need_planks {
            planks_from_log()
        } else {
            ok(item.to_string(), true)
        };
        if step.is_some() {
            return step;
        }
    }
    None
}

/// одно действие по хозяйству; true, если что-то сделали
pub async fn run(bot: &Client, hungry: bool) -> bool {
    let me = bot.username();
    if inv::drop_junk(bot).await {
        return true;
    }
    if inv::equip_armor(bot).await {
        return true;
    }
    if inv::arrange_hotbar(bot).await {
        return true;
    }
    let v = View::of(bot);
    let table_near = inv::station_near(bot, "crafting_table").is_some();
    if let Some((item, table)) = plan(&v, table_near, &me) {
        if inv::craft(bot, &item, table).await {
            tracing::info!("{me} скрафтил {item}");
        } else {
            tracing::warn!("{me}: не вышло скрафтить {item}, отложу на минуту");
            mark_fail(&me, &item);
        }
        return true;
    }
    let has_furnace = v.count(|n| n == "furnace") > 0 || inv::station_near(bot, "furnace").is_some();
    if has_furnace && v.count(smeltable) > 0 && v.fuel() >= 1.0 && !failed_recently(&me, "smelt") {
        if inv::smelt(bot, hungry).await == 0 {
            mark_fail(&me, "smelt");
        }
        return true;
    }
    false
}

/// сколько единиц нужного уже есть. Доски считаются за четверть бревна, слитки и руда одинаково:
/// крафт досок и плавка не сбивают прогресс задачи
pub fn have(need: Need, v: &View) -> u32 {
    let n = match need {
        Need::Logs => v.count(is_log) + v.count(is_planks) / 4,
        Need::Stone => v.count(is_stone),
        Need::Coal => v.count(|n| n == "coal" || n == "charcoal"),
        Need::Iron => v.count(|n| n == "iron_ingot" || n == "raw_iron"),
        Need::Diamond => v.count(|n| n == "diamond"),
        Need::Food => v.food_points() as i32,
    };
    n.max(0) as u32
}

/// чего не хватает до следующей ступени: инструменты, броня, печь, запас еды
/// вехи развития для метрик арены
pub fn milestones(v: &View) -> Vec<String> {
    let pick = v.best(pick_tier);
    let sword = v.best(sword_tier);
    let mut out = Vec::new();
    let mut add = |c: bool, n: &str| {
        if c {
            out.push(n.to_string());
        }
    };
    add(pick >= 1, "wooden_pickaxe");
    add(pick >= 2, "stone_pickaxe");
    add(v.count(|n| n == "furnace") > 0, "furnace");
    add(v.count(|n| n == "iron_ingot") > 0, "iron_ingot");
    add(pick >= 3, "iron_pickaxe");
    add(sword >= 3, "iron_sword");
    add(v.count(|n| n == "diamond") > 0, "diamond");
    add(pick >= 4, "diamond_pickaxe");
    let iron_armor = (5..=8).filter(|&s| v.armor_tier(s) >= 4).count();
    for k in 1..=iron_armor {
        out.push(format!("iron_armor_{k}"));
    }
    out
}

pub fn wants(v: &View) -> Vec<(Need, u32)> {
    let pick = v.best(pick_tier);
    let sword = v.best(sword_tier);
    let a = |s: usize| v.armor_tier(s);
    let furnace = v.count(|n| n == "furnace") > 0;
    let iron_gear = [(pick < 3, 3), (sword < 3, 2), (a(6) < 4, 8), (a(7) < 4, 7), (a(5) < 4, 5), (a(8) < 4, 4)];
    let iron: u32 = iron_gear.iter().filter(|x| x.0).map(|x| x.1).sum();
    let mut dia = if pick < 4 { 3 } else { 0 } + if sword < 4 { 2 } else { 0 };
    if pick >= 4 {
        dia += [(a(6) < 5, 8), (a(7) < 5, 7), (a(5) < 5, 5)].iter().filter(|x| x.0).map(|x| x.1).sum::<u32>();
    }
    let logs = p("logs_target") as u32;
    let spare = p("stone_spare") as u32;
    let targets = [
        (Need::Logs, if pick == 0 { logs } else { logs.saturating_sub(2).max(1) }),
        (Need::Stone, if pick == 0 { 0 } else { (if pick < 2 { 3 } else { 0 }) + (if sword < 2 { 2 } else { 0 }) + (if furnace { 0 } else { 8 }) + spare }),
        (Need::Coal, if iron > 0 { 8 } else { 2 }),
        (Need::Iron, iron),
        (Need::Diamond, dia),
        (Need::Food, p("food_target") as u32),
    ];
    targets
        .into_iter()
        .map(|(n, t)| (n, t.saturating_sub(have(n, v))))
        .filter(|x| x.1 > 0)
        .collect()
}
