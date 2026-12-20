//! настраиваемые константы поведения: значения по умолчанию, границы и арена, которая их учит.
//! рой читает их из --params, арены подбирают новые значения
use std::collections::{BTreeMap, HashMap};
use std::path::Path;
use std::sync::OnceLock;

#[allow(dead_code)]
pub struct Spec {
    pub name: &'static str,
    /// арена, которая учит параметр
    pub group: &'static str,
    pub default: f64,
    pub min: f64,
    pub max: f64,
    pub int: bool,
    pub desc: &'static str,
}

const fn s(name: &'static str, group: &'static str, default: f64, min: f64, max: f64, int: bool, desc: &'static str) -> Spec {
    Spec { name, group, default, min, max, int, desc }
}

pub const SPECS: &[Spec] = &[
    // ночь: бой с мобами
    s("melee_engage", "night", 7.0, 0.0, 14.0, true, "Hostile melee mobs (zombie, spider) closer than this many blocks are attacked first, interrupting work. 0 = never start fights."),
    s("ranged_engage", "night", 14.0, 0.0, 24.0, true, "Skeletons, strays, witches closer than this are charged and attacked. 0 = never charge them."),
    s("creeper_flee", "night", 5.0, 2.0, 10.0, true, "Walk away from a creeper closer than this many blocks."),
    s("flee_hp", "night", 7.0, 2.0, 16.0, true, "Below this health (max 20) retreat from any hostile mob instead of fighting."),
    s("flee_dist", "night", 24.0, 8.0, 48.0, true, "How many blocks to run when retreating."),
    s("night_radius", "night", 0.0, 0.0, 96.0, true, "At night gatherers stay within this many blocks of the team anchor (base) and return to it. 0 = work anywhere at night."),
    s("golden_hp", "night", 8.0, 2.0, 16.0, true, "Eat a golden apple in a fight below this health."),
    // экономика: добыча и задачи
    s("job_scale", "economy", 1.0, 0.25, 3.0, false, "Multiplier for job sizes: how much a bot gathers per order before the coordinator re-plans."),
    s("job_giveup", "economy", 90.0, 20.0, 300.0, true, "Seconds without any progress before a bot abandons its job."),
    s("job_cooldown", "economy", 120.0, 0.0, 600.0, true, "Seconds before an abandoned job type is given to the same bot again."),
    s("logs_area", "economy", 48.0, 24.0, 128.0, true, "Search radius for trees around the team anchor."),
    s("ore_area", "economy", 80.0, 32.0, 160.0, true, "Search radius for stone and ores around the team anchor."),
    s("claim_extra", "economy", 2.0, 0.0, 8.0, true, "Blocks claimed per tree or vein beyond what the job still needs."),
    s("explore_r", "economy", 48.0, 16.0, 128.0, true, "How far to walk out when no known resource is in range."),
    s("collect_timeout", "economy", 30.0, 10.0, 90.0, true, "Seconds to reach and mine one block before it is skipped as unreachable."),
    s("stone_spare", "economy", 8.0, 0.0, 32.0, true, "Spare cobblestone each bot keeps on top of what its next crafts need."),
    s("logs_target", "economy", 8.0, 2.0, 32.0, true, "Logs a bot without a pickaxe wants; with a pickaxe it wants 2 fewer."),
    s("build_block_value", "economy", 12.0, 2.0, 60.0, false, "Pathfinding: cost in ticks of spending one scaffold block (dirt, cobblestone) on a bridge, pillar or step, on top of ~5 ticks to place it. Higher = bots dig and walk around more, lower = they build more."),
    s("tool_wear_scale", "economy", 1.0, 0.0, 3.0, false, "Pathfinding: multiplier on tool wear added to the cost of mining a block (ticks to replace the tool / its durability). 0 = ignore wear."),
    // добыча без xray (esp, none и legit после фейковой руды): штольни на высоте, где этой руды больше всего. своей арены нет
    s("strip_y_diamond", "mining", -58.0, -59.0, 16.0, true, "Without x-ray: tunnel height for diamonds. Diamond ore density grows linearly toward the bottom of the world (1.18+); bedrock starts at -60, caves below -54 are filled with lava."),
    s("strip_y_iron", "mining", 16.0, -24.0, 56.0, true, "Without x-ray: tunnel height for iron (underground iron peaks at y 16)."),
    s("strip_y_coal", "mining", 96.0, 0.0, 192.0, true, "Without x-ray: preferred tunnel height for coal (peaks at y 96); the tunnel always stays at least 8 blocks under the surface."),
    s("strip_spacing", "mining", 4.0, 3.0, 8.0, true, "Without x-ray: distance between parallel tunnels. Each block dug shows 3 new blocks either way; 3 misses nothing in the two middle layers, 4 skips one column but covers a third more ground."),
    s("strip_len", "mining", 32.0, 8.0, 96.0, true, "Without x-ray: length of one straight tunnel before shifting sideways to the next one."),
    // голод: еда
    s("forage_near", "food", 64.0, 16.0, 160.0, true, "When no animal is visible, explore at least this far from the anchor."),
    s("forage_far", "food", 160.0, 32.0, 256.0, true, "When no animal is visible, explore at most this far from the anchor."),
    s("prey_r", "food", 64.0, 16.0, 96.0, true, "Animals within this distance are hunted."),
    s("food_target", "food", 24.0, 8.0, 64.0, true, "Hunger points of food each bot wants to carry."),
    s("food_first", "food", 8.0, 2.0, 24.0, true, "A bot carrying less food than this (hunger points) gets a food job before anything else when hungry."),
    s("food_first_hunger", "food", 14.0, 6.0, 20.0, true, "Hunger bar level (0-20) at or below which a bot counts as hungry for job priority."),
    s("food_job_min", "food", 12.0, 4.0, 40.0, true, "Smallest food job: hunger points to gather before re-planning."),
    s("eat_hunger", "food", 14.0, 6.0, 19.0, true, "Eat when the hunger bar (0-20) is at or below this."),
    s("eat_hp", "food", 14.0, 4.0, 20.0, true, "Also eat when health is below this and the hunger bar is not full: health regenerates only on an almost full bar."),
    // слух: склейка звуков в контакты и уточнение их позиции (общее на команду)
    s("hear_match_k", "hearing", 2.0, 1.0, 4.0, false, "A new sound joins an existing contact if it is within k * (contact uncertainty + measurement error) + hear_match_add blocks."),
    s("hear_match_add", "hearing", 4.0, 0.0, 16.0, true, "Constant slack in blocks for joining a sound to an existing contact."),
    s("hear_merge_secs", "hearing", 15.0, 5.0, 40.0, true, "A contact silent for longer than this many seconds no longer absorbs new sounds."),
    s("hear_blend", "hearing", 0.35, 0.1, 0.8, false, "Without triangulation, how far a contact moves toward each new single-bot estimate (0..1)."),
    s("hear_decay", "hearing", 0.85, 0.5, 0.98, false, "Without triangulation, uncertainty shrinks by this factor per repeated sound."),
    s("hear_tri_window", "hearing", 4.0, 2.0, 12.0, true, "Seconds of bearings from different bots combined into one triangulation."),
    s("hear_tri_max", "hearing", 48.0, 16.0, 96.0, true, "A triangulated point farther than this from the newest estimate is discarded as a bad fix."),
    s("hear_own_ambient", "hearing", 6.0, 2.0, 12.0, true, "Mining, building, footsteps closer than this to one of our or allied bots are ignored as our own noise."),
    s("hear_own", "hearing", 3.0, 1.0, 8.0, true, "Combat sounds closer than this to our bots are ignored as our own."),
    // вода: всплытие и обход воды (по умолчанию как было до арены)
    s("swim_wet_ticks", "water", 30.0, 5.0, 60.0, true, "Ticks (20 per second) with the head underwater before the bot drops its path and swims up."),
    s("air_surface", "water", 0.0, 0.0, 280.0, true, "Also swim up when air (300 = full, 0 = drowning) falls below this. 0 = ignore the air bar."),
    s("surface_rest", "water", 0.0, 0.0, 100.0, true, "After surfacing, stay with the head above water this many ticks to refill air before resuming the path."),
    s("shore_r", "water", 0.0, 0.0, 16.0, true, "When surfacing, swim toward the nearest dry block within this many blocks and climb out. 0 = only swim straight up and continue from there."),
    s("water_giveup", "water", 0.0, 0.0, 8.0, true, "Abandon the current task after this many forced surfacings during it (its path keeps leading underwater). 0 = never."),
    // война: драка ботов друг с другом (для каждого бота на арене остальные трое враги)
    s("pvp_engage_r", "war", 0.0, 0.0, 48.0, true, "On its own initiative a bot attacks enemies (in the war arena: the other bots) closer than this many blocks. 0 = only when the coordinator orders a hunt."),
    s("pvp_attack_hp", "war", 10.0, 1.0, 20.0, true, "A bot starts or continues a duel only with at least this much health (max 20)."),
    s("pvp_flee_hp", "war", 6.0, 0.0, 16.0, true, "Below this health a bot runs from enemies within 16 blocks."),
    s("pvp_retreat_dist", "war", 24.0, 8.0, 64.0, true, "How far to run from an enemy or a danger zone."),
    s("pvp_eat_hp", "war", 8.0, 2.0, 18.0, true, "In a fight, eat ordinary food below this health when no enemy is close (golden apples use golden_hp)."),
    s("pvp_eat_safe", "war", 6.0, 0.0, 16.0, true, "Eat during a fight only if the nearest enemy is at least this far."),
    s("pvp_reach", "war", 3.0, 2.5, 3.5, false, "Hit enemies within this distance from the eyes (server allows about 3)."),
];

