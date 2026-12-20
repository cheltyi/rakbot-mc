//! координатор: собирает общую картину, спрашивает Jev (или правила, если Jev недоступен)
//! и раздаёт роли всем ботам
use crate::coach::{Aggression, Orders};
use crate::params::p;
use crate::hearing::SoundKind;
use crate::jev::{self, Jev};
use crate::shared::*;
use azalea::{BlockPos, Vec3};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

/// на что тратить мирное время
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Focus {
    /// инструменты, оружие, броня: камень, уголь, железо, алмазы
    Gear,
    /// дерево и камень оптом
    Materials,
    Food,
}

static NEXT_JOB: AtomicU64 = AtomicU64::new(1);

struct Enemy {
    name: String,
    pos: Vec3,
    age_s: f64,
    nearest_bot: f64,
    bots_near: usize,
    group: usize,
}

/// акустический контакт без опознанного игрока
struct ContactView {
    kind: SoundKind,
    pos: Vec3,
    sigma: f64,
    age_s: f64,
    hits: u32,
    heard_by: usize,
    nearest_bot: f64,
    bots_near: usize,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Response {
    Investigate,
    Reinforce,
    Avoid,
    Ignore,
}

struct Snap {
    bots: Vec<(String, BotStatus)>,
    enemies: Vec<Enemy>,
    contacts: Vec<ContactView>,
    ores: usize,
    logs: usize,
    deaths_5m: usize,
    avg_health: f64,
    avg_food: f64,
    avg_armor: f64,
    low_food: usize,
    no_pickaxe: usize,
    iron_weapons: usize,
    /// сумма нужд всех ботов
    wants: HashMap<Need, u32>,
}

struct Decision {
    org: Org,
    posture: Posture,
    focus: Focus,
    engage: HashMap<String, Engage>,
    responses: Vec<Response>,
    source: &'static str,
}

fn dist(a: Vec3, b: Vec3) -> f64 {
    a.distance_to(&b)
}

fn avg(bots: &[(String, BotStatus)], f: impl Fn(&BotStatus) -> f64) -> f64 {
    if bots.is_empty() { 0.0 } else { bots.iter().map(|b| f(&b.1)).sum::<f64>() / bots.len() as f64 }
}

fn snapshot(sh: &Shared) -> Snap {
    let now = Instant::now();
    let bots: Vec<(String, BotStatus)> = sh
        .bots
        .read()
        .iter()
        .filter(|(_, b)| b.alive)
        .map(|(n, b)| (n.clone(), b.clone()))
        .collect();
    let nearest = |p: Vec3| bots.iter().map(|b| dist(b.1.pos, p)).fold(f64::INFINITY, f64::min);
    let near = |p: Vec3, r: f64| bots.iter().filter(|b| dist(b.1.pos, p) < r).count();
    let (enemies, ores, logs, deaths_5m) = {
        let w = sh.world.read();
        let recent: Vec<(&String, &Sighting)> = w
            .players
            .iter()
            .filter(|(n, s)| !sh.is_ours(n) && !s.invulnerable && now.duration_since(s.at) < Duration::from_secs(30))
            .collect();
        let enemies: Vec<Enemy> = recent
            .iter()
            .map(|(n, s)| Enemy {
                name: (*n).clone(),
                pos: s.pos,
                age_s: now.duration_since(s.at).as_secs_f64(),
                nearest_bot: nearest(s.pos),
                bots_near: near(s.pos, 24.0),
                group: recent.iter().filter(|o| dist(o.1.pos, s.pos) < 16.0).count(),
            })
            .collect();
        let ores = w.resources.values().filter(|r| r.kind == ResKind::Ore).count();
        let deaths = w.deaths.iter().filter(|d| now.duration_since(d.1) < Duration::from_secs(300)).count();
        (enemies, ores, w.resources.len() - ores, deaths)
    };
    let mut contacts: Vec<ContactView> = sh
        .ears
        .lock()
        .active()
        .filter(|c| c.identified.is_none() || c.kind == SoundKind::Danger)
        .map(|c| ContactView {
            kind: c.kind,
            pos: c.pos,
            sigma: c.sigma,
            age_s: now.duration_since(c.last).as_secs_f64(),
            hits: c.hits,
            heard_by: c.bots.len(),
            nearest_bot: nearest(c.pos),
            bots_near: near(c.pos, 24.0),
        })
        .collect();
    contacts.sort_by(|a, b| b.kind.priority().cmp(&a.kind.priority()).then(a.nearest_bot.total_cmp(&b.nearest_bot)));
    // один источник, услышанный с разными ошибками, часто даёт несколько контактов: склеиваем близкие
    let same = |a: SoundKind, b: SoundKind| a.ambient() == b.ambient() && (a == SoundKind::Danger) == (b == SoundKind::Danger);
    let mut merged: Vec<ContactView> = Vec::new();
    for c in contacts {
        if !merged.iter().any(|m| same(m.kind, c.kind) && dist(m.pos, c.pos) < (m.sigma + c.sigma).max(16.0)) {
            merged.push(c);
        }
    }
    let mut contacts = merged;
    contacts.truncate(8);
    Snap {
        avg_health: avg(&bots, |b| b.health as f64),
        avg_food: avg(&bots, |b| b.food as f64),
        avg_armor: avg(&bots, |b| b.armor as f64),
        low_food: bots.iter().filter(|b| b.1.food_points < 8 && b.1.food < 16).count(),
        no_pickaxe: bots.iter().filter(|b| b.1.pick == 0).count(),
        iron_weapons: bots.iter().filter(|b| b.1.weapon >= 16).count(),
        wants: bots.iter().flat_map(|b| b.1.wants.iter()).fold(HashMap::new(), |mut m, (n, k)| {
            *m.entry(*n).or_default() += *k;
            m
        }),
        enemies,
        contacts,
        ores,
        logs,
        deaths_5m,
        bots,
    }
}

/// реакция на звук по правилам. Опасность (взрывы) обходим всегда, это не обсуждается
fn contact_rule(c: &ContactView, posture: Posture, n_bots: usize) -> Response {
    match c.kind {
        SoundKind::Danger => Response::Avoid,
        SoundKind::Combat | SoundKind::Ranged => {
            if c.nearest_bot >= 32.0 {
                Response::Ignore
            } else if posture != Posture::Evade && (c.bots_near >= 1 || n_bots >= 3) {
                Response::Reinforce
            } else {
                Response::Avoid
            }
        }
        _ => {
            if posture == Posture::Evade {
                if c.nearest_bot < 32.0 { Response::Avoid } else { Response::Ignore }
            } else if c.nearest_bot < 80.0 {
                Response::Investigate
            } else {
                Response::Ignore
            }
        }
    }
}

/// запасной вариант без Jev: Ланчестер и здравый смысл
fn rules(s: &Snap, o: &Orders) -> Decision {
    let n = s.bots.len();
    let org = if n < 4 { Org::Solo } else if n < 12 { Org::Squads } else { Org::Base };
    let mut engage = HashMap::new();
    let mut any_attack = false;
    for e in &s.enemies {
        // сила отряда ~ квадрат численности: нападаем при перевесе вдвое по силе
        let ours = e.bots_near.max(1) as f64;
        let theirs = e.group as f64;
        let d = if ours * ours >= o.aggression.ratio() * theirs * theirs && s.avg_health > 10.0 {
            any_attack = true;
            Engage::Attack
        } else if e.nearest_bot < 32.0 {
            Engage::Avoid
        } else {
            Engage::Ignore
        };
        engage.insert(e.name.clone(), d);
    }
    let combat_heard = s.contacts.iter().any(|c| matches!(c.kind, SoundKind::Combat | SoundKind::Ranged) && c.nearest_bot < 32.0);
    let posture = if any_attack {
        Posture::Hunt
    } else if s.deaths_5m >= 2 || combat_heard || s.enemies.iter().any(|e| e.nearest_bot < 32.0) {
        Posture::Defend
    } else {
        Posture::Economy
    };
    let responses = s.contacts.iter().map(|c| contact_rule(c, posture, n)).collect();
    let focus = if s.low_food * 2 >= n.max(1) {
        Focus::Food
    } else if posture != Posture::Economy || s.avg_armor < 8.0 {
        Focus::Gear
    } else {
        Focus::Materials
    };
    Decision { org, posture, focus, engage, responses, source: "rules" }
}

async fn ask_jev(j: &Jev, s: &Snap, sh: &Shared, prev: &Directives, o: &Orders, d: &mut Decision) -> anyhow::Result<()> {
    let enemies: Vec<Value> = s
        .enemies
        .iter()
        .take(16)
        .map(|e| {
            json!({
                "name": e.name,
                "distance_to_nearest_bot": e.nearest_bot.round(),
                "our_bots_within_24_blocks": e.bots_near,
                "enemy_group_size": e.group,
                "seconds_since_seen": e.age_s.round(),
            })
        })
        .collect();
    let contact_json = |c: &ContactView| {
        json!({
            "sound": c.kind,
            "distance_to_nearest_bot": c.nearest_bot.round(),
            "our_bots_within_24_blocks": c.bots_near,
            "position_uncertainty_blocks": c.sigma.round(),
            "heard_by_bots": c.heard_by,
            "times_heard": c.hits,
            "seconds_ago": c.age_s.round(),
        })
    };
    let state = json!({
        "game": "Minecraft 1.21.1 survival multiplayer. We control a coordinated team of bots that share all information instantly.",
        "cheat_level": sh.level,
        "our_bots_alive": s.bots.len(),
        "avg_bot_health_of_20": (s.avg_health * 10.0).round() / 10.0,
        "avg_bot_food_of_20": (s.avg_food * 10.0).round() / 10.0,
        "bots_low_on_food_supplies": s.low_food,
        "avg_armor_level_of_24": (s.avg_armor * 10.0).round() / 10.0,
        "bots_without_pickaxe": s.no_pickaxe,
        "bots_with_iron_or_better_weapon": s.iron_weapons,
        "known_ores": s.ores,
        "known_trees": s.logs,
        "team_needs_until_next_gear_tier": s.wants,
        "xray_available": sh.xray_allowed(),
        "bot_deaths_last_5_min": s.deaths_5m,
        "enemies": enemies,
        "unidentified_sounds": s.contacts.iter().map(contact_json).collect::<Vec<_>>(),
        "previous": { "organization": prev.org, "posture": prev.posture },
    });
    let mut state = state;
    if o.until > 0.0 {
        state["commander_orders"] = json!({
            "note": "Orders from our commander, who watches the whole operation over minutes. Follow their intent.",
            "aggression": o.aggression,
            "intent": o.intent,
            "priority_targets": o.targets,
            "players_to_avoid": o.avoid,
        });
    }
    let doctrine = match o.aggression {
        Aggression::Cautious => "Preserve our bots: attack only with overwhelming local superiority (at least three times their strength). A group's strength grows with the square of its size.",
        Aggression::Normal => "Fight only with clear local superiority: a group's strength grows with the square of its size. Never take fair fights.",
        Aggression::Aggressive => "Our goal is to beat every player on the server and take their loot. Attack whenever our local strength at least matches theirs (strength grows with the square of group size, better gear counts too). Avoid only clearly losing fights.",
    };
    let mut q = serde_json::Map::new();
    q.insert("organization".into(), json!({
        "type": "choice",
        "instructions": "How should our bots organize right now?",
        "criteria": {
            "base": "One shared base; everyone works and fights near it. Good with many bots and few threats.",
            "squads": "Groups of about 4 bots move and work together without a fixed base.",
            "solo": "Bots spread out and act independently. Good with very few bots."
        }
    }));
    q.insert("posture".into(), json!({
        "type": "choice",
        "instructions": "What should the team focus on now?",
        "criteria": {
            "economy": "Gather resources, no immediate threat.",
            "defend": "Threats nearby, fighting heard or recent losses: stay together, guard.",
            "hunt": "We have clear local numeric superiority: hunt enemies.",
            "evade": "We are outmatched: avoid enemies and hide."
        }
    }));
    q.insert("economy_focus".into(), json!({
        "type": "choice",
        "instructions": "What should bots gather when not fighting? Every bot gathers for itself, items are not shared.",
        "criteria": {
            "gear": "Tools, weapons and armor first: stone, coal, iron, diamonds.",
            "materials": "Bulk wood and stone for building and spare tools.",
            "food": "Hunt animals: food supplies are low."
        }
    }));
    let names: Vec<&String> = s.enemies.iter().take(16).map(|e| &e.name).collect();
    for (i, e) in s.enemies.iter().take(16).enumerate() {
        q.insert(format!("engage_{i}"), json!({
            "type": "choice",
            "instructions": {
                "question": "How should our bots treat this enemy player?",
                "enemy": e.name,
                "doctrine": doctrine
            },
            "criteria": {
                "attack": "Send nearby bots to focus this player down.",
                "avoid": "Keep bots away from this player.",
                "ignore": "Not relevant right now."
            }
        }));
    }
    for (i, c) in s.contacts.iter().enumerate() {
        if c.kind == SoundKind::Danger {
            continue;
        }
        q.insert(format!("sound_{i}"), json!({
            "type": "choice",
            "instructions": {
                "question": "Our bots heard a sound with no visible source. How should the team respond?",
                "sound": contact_json(c),
                "doctrine": "Combat sounds near our bots usually mean an ally is under attack. Mining, building, chests or footsteps with nobody visible mean a hidden player or base. Do not send lone bots into likely ambushes."
            },
            "criteria": {
                "investigate": "Send one or two bots to look.",
                "reinforce": "Send a group there to fight.",
                "avoid": "Keep bots away from that area.",
                "ignore": "Not worth reacting."
            }
        }));
    }
    let a = j.decide(&state, &Value::Object(q)).await?;
    if let Some(c) = jev::choice(&a, "organization") {
        d.org = match c { "base" => Org::Base, "squads" => Org::Squads, _ => Org::Solo };
    }
    if let Some(c) = jev::choice(&a, "posture") {
        d.posture = match c { "defend" => Posture::Defend, "hunt" => Posture::Hunt, "evade" => Posture::Evade, _ => Posture::Economy };
    }
    if let Some(c) = jev::choice(&a, "economy_focus") {
        d.focus = match c { "food" => Focus::Food, "materials" => Focus::Materials, _ => Focus::Gear };
    }
    for (i, n) in names.iter().enumerate() {
        if let Some(c) = jev::choice(&a, &format!("engage_{i}")) {
            let e = match c { "attack" => Engage::Attack, "avoid" => Engage::Avoid, _ => Engage::Ignore };
            d.engage.insert((*n).clone(), e);
        }
    }
    for (i, r) in d.responses.iter_mut().enumerate() {
        if let Some(c) = jev::choice(&a, &format!("sound_{i}")) {
            *r = match c { "investigate" => Response::Investigate, "reinforce" => Response::Reinforce, "avoid" => Response::Avoid, _ => Response::Ignore };
        }
    }
    d.source = "jev";
    Ok(())
}

/// приказы надсмотрщика поверх решения Jev: явный режим, если задан, и списки целей
fn apply_orders(d: &mut Decision, s: &Snap, o: &Orders) {
    match o.posture.as_deref() {
        Some("economy") => d.posture = Posture::Economy,
        Some("defend") => d.posture = Posture::Defend,
        Some("hunt") => d.posture = Posture::Hunt,
        Some("evade") => d.posture = Posture::Evade,
        _ => {}
    }
    match o.focus.as_deref() {
        Some("gear") => d.focus = Focus::Gear,
        Some("materials") => d.focus = Focus::Materials,
        Some("food") => d.focus = Focus::Food,
        _ => {}
    }
    let has = |l: &[String], n: &str| l.iter().any(|x| x.eq_ignore_ascii_case(n));
    for e in &s.enemies {
        if has(&o.avoid, &e.name) {
            d.engage.insert(e.name.clone(), Engage::Avoid);
        } else if has(&o.targets, &e.name) {
            // на цель сбегаются все свободные, но не больше, чем assign пошлёт
            let ours = s.bots.len().min(2 * e.group.max(1) + 1) as f64;
            let theirs = e.group.max(1) as f64;
            if ours * ours >= o.aggression.ratio() * theirs * theirs && s.avg_health > 10.0 {
                d.engage.insert(e.name.clone(), Engage::Attack);
            }
        }
    }
}

fn to_bp(p: Vec3) -> BlockPos {
    BlockPos::new(p.x.floor() as i32, p.y.floor() as i32, p.z.floor() as i32)
}

/// забрать k ближайших к точке свободных ботов
fn take_nearest(free: &mut Vec<&(String, BotStatus)>, at: Vec3, k: usize, max_dist: f64) -> Vec<String> {
    free.sort_by(|a, b| dist(a.1.pos, at).total_cmp(&dist(b.1.pos, at)));
    let k = k.min(free.iter().filter(|b| dist(b.1.pos, at) <= max_dist).count());
    free.drain(..k).map(|b| b.0.clone()).collect()
}

fn new_job(need: Need, amount: u32) -> Job {
    Job { id: NEXT_JOB.fetch_add(1, Ordering::Relaxed), need, amount }
}

/// задача с объёмом под нужды конкретного бота: предметы между ботами не передаются,
/// так что каждый добывает себе. Порядок задаёт фокус, объём не меньше одной «партии»
fn pick_job(b: &BotStatus, focus: Focus, org: Org, skip: impl Fn(Need) -> bool) -> Job {
    let want = |n: Need| if skip(n) { 0 } else { b.wants.iter().find(|w| w.0 == n).map_or(0, |w| w.1) };
    let mut order = Vec::new();
    // еда вперёд, только когда реально голодно и есть нечего (или так решил координатор)
    if (b.food_points as f64) < p("food_first") && (b.food as f64 <= p("food_first_hunger") || focus == Focus::Food) {
        order.push(Need::Food);
    }
    if b.pick == 0 {
        order.push(Need::Logs);
    }
    match focus {
        Focus::Materials => order.extend([Need::Logs, Need::Stone, Need::Coal, Need::Iron, Need::Diamond]),
        _ => order.extend([Need::Stone, Need::Coal, Need::Iron, Need::Diamond, Need::Logs]),
    }
    order.push(Need::Food);
    let bulk = if focus == Focus::Materials { 2 } else { 1 };
    for n in order {
        let w = want(n);
        if w == 0 || b.pick < n.pick_needed() {
            continue;
        }
        let (min, cap) = match n {
            Need::Logs => (8, 32),
            Need::Stone => (16, 64),
            Need::Coal => (8, 24),
            Need::Iron => (6, 29),
            Need::Diamond => (3, 24),
            Need::Food => (p("food_job_min") as u32, 40),
        };
        let (min, cap) = if n == Need::Food {
            (min, cap.max(min))
        } else {
            let k = p("job_scale");
            let min = ((min as f64) * k).round().max(1.0) as u32;
            (min, (((cap as f64) * k).round() as u32).max(min))
        };
        let mut amount = w.clamp(min, cap);
        if matches!(n, Need::Logs | Need::Stone) {
            amount = (amount * bulk).min(64);
        }
        return new_job(n, amount);
    }
    // всё есть: запас дерева на постройки
    new_job(Need::Logs, if org == Org::Base { 32 } else { 16 })
}

/// (бот, что) -> до какого момента не давать: недавно бросил такую задачу, нечего добывать
type Cooldowns = HashMap<(String, Need), Instant>;

fn assign(mut d: Decision, s: &Snap, prev: &Directives, jobs: &mut HashMap<String, Job>, cool: &mut Cooldowns) -> Directives {
    let mut roles = HashMap::new();
    let mut free: Vec<&(String, BotStatus)> = s.bots.iter().collect();
    let mut avoid = Vec::new();
    if d.posture != Posture::Evade {
        for e in s.enemies.iter().filter(|e| d.engage.get(&e.name) == Some(&Engage::Attack)) {
            // фокус: на каждую цель минимум трое, плюс по двое на каждого в её группе
            for n in take_nearest(&mut free, e.pos, 2 * e.group.max(1) + 1, f64::INFINITY) {
                roles.insert(n, Role::Hunt(e.name.clone()));
            }
        }
    }
    let mut scouts_left = if d.posture == Posture::Hunt { (s.bots.len() / 2).max(1) } else { (s.bots.len() / 4).max(1) };
    for (c, r) in s.contacts.iter().zip(&d.responses) {
        match r {
            Response::Avoid => avoid.push((c.pos, if c.kind == SoundKind::Danger { 12.0 } else { 24.0 })),
            Response::Reinforce if d.posture != Posture::Evade => {
                let k = 3 + (c.hits as usize / 6).min(2);
                for n in take_nearest(&mut free, c.pos, k, 96.0) {
                    roles.insert(n, Role::Reinforce(to_bp(c.pos)));
                }
                // всех, кого видно у места боя, бьём
                for e in s.enemies.iter().filter(|e| dist(e.pos, c.pos) < 12.0) {
                    d.engage.insert(e.name.clone(), Engage::Attack);
                }
            }
            Response::Investigate if scouts_left > 0 => {
                let k = (if d.posture == Posture::Hunt { 2 } else { 1 }).min(scouts_left);
                let picked = take_nearest(&mut free, c.pos, k, 96.0);
                scouts_left -= picked.len();
                for n in picked {
                    roles.insert(n, Role::Investigate(to_bp(c.pos)));
                }
            }
            _ => {}
        }
    }
    // голодных в разведку и охрану не брать: им нужна еда, а не прогулка
    free.sort_by_key(|b| (b.1.food_points == 0 && b.1.food <= 12, b.1.idx));
    let n = free.len();
    let scouts = if n >= 3 { (n / 10).max(1) } else { 0 };
    let guard_share = match (d.posture, d.org) {
        (Posture::Defend, _) => 0.5,
        (_, Org::Base) if n >= 6 => 0.15,
        _ => 0.0,
    };
    let guards = ((n - scouts) as f64 * guard_share).round() as usize;
    for (i, b) in free.iter().enumerate() {
        let st = &b.1;
        let role = if i < scouts {
            Role::Scout
        } else if i < scouts + guards {
            Role::Guard
        } else {
            // задача держится, пока бот её не выполнит; голод без еды перебивает любую
            let starving = st.food_points == 0 && st.food <= 12;
            if let Some(j) = jobs.get(&b.0) {
                // брошена без результата: такую задачу этому боту пару минут не даём
                if st.job_done == Some(j.id) && st.job_progress < j.amount {
                    let cd = crate::params::with_bot(&b.0, || p("job_cooldown"));
                    cool.insert((b.0.clone(), j.need), Instant::now() + Duration::from_secs_f64(cd));
                }
            }
            let now = Instant::now();
            cool.retain(|_, until| *until > now);
            let skip = |n: Need| cool.contains_key(&(b.0.clone(), n));
            let keep = jobs
                .get(&b.0)
                .filter(|j| st.job_done != Some(j.id) && st.pick >= j.need.pick_needed())
                // голодному нужна еда, но если еда брошена и на кулдауне, менять задачу каждые 5 с хуже, чем доделать текущую
                .filter(|j| !starving || j.need == Need::Food || skip(Need::Food))
                .cloned();
            if keep.is_none() {
                if let Some(j) = jobs.get(&b.0) {
                    tracing::debug!(
                        "{}: замена задачи #{} {:?}: done={:?} progress={} pick={} starving={starving}",
                        b.0, j.id, j.need, st.job_done, st.job_progress, st.pick
                    );
                }
            }
            let job = keep.unwrap_or_else(|| crate::params::with_bot(&b.0, || pick_job(st, if starving { Focus::Food } else { d.focus }, d.org, skip)));
            jobs.insert(b.0.clone(), job.clone());
            Role::Gather(job)
        };
        roles.insert(b.0.clone(), role);
    }
    let centroid = (!s.bots.is_empty()).then(|| {
        let k = s.bots.len() as f64;
        s.bots.iter().fold(Vec3::new(0.0, 0.0, 0.0), |acc, b| Vec3::new(acc.x + b.1.pos.x / k, acc.y + b.1.pos.y / k, acc.z + b.1.pos.z / k))
    });
    // базу не двигаем, пока команда рядом; после телепорта всей команды она там, где команда
    let base = match (d.org, prev.base, centroid) {
        (_, Some(b), Some(c)) if dist(b, c) < 1000.0 => Some(b),
        (_, Some(b), None) => Some(b),
        (Org::Base, _, Some(c)) => Some(c),
        _ => None,
    };
    Directives { org: d.org, posture: d.posture, engage: d.engage, roles, base, avoid, source: d.source }
}

pub async fn run(jev: Option<Jev>, every: Duration) {
    let sh = shared().clone();
    let mut iv = tokio::time::interval(every);
    // Jev может отвечать дольше интервала: не догонять пропущенные тики пачкой
    iv.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    let mut jev_fail = 0u32;
    let mut jobs: HashMap<String, Job> = HashMap::new();
    let mut cool = Cooldowns::new();
    loop {
        iv.tick().await;
        // паника в системе azalea роняет весь ECS: боты замирают, сервер рвёт соединения, а координатор и Jev
        // дальше командуют трупами. лучше упасть: снаружи перезапустят
        let last = crate::shared::LAST_TICK.load(Ordering::Relaxed);
        if last > 0 && crate::metrics::unix() as u64 > last + 60 {
            tracing::error!("ни одного тика {} с: ECS azalea умер, выхожу", crate::metrics::unix() as u64 - last);
            std::process::exit(3);
        }
        let s = snapshot(&sh);
        if s.bots.is_empty() {
            continue;
        }
        // все против всех: ни Ланчестера, ни Jev. когда бить и когда отходить, решают pvp-параметры самого бота
        if crate::shared::FFA.get().is_some() {
            let roles = s.bots.iter().map(|(n, _)| (n.clone(), Role::Scout)).collect();
            *sh.dir.write() = Directives { org: Org::Solo, posture: Posture::Economy, roles, source: "ffa", ..Default::default() };
            continue;
        }
        let prev = sh.dir.read().clone();
        let o = crate::coach::orders();
        let mut d = rules(&s, &o);
        if let Some(j) = &jev {
            match ask_jev(j, &s, &sh, &prev, &o, &mut d).await {
                Ok(()) => jev_fail = 0,
                Err(e) => {
                    jev_fail += 1;
                    if jev_fail <= 3 || jev_fail % 20 == 0 {
                        tracing::warn!("jev недоступен, работаю по правилам: {e}");
                    }
                }
            }
        }
        apply_orders(&mut d, &s, &o);
        crate::metrics::contacts(
            s.contacts
                .iter()
                .map(|c| json!({ "kind": c.kind, "x": c.pos.x.round(), "y": c.pos.y.round(), "z": c.pos.z.round(), "sigma": c.sigma.round(), "hits": c.hits }))
                .collect(),
        );
        let sounds: Vec<String> = s.contacts.iter().zip(&d.responses).map(|(c, r)| format!("{:?}->{:?}", c.kind, r)).collect();
        let focus = d.focus;
        let dir = assign(d, &s, &prev, &mut jobs, &mut cool);
        let mut counts: HashMap<String, usize> = HashMap::new();
        for r in dir.roles.values() {
            let k = match r {
                Role::Gather(j) => format!("{:?}", j.need),
                r => format!("{r:?}").split('(').next().unwrap_or("").to_string(),
            };
            *counts.entry(k.to_lowercase()).or_default() += 1;
        }
        let (hits, misses) = { let n = sh.nav.lock(); (n.hits, n.misses) };
        let mut progress: Vec<String> = s
            .bots
            .iter()
            .filter_map(|(n, b)| match dir.roles.get(n) {
                Some(Role::Gather(j)) => Some(format!("{n}:{:?} {}/{}", j.need, b.job_progress.min(j.amount), j.amount).to_lowercase()),
                _ => None,
            })
            .collect();
        progress.sort();
        tracing::info!(
            "[{}] org={:?} posture={:?} focus={focus:?} bots={} enemies={} sounds={:?} ores={} xray={} food<10:{} armor={:.1} nav {}/{} base={} roles={:?} jobs={:?}",
            dir.source, dir.org, dir.posture, s.bots.len(), s.enemies.len(), sounds, s.ores,
            if sh.xray_allowed() { "on" } else { "off" }, s.low_food, s.avg_armor, hits, hits + misses,
            dir.base.map_or("-".into(), |b| format!("{:.0},{:.0},{:.0}", b.x, b.y, b.z)), counts, progress
        );
        crate::coach::write_status(json!({
            "legend": "hp and food of 20; armor = sum of per-slot tiers (leather 1, gold 2, chain 3, iron 4, diamond 5, netherite 6), full iron 16, full diamond 20, max 24; weapon: sword 10+2*tier (stone 14, iron 16, diamond 18, netherite 20), 0 = none; pick tier: wood/gold 1, stone 2, iron 3, diamond 4",
            "level": sh.level,
            "xray": sh.xray_allowed(),
            "decided_by": dir.source,
            "org": dir.org,
            "posture": dir.posture,
            "focus": format!("{focus:?}").to_lowercase(),
            "roles": counts,
            "bots_total": sh.bot_names.len(),
            "bots": s.bots.iter().map(|(n, b)| json!({
                "name": n, "hp": b.health.round(), "food": b.food, "armor": b.armor, "weapon": b.weapon, "pick": b.pick,
                "loot": b.loot, "pos": [b.pos.x.round(), b.pos.y.round(), b.pos.z.round()],
            })).collect::<Vec<_>>(),
            "enemies_seen_30s": s.enemies.iter().take(16).map(|e| json!({
                "name": e.name, "their_group": e.group, "nearest_bot": e.nearest_bot.round(), "our_bots_within_24": e.bots_near,
                "engage": dir.engage.get(&e.name),
            })).collect::<Vec<_>>(),
            "sounds": sounds,
            "bot_deaths_5m": s.deaths_5m,
        }));
        *sh.dir.write() = dir;
    }
}