static VALUES: OnceLock<HashMap<String, f64>> = OnceLock::new();
/// ник -> правки поверх общих: на арене каждый бот претендента пробует свой вариант
static BOTS: OnceLock<HashMap<String, HashMap<String, f64>>> = OnceLock::new();

tokio::task_local! {
    /// чей обработчик сейчас работает (ставит brain::handle)
    pub static BOT: String;
}

thread_local! {
    static CUR: std::cell::RefCell<Option<String>> = const { std::cell::RefCell::new(None) };
}

/// посчитать что-то параметрами конкретного бота (координатор раздаёт задачи по одному)
pub fn with_bot<R>(name: &str, f: impl FnOnce() -> R) -> R {
    let prev = CUR.with(|c| c.replace(Some(name.to_string())));
    let r = f();
    CUR.with(|c| *c.borrow_mut() = prev);
    r
}

fn bot_override(name: &str) -> Option<f64> {
    let bots = BOTS.get()?;
    let look = |who: &str| bots.get(who).and_then(|m| m.get(name)).copied();
    match BOT.try_with(|b| look(b)) {
        Ok(v) => v,
        Err(_) => CUR.with(|c| c.borrow().as_deref().and_then(look)),
    }
}

pub fn spec(name: &str) -> &'static Spec {
    SPECS.iter().find(|s| s.name == name).unwrap_or_else(|| panic!("неизвестный параметр {name}"))
}

pub fn clamp(name: &str, v: f64) -> f64 {
    let s = spec(name);
    let v = v.clamp(s.min, s.max);
    if s.int {
        v.round()
    } else {
        (v * 100.0).round() / 100.0
    }
}

pub fn defaults() -> BTreeMap<String, f64> {
    SPECS.iter().map(|s| (s.name.to_string(), s.default)).collect()
}

fn known(m: &serde_json::Map<String, serde_json::Value>) -> BTreeMap<String, f64> {
    let mut out = BTreeMap::new();
    for (k, v) in m {
        let Some(v) = v.as_f64() else { continue };
        if SPECS.iter().any(|s| s.name == k) {
            out.insert(k.clone(), clamp(k, v));
        } else {
            tracing::warn!("параметр {k} неизвестен, пропускаю");
        }
    }
    out
}

/// файл: {"имя": число, ..., "bots": {"ник": {"имя": число}}}. общие значения поверх умолчаний
pub fn read(path: &Path) -> anyhow::Result<BTreeMap<String, f64>> {
    let raw: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(path)?)?;
    let mut out = defaults();
    out.extend(known(raw.as_object().ok_or_else(|| anyhow::anyhow!("параметры: ожидался объект"))?));
    Ok(out)
}

pub fn load(path: &Path) -> anyhow::Result<()> {
    let v = read(path)?;
    let _ = VALUES.set(v.into_iter().collect());
    let raw: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(path)?)?;
    if let Some(bots) = raw.get("bots").and_then(|b| b.as_object()) {
        let per: HashMap<String, HashMap<String, f64>> = bots
            .iter()
            .filter_map(|(n, m)| Some((n.clone(), known(m.as_object()?).into_iter().collect())))
            .collect();
        tracing::info!("личные правки у {} ботов", per.len());
        let _ = BOTS.set(per);
    }
    Ok(())
}

pub fn p(name: &str) -> f64 {
    if let Some(v) = bot_override(name) {
        return v;
    }
    match VALUES.get().and_then(|m| m.get(name)) {
        Some(v) => *v,
        None => spec(name).default,
    }
}
