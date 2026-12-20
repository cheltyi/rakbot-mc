//! тело бота: восприятие, слух, рефлексы, быт (еда, броня, крафт), выполнение роли
use crate::hearing::{self, SoundKind};
use crate::inv::{self, View};
use crate::items;
use crate::metrics;
use crate::params::p;
use crate::shared::*;
use crate::upkeep;
use azalea::blocks::{BlockState, BlockStates};
use azalea::core::game_type::GameMode;
use azalea::ecs::component::Component;
use azalea::ecs::query::{Or, With, Without};
use azalea::ecs::query::Has;
use azalea::entity::metadata::{
    AbstractMonster, Bogged, Chicken, Cow, Creeper, Creepy, Enderman, Pig, Pillager, Player, Sheep, Skeleton, Stray,
    Witch, ZombifiedPiglin,
};
use azalea::entity::{Dead, EntityUuid, LocalEntity, LookDirection, Position};
use azalea::pathfinder::goals::{BlockPosGoal, RadiusGoal, ReachBlockPosGoal};
use azalea::prelude::*;
use azalea::protocol::packets::game::ClientboundGamePacket;
use azalea::registry::Block;
use azalea::world::{Instance, InstanceName, MinecraftEntityId};
use azalea::Event;
use azalea::{BlockPos, ClientInformation, Vec3};
use parking_lot::Mutex;
use rand::Rng;
use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

type Animals = Or<(With<Cow>, With<Pig>, With<Sheep>, With<Chicken>)>;

#[derive(Clone, Debug)]
enum TaskKind {
    Collect(BlockPos),
    Goto,
    Hunt(String),
    Flee,
    /// подобрать выпавший предмет (id сущности)
    Pickup(u32),
    Forage(u32),
    Investigate(BlockPos),
    Reinforce(BlockPos),
    /// без xray: копать штольню до угла змейки (strip_next)
    Strip(Need, BlockPos),
}

#[derive(Clone, Debug)]
struct Task {
    kind: TaskKind,
    target: Vec3,
    radius: f32,
    started: Instant,
    /// расстояние до цели на старте: далёкой цели больше времени на дорогу
    dist0: f64,
}

#[derive(Default)]
pub struct Mem {
    tick: u64,
    /// всплыли почти без воздуха: не возвращаться под воду, пока запас не восстановится
    air_hold: bool,
    /// тик последней команды входа EasyLogin
    login_at: u64,
    busy: bool,
    busy_since: u64,
    task: Option<Task>,
    waypoints: VecDeque<BlockPos>,
    first_seen: HashMap<u32, u64>,
    last_pos: Option<Vec3>,
    /// сколько проверок подряд бот стоит на месте с задачей
    stuck_n: u8,
    eating_until: u64,
    upkeep_next: u64,
    prey: Option<u32>,
    /// опасный звук рядом: откуда и до какого тика бежать
    panic: Option<(Vec3, u64)>,
    tried_pickup: HashMap<u32, u64>,
    dead: bool,
    /// задача закончилась: подумать на следующем тике, а не через полсекунды
    rethink: bool,
    /// голова под водой: пути нет, только вверх
    surfacing: bool,
    wet_ticks: u32,
    /// когда началось всплытие и сколько тиков голова уже над водой
    surf_since: u64,
    surf_rest: u32,
    /// сколько раз всплывали в рамках задачи surf_key (water_giveup)
    surfacings: u32,
    surf_key: Option<String>,
    /// куда выбираться из воды (shore_r)
    shore: Option<Vec3>,
    /// после застревания всплытие не включается до этого тика (кроме нехватки воздуха)
    surf_cool_until: u64,
    /// сервер хоть раз прислал запас воздуха: до этого AirSupply = 0 по умолчанию и ему верить нельзя
    air_seen: bool,
    last_air: i32,
    /// когда воздух последний раз убывал
    air_drop_tick: u64,
    /// с кем дерёмся по своей инициативе (pvp_engage_r)
    duel: Option<String>,
    /// где был бот при прошлом отчёте: скачок значит телепорт
    seen_at: Option<Vec3>,
    /// телепорт уже был (для --hold-until-tp)
    tp_seen: bool,
    /// следующая клетка пути к воздуху из-под воды
    air_wp: Option<BlockPos>,
    /// где впервые появился (центр ринга на арене все против всех)
    home: Option<Vec3>,
    job: Option<JobRun>,
    /// сетки штолен по видам руды: переживают смену задачи и смерть
    strips: HashMap<Need, Strip>,
    // сводка инвентаря, обновляется раз в 10 тиков
    pick: u32,
    food_points: u32,
    has_golden: bool,
}

/// выполнение задачи от координатора
struct JobRun {
    id: u64,
    need: Need,
    amount: u32,
    /// сколько добыто: только приросты, крафт и еда не отнимают
    progress: u32,
    last: u32,
    announced: bool,
    /// когда последний раз был прирост: без прироста 90 с задача брошена
    moved_at: Instant,
    gave_up: bool,
    /// следующие блоки текущего дерева или жилы
    queue: VecDeque<BlockPos>,
}

/// вдоль штолен STRIP_DIRS[dir], сдвиг к следующей штольне STRIP_DIRS[dir + 1]
const STRIP_DIRS: [(i32, i32); 4] = [(1, 0), (0, 1), (-1, 0), (0, -1)];

/// добыча без xray: сетка участков, в каждом змейка параллельных штолен 1x2 на высоте, где руды больше всего.
/// штольня открывает глазу 3 блока на каждый выкопанный (стены по 2, пол, потолок); при шаге strip_spacing >= 3
/// соседние штольни не смотрят на одни и те же блоки, змейка не тратит время на возврат по пустой ветке
#[derive(Clone, Debug)]
struct Strip {
    /// угол сетки (якорь команды на момент разметки), y = пол штолен
    origin: BlockPos,
    /// сторона света: у ботов idx % 4 разные четверти вокруг якоря
    dir: usize,
    /// участок по порядку обхода и угол змейки в нём
    patch: u32,
    corner: u32,
    /// первый участок и шаг: боты одной четверти берут участки через одного
    patch0: u32,
    stride: u32,
    /// заход к текущему углу: ближе всего к нему и когда; сколько заходов подряд без продвижения
    best: f64,
    best_at: Instant,
    tries: u32,
}

impl Strip {
    fn dims() -> (i32, i32, i32) {
        let (len, gap) = (p("strip_len") as i32, p("strip_spacing") as i32);
        (len, gap, (len / gap).max(1))
    }

    /// участок (вдоль, вбок) по номеру: змейкой по диагоналям от угла сетки, соседние номера рядом
    fn cell(n: u32) -> (i32, i32) {
        let mut d = 0;
        while (d + 1) * (d + 2) / 2 <= n {
            d += 1;
        }
        let k = (n - d * (d + 1) / 2) as i32;
        let d = d as i32;
        if d % 2 == 0 {
            (d - k, k)
        } else {
            (k, d - k)
        }
    }

    fn at(&self, along: i32, side: i32) -> BlockPos {
        let (a, s) = (STRIP_DIRS[self.dir], STRIP_DIRS[(self.dir + 1) % 4]);
        BlockPos::new(self.origin.x + a.0 * along + s.0 * side, self.origin.y, self.origin.z + a.1 * along + s.1 * side)
    }

    fn patch_base(&self) -> (i32, i32) {
        let (len, gap, legs) = Self::dims();
        let (i, j) = Self::cell(self.patch);
        (i * (len + gap), j * legs * gap)
    }

    /// текущий угол: штольня corner / 2, её начало или конец. чётные штольни идут вперёд, нечётные обратно
    fn target(&self) -> BlockPos {
        let (len, gap, _) = Self::dims();
        let (a0, s0) = self.patch_base();
        let leg = (self.corner / 2) as i32;
        let far = (leg % 2 == 0) == (self.corner % 2 == 1);
        self.at(a0 + if far { len } else { 0 }, s0 + leg * gap)
    }

    fn center(&self) -> BlockPos {
        let (len, gap, legs) = Self::dims();
        let (a0, s0) = self.patch_base();
        self.at(a0 + len / 2, s0 + (legs - 1) * gap / 2)
    }

    fn next_patch(&mut self) {
        self.patch += self.stride;
        self.corner = 0;
    }

    fn advance(&mut self) {
        self.corner += 1;
        self.tries = 0;
        if self.corner >= 2 * Self::dims().2 as u32 {
            self.next_patch();
        }
    }
}

#[derive(Component, Clone, Default)]
pub struct State {
    pub idx: usize,
    /// ник: по нему берутся личные параметры
    pub name: String,
    pub mem: Arc<Mutex<Mem>>,
}

const ORES: [Block; 19] = [
    Block::DiamondOre, Block::DeepslateDiamondOre, Block::AncientDebris,
    Block::EmeraldOre, Block::DeepslateEmeraldOre,
    Block::GoldOre, Block::DeepslateGoldOre,
    Block::IronOre, Block::DeepslateIronOre,
    Block::RedstoneOre, Block::DeepslateRedstoneOre,
    Block::LapisOre, Block::DeepslateLapisOre,
    Block::CoalOre, Block::DeepslateCoalOre,
    Block::CopperOre, Block::DeepslateCopperOre,
    Block::NetherGoldOre, Block::NetherQuartzOre,
];
const LOGS: [Block; 8] = [
    Block::OakLog, Block::SpruceLog, Block::BirchLog, Block::JungleLog,
    Block::AcaciaLog, Block::DarkOakLog, Block::MangroveLog, Block::CherryLog,
];
/// камень, из которого падает булыжник
const STONES: [Block; 4] = [Block::Stone, Block::Deepslate, Block::Cobblestone, Block::CobbledDeepslate];
static STONE_STATES: OnceLock<BlockStates> = OnceLock::new();
static ORE_STATES: OnceLock<BlockStates> = OnceLock::new();
static LOG_STATES: OnceLock<BlockStates> = OnceLock::new();

fn states(blocks: &[Block]) -> BlockStates {
    let mut set = HashSet::new();
    for b in blocks {
        set.extend(BlockStates::from(*b).set);
    }
    BlockStates { set }
}

fn ore_value(b: Block) -> Option<u32> {
    Some(match b {
        Block::DiamondOre | Block::DeepslateDiamondOre | Block::AncientDebris => 10,
        Block::EmeraldOre | Block::DeepslateEmeraldOre => 8,
        Block::GoldOre | Block::DeepslateGoldOre => 5,
        Block::IronOre | Block::DeepslateIronOre => 4,
        Block::RedstoneOre | Block::DeepslateRedstoneOre | Block::LapisOre | Block::DeepslateLapisOre => 2,
        b if ORES.contains(&b) => 1,
        _ => return None,
    })
}

fn classify(s: BlockState) -> Option<(ResKind, u32)> {
    let b = Block::from(s);
    if let Some(v) = ore_value(b) {
        Some((ResKind::Ore, v))
    } else if LOGS.contains(&b) {
        Some((ResKind::Log, 1))
    } else {
        None
    }
}

fn blocks_sight(s: BlockState) -> bool {
    !s.is_air()
        && !matches!(
            Block::from(s),
            Block::Water | Block::ShortGrass | Block::TallGrass | Block::Fern | Block::LargeFern
                | Block::Glass | Block::GlassPane | Block::Torch | Block::WallTorch | Block::Snow | Block::Vine
        )
}

fn line_clear(w: &Instance, from: Vec3, to: Vec3, ignore: Option<BlockPos>) -> bool {
    let steps = (from.distance_to(&to) / 0.25) as usize;
    for i in 1..steps {
        let t = i as f64 / steps as f64;
        let p = BlockPos::new(
            (from.x + (to.x - from.x) * t).floor() as i32,
            (from.y + (to.y - from.y) * t).floor() as i32,
            (from.z + (to.z - from.z) * t).floor() as i32,
        );
        if Some(p) == ignore {
            continue;
        }
        if w.get_block_state(&p).is_some_and(blocks_sight) {
            return false;
        }
    }
    true
}

fn in_fov(eye: Vec3, look: LookDirection, target: Vec3) -> bool {
    let yaw = (look.y_rot as f64).to_radians();
    let pitch = (look.x_rot as f64).to_radians();
    let dir = (-yaw.sin() * pitch.cos(), -pitch.sin(), yaw.cos() * pitch.cos());
    let d = eye.distance_to(&target).max(1e-6);
    let v = ((target.x - eye.x) / d, (target.y - eye.y) / d, (target.z - eye.z) / d);
    dir.0 * v.0 + dir.1 * v.1 + dir.2 * v.2 >= 55f64.to_radians().cos()
}

fn exposed(w: &Instance, p: BlockPos) -> bool {
    [(1, 0, 0), (-1, 0, 0), (0, 1, 0), (0, -1, 0), (0, 0, 1), (0, 0, -1)]
        .iter()
        .any(|(x, y, z)| {
            w.get_block_state(&BlockPos::new(p.x + x, p.y + y, p.z + z))
                .is_some_and(|s| !blocks_sight(s))
        })
}

/// грань блока видна глазу: сосед за ней прозрачный, грань повёрнута к глазу и луч до её середины свободен.
/// луч в центр блока не годится: руду в стене штольни он видит, только когда бот стоит прямо напротив
fn face_visible(w: &Instance, eye: Vec3, bp: BlockPos) -> bool {
    let c = bp.center();
    [(1, 0, 0), (-1, 0, 0), (0, 1, 0), (0, -1, 0), (0, 0, 1), (0, 0, -1)].iter().any(|&(x, y, z)| {
        let n = Vec3::new(x as f64, y as f64, z as f64);
        let f = Vec3::new(c.x + n.x * 0.49, c.y + n.y * 0.49, c.z + n.z * 0.49);
        (eye.x - f.x) * n.x + (eye.y - f.y) * n.y + (eye.z - f.z) * n.z > 0.0
            && w.get_block_state(&BlockPos::new(bp.x + x, bp.y + y, bp.z + z)).is_some_and(|s| !blocks_sight(s))
            && line_clear(w, eye, f, Some(bp))
    })
}

/// самое ценное в инвентаре для сводки надсмотрщику
fn loot(v: &inv::View) -> Vec<(String, i32)> {
    let mut m: HashMap<&str, i32> = HashMap::new();
    for (_, n, c) in v.slots.iter().filter(|s| items::loot_value(&s.1) > 0) {
        *m.entry(n.as_str()).or_default() += c;
    }
    let mut l: Vec<(String, i32)> = m.into_iter().map(|(n, c)| (n.to_string(), c)).collect();
    l.sort_by_key(|(n, _)| std::cmp::Reverse(items::loot_value(n)));
    l.truncate(8);
    l
}

pub async fn handle(bot: Client, event: Event, st: State) -> anyhow::Result<()> {
    let name = st.name.clone();
    crate::params::BOT.scope(name, handle_event(bot, event, st)).await
}

async fn handle_event(bot: Client, event: Event, st: State) -> anyhow::Result<()> {
    match event {
        Event::Init => {
            bot.set_client_information(ClientInformation { view_distance: 32, ..Default::default() })
                .await?;
        }
        Event::Tick => {
            crate::shared::LAST_TICK.store(crate::metrics::unix() as u64, std::sync::atomic::Ordering::Relaxed);
            let me = bot.username();
            let (t, rethink) = {
                let mut m = st.mem.lock();
                m.tick += 1;
                (m.tick, std::mem::take(&mut m.rethink))
            };
            swim_up(&bot, &st);
            reflex(&bot, &st, t, &me);
            if t % 4 == 0 {
                perceive(&bot);
            }
            if t % 5 == 0 {
                follow_waypoints(&bot, &st);
            }
            if t % 10 == 0 {
                report_status(&bot, &st, &me, t);
            }
            // RAK_DUMP=1: на 100-м тике вывалить блоки вокруг, когда бот застрял на незнакомом сервере
            if t == 100 && std::env::var_os("RAK_DUMP").is_some() {
                let p = bot.position();
                let c = BlockPos::new(p.x.floor() as i32, p.y.floor() as i32, p.z.floor() as i32);
                let world = bot.world();
                let w = world.read();
                for dy in -2..=3 {
                    let rows: Vec<String> = (-3..=3)
                        .map(|dz| {
                            (-3..=3)
                                .map(|dx| w.get_block_state(&BlockPos::new(c.x + dx, c.y + dy, c.z + dz)).map_or("?".into(), |s| format!("{:?}", azalea::registry::Block::from(s))))
                                .collect::<Vec<_>>()
                                .join(",")
                        })
                        .collect();
                    tracing::info!("{me} дамп {c:?} y{dy:+}: {}", rows.join(" | "));
                }
                // глубина до земли и что вообще есть вокруг
                let ground = |x: i32, z: i32| (1..120).find(|d| w.get_block_state(&BlockPos::new(x, c.y - d, z)).is_some_and(|s| !s.is_air())).map(|d| (d, format!("{:?}", azalea::registry::Block::from(w.get_block_state(&BlockPos::new(x, c.y - d, z)).unwrap()))));
                for (dx, dz) in [(0, 0), (-3, 0), (3, 0), (0, -3), (0, 3), (-8, 0), (8, 0), (0, -8), (0, 8)] {
                    tracing::info!("{me} дамп земля под {dx:+},{dz:+}: {:?}", ground(c.x + dx, c.z + dz));
                }
                let mut census: std::collections::BTreeMap<String, u32> = Default::default();
                for dx in -16..=16 {
                    for dz in -16..=16 {
                        for dy in -40..=10 {
                            if let Some(s) = w.get_block_state(&BlockPos::new(c.x + dx, c.y + dy, c.z + dz)) {
                                if !s.is_air() {
                                    *census.entry(format!("{:?}", azalea::registry::Block::from(s))).or_default() += 1;
                                }
                            } else {
                                *census.entry("unloaded".into()).or_default() += 1;
                            }
                        }
                    }
                }
                tracing::info!("{me} дамп вокруг 33x51x33: {census:?}");
            }
            if t % 100 == 50 {
                scan_resources(&bot);
            }
            if t % 10 == 5 || rethink {
                Box::pin(think(bot, st, me, t)).await;
            }
        }
        // Display у переводимого текста пустой: берём ansi-версию с подставленным переводом и чистим цвета
        Event::Death(pk) => on_death(&bot, &st, pk.map(|p| strip_ansi(&p.message.to_ansi()))),
        Event::Packet(p) => on_packet(&bot, &st, &p),
        Event::Chat(m) => {
            let text = strip_ansi(&m.message().to_ansi());
            if crate::neo::log_chat(&text) {
                crate::coach::on_chat(&text, matches!(m, azalea::chat::ChatPacket::System(_)));
            }
            let mut mm = st.mem.lock();
            let t = mm.tick;
            crate::neo::on_chat(&bot, &text, &mut mm.login_at, t + 60);
        }
        // причина кика: бан, антибот, рестарт сервера. надсмотрщику (tools/haiku_watch.py) это главное
        Event::Disconnect(r) => {
            let why = r.map(|r| strip_ansi(&r.to_ansi())).unwrap_or_default();
            tracing::warn!("{} кикнут: {why}", st.name);
        }
        _ => {}
    }
    Ok(())
}

fn strip_ansi(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut esc = false;
    for c in s.chars() {
        match (esc, c) {
            (false, '\x1b') => esc = true,
            (true, 'm') => esc = false,
            (true, _) => {}
            (false, c) => out.push(c),
        }
    }
    out
}

/// игроки -> общая карта. none: только то, что в поле зрения и не за стеной
fn perceive(bot: &Client) {
    let sh = shared();
    let eye = bot.eye_position();
    let look = bot.component::<LookDirection>();
    let inst = bot.component::<InstanceName>();
    let mut raw = Vec::new();
    {
        let mut ecs = bot.ecs.lock();
        let mut q = ecs.query_filtered::<(&Position, &EntityUuid, &InstanceName), (With<Player>, Without<LocalEntity>, Without<Dead>)>();
        for (pos, uuid, i) in q.iter(&ecs) {
            if *i == inst {
                raw.push((**uuid, **pos));
            }
        }
    }
    if raw.is_empty() {
        return;
    }
    let tab = bot.tab_list();
    let world = bot.world();
    let w = world.read();
    let mut out = Vec::new();
    for (uuid, pos) in raw {
        let Some(info) = tab.get(&uuid) else { continue };
        let name = &info.profile.name;
        if sh.is_ours(name) {
            if sh.is_friend(name) {
                sh.friend_pos.write().insert(name.clone(), (pos, Instant::now()));
            }
            continue;
        }
        let invulnerable = matches!(info.gamemode, GameMode::Creative | GameMode::Spectator);
        // наблюдателя человек без читов не видит
        if sh.level == Level::None && info.gamemode == GameMode::Spectator {
            continue;
        }
        let visible = match sh.level {
            Level::None => {
                let head = Vec3::new(pos.x, pos.y + 1.5, pos.z);
                eye.distance_to(&head) <= 96.0 && in_fov(eye, look, head) && line_clear(&w, eye, head, None)
            }
            _ => true,
        };
        if visible {
            out.push((name.clone(), pos, invulnerable));
        }
    }
    drop(w);
    if out.is_empty() {
        return;
    }
    let now = Instant::now();
    let mut wm = sh.world.write();
    for (n, pos, invulnerable) in out {
        wm.players.insert(n, Sighting { pos, at: now, invulnerable });
    }
}

/// руда и деревья. xray (legit/rage, пока не отключён): всё из чанков; иначе только видимое
fn scan_resources(bot: &Client) {
    let sh = shared();
    let xray = sh.xray_allowed();
    let pos = bot.position();
    let eye = bot.eye_position();
    let ore_states = ORE_STATES.get_or_init(|| states(&ORES));
    let log_states = LOG_STATES.get_or_init(|| states(&LOGS));
    let world = bot.world();
    let w = world.read();
    let mut found = Vec::new();
    for (bs, kind, n) in [(ore_states, ResKind::Ore, 48usize), (log_states, ResKind::Log, 16)] {
        let need_sight = sh.level == Level::None || (kind == ResKind::Ore && !xray);
        // ближайшие руды почти все в толще камня: видимые отбирать из широкой выборки, а не из первых n
        let pool = if need_sight { 1024 } else { n };
        let mut taken = 0;
        for bp in w.find_blocks(pos, bs).take(pool) {
            if taken >= n {
                break;
            }
            let open = exposed(&w, bp);
            if need_sight && (eye.distance_to(&bp.center()) > 32.0 || !open || !face_visible(&w, eye, bp)) {
                continue;
            }
            taken += 1;
            let state = w.get_block_state(&bp);
            let value = state.and_then(classify).map_or(1, |c| c.1);
            let block = state.map_or(Block::Air, Block::from);
            found.push((bp, Res { kind, value, via_xray: kind == ResKind::Ore && !open, claimed_by: None, block, blocked_until: None }));
        }
    }
    drop(w);
    let mut wm = sh.world.write();
    for (bp, r) in found {
        wm.resources.entry(bp).or_insert(r);
    }
}

fn animal_center(p: Vec3) -> Vec3 {
    Vec3::new(p.x, p.y + 0.5, p.z)
}

/// бой: rage = killaura по всем чужим в радиусе; legit = цель за прямой видимостью;
/// none = цель в поле зрения + задержка реакции ~200 мс. Плюс добыча форейджера
fn reflex(bot: &Client, st: &State, t: u64, me: &str) {
    if bot.has_attack_cooldown() {
        return;
    }
    let (prey, duel) = {
        let m = st.mem.lock();
        if t < m.eating_until {
            return;
        }
        (m.prey, m.duel.clone())
    };
    let reach = p("pvp_reach");
    let sh = shared();
    let eye = bot.eye_position();
    let inst = bot.component::<InstanceName>();
    let mut players = Vec::new();
    let mut mobs = Vec::new();
    {
        let mut ecs = bot.ecs.lock();
        let mut q = ecs.query_filtered::<(&MinecraftEntityId, &Position, &EntityUuid, &InstanceName), (With<Player>, Without<LocalEntity>, Without<Dead>)>();
        for (id, pos, uuid, i) in q.iter(&ecs) {
            let c = Vec3::new(pos.x, pos.y + 0.9, pos.z);
            if *i == inst && eye.distance_to(&c) <= reach {
                players.push((*id, **uuid, c));
            }
        }
        if let Some(pid) = prey {
            let mut q = ecs.query_filtered::<(&MinecraftEntityId, &Position, &InstanceName), (Animals, Without<Dead>)>();
            for (id, pos, i) in q.iter(&ecs) {
                let c = animal_center(**pos);
                if id.0 == pid && *i == inst && eye.distance_to(&c) <= 3.2 {
                    mobs.push((*id, c));
                }
            }
        }
    }
    for m in hostile_mobs(bot, 6.0) {
        let c = Vec3::new(m.pos.x, m.pos.y + 0.9, m.pos.z);
        if eye.distance_to(&c) <= 3.2 {
            mobs.push((m.id, c));
        }
    }
    if players.is_empty() && mobs.is_empty() {
        return;
    }
    let tab = if players.is_empty() { Default::default() } else { bot.tab_list() };
    let mut cands = Vec::new();
    {
        let dir = sh.dir.read();
        let role = dir.roles.get(me);
        for (id, uuid, c) in players {
            let Some(info) = tab.get(&uuid) else { continue };
            let name = &info.profile.name;
            if sh.is_ours(name) || matches!(info.gamemode, GameMode::Creative | GameMode::Spectator) {
                continue;
            }
            let hunted = matches!(role, Some(Role::Hunt(n)) if n == name) || duel.as_deref() == Some(name.as_str());
            if sh.level == Level::Rage || hunted || dir.engage.get(name) == Some(&Engage::Attack) {
                cands.push((id, c, eye.distance_to(&c)));
            }
        }
    }
    for (id, c) in mobs {
        cands.push((id, c, eye.distance_to(&c)));
    }
    let look = bot.component::<LookDirection>();
    let world = bot.world();
    let target = {
        let w = world.read();
        let mut m = st.mem.lock();
        if m.first_seen.len() > 256 {
            m.first_seen.clear();
        }
        cands
            .into_iter()
            .filter(|(id, c, _)| match sh.level {
                Level::Rage => true,
                Level::Legit | Level::Esp => line_clear(&w, eye, *c, None),
                Level::None => {
                    if !(in_fov(eye, look, *c) && line_clear(&w, eye, *c, None)) {
                        return false;
                    }
                    let first = *m.first_seen.entry(id.0).or_insert(t);
                    t.saturating_sub(first) >= 4
                }
            })
            .min_by(|a, b| a.2.total_cmp(&b.2))
    };
    if let Some((id, c, _)) = target.filter(|_| inv::alive(bot)) {
        inv::select_weapon(bot);
        let mut b = bot.clone();
        b.look_at(c);
        b.attack(id);
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum MobKind {
    Melee,
    Ranged,
    Creeper,
}

#[derive(Clone, Copy, Debug)]
struct Mob {
    id: MinecraftEntityId,
    pos: Vec3,
    kind: MobKind,
}

/// враждебные мобы рядом. мирный эндермен и зомби-пиглин не в счёт: их только разозлить
fn hostile_mobs(bot: &Client, r: f64) -> Vec<Mob> {
    let me = bot.position();
    let inst = bot.component::<InstanceName>();
    let mut out = Vec::new();
    let mut ecs = bot.ecs.lock();
    let mut q = ecs.query_filtered::<(
        &MinecraftEntityId,
        &Position,
        &InstanceName,
        Has<Creeper>,
        Option<&Creepy>,
        Has<Enderman>,
        Has<ZombifiedPiglin>,
        (Has<Skeleton>, Has<Stray>, Has<Bogged>, Has<Witch>, Has<Pillager>),
    ), (With<AbstractMonster>, Without<Dead>)>();
    for (id, pos, i, creeper, creepy, ender, piglin, r5) in q.iter(&ecs) {
        let ranged = r5.0 || r5.1 || r5.2 || r5.3 || r5.4;
        let p = Vec3::new(pos.x, pos.y, pos.z);
        if *i != inst || p.distance_to(&me) > r || piglin || (ender && !creepy.is_some_and(|c| c.0)) {
            continue;
        }
        let kind = if creeper {
            MobKind::Creeper
        } else if ranged {
            MobKind::Ranged
        } else {
            MobKind::Melee
        };
        out.push(Mob { id: *id, pos: p, kind });
    }
    out
}

/// блок, в котором можно утонуть
fn watery(s: BlockState) -> bool {
    matches!(Block::from(s), Block::Water | Block::BubbleColumn | Block::Seagrass | Block::TallSeagrass | Block::Kelp | Block::KelpPlant)
}

/// высота воды в блоке, 0..1, как в ванилле: источник 8/9, текущая (8 - level)/9, падающая или с водой сверху 1
fn water_height(w: &Instance, bp: &BlockPos) -> f64 {
    let Some(s) = w.get_block_state(bp) else { return 0.0 };
    let is_water = |s: BlockState| watery(s) || azalea::blocks::FluidState::from(s).fluid == azalea::registry::Fluid::Water;
    if !is_water(s) {
        return 0.0;
    }
    if Block::from(s) != Block::Water || w.get_block_state(&BlockPos::new(bp.x, bp.y + 1, bp.z)).is_some_and(is_water) {
        return 1.0;
    }
    match azalea::blocks::FluidState::from(s).height {
        0 => 8.0 / 9.0,
        l @ 1..=7 => (8 - l) as f64 / 9.0,
        _ => 1.0,
    }
}

/// голова в воде. FluidOnEyes у azalea берёт level блока за высоту, а у источника level = 0:
/// в реках, озёрах и море бот «никогда не под водой», всплытие не включалось, и он тонул
fn underwater(bot: &Client) -> bool {
    let p = bot.position();
    let eye_y = p.y + 1.51;
    let bp = BlockPos::from(Vec3::new(p.x, eye_y, p.z));
    let world = bot.world();
    let w = world.read();
    eye_y < bp.y as f64 + water_height(&w, &bp)
}

/// ближайший сухой блок, на который можно вылезти: твёрдый, над ним два блока воздуха
fn find_shore(bot: &Client, r: f64) -> Option<Vec3> {
    let pos = bot.position();
    let world = bot.world();
    let w = world.read();
    let base = BlockPos::from(pos);
    let r = r as i32;
    let mut best: Option<(f64, Vec3)> = None;
    for dx in -r..=r {
        for dz in -r..=r {
            for dy in -2..=2 {
                let b = BlockPos::new(base.x + dx, base.y + dy, base.z + dz);
                let solid = w.get_block_state(&b).is_some_and(|s| !s.is_air() && !watery(s) && Block::from(s) != Block::Lava);
                if !solid {
                    continue;
                }
                let free = |y: i32| w.get_block_state(&BlockPos::new(b.x, b.y + y, b.z)).is_some_and(|s| s.is_air());
                if !(free(1) && free(2)) {
                    continue;
                }
                let c = Vec3::new(b.x as f64 + 0.5, b.y as f64 + 1.0, b.z as f64 + 0.5);
                let d = (c.x - pos.x).hypot(c.z - pos.z);
                if best.map_or(true, |(bd, _)| d < bd) {
                    best = Some((d, c));
                }
            }
        }
    }
    best.map(|x| x.1)
}

/// голова под водой дольше swim_wet_ticks или кончается воздух: бросить путь и всплывать, при shore_r плыть к берегу.
/// AirSupply сервер присылает только когда он меняется, до первого нырка там 0 у azalea
/// путь к воздуху из-под воды: обход в ширину по воде до клетки, где голова будет в воздухе.
/// прямо вверх бывает потолок (подводная пещера), тогда выход сбоку. возвращает клетку в паре шагов
fn air_route(bot: &Client) -> Option<BlockPos> {
    let world = bot.world();
    let w = world.read();
    let start = BlockPos::from(bot.eye_position());
    let pass = |bp: &BlockPos| w.get_block_state(bp).is_some_and(|s| s.is_air() || watery(s));
    let below = |bp: &BlockPos| *bp + BlockPos::new(0, -1, 0);
    let mut prev: std::collections::HashMap<BlockPos, BlockPos> = Default::default();
    let mut q = VecDeque::new();
    prev.insert(start, start);
    q.push_back(start);
    while let Some(c) = q.pop_front() {
        if c != start && w.get_block_state(&c).is_some_and(|s| s.is_air()) && pass(&below(&c)) {
            let mut path = vec![c];
            let mut k = c;
            while prev[&k] != start {
                k = prev[&k];
                path.push(k);
            }
            path.reverse();
            return Some(path[path.len().min(2) - 1]);
        }
        if prev.len() > 6000 {
            break;
        }
        for (dx, dy, dz) in [(0, 1, 0), (1, 0, 0), (-1, 0, 0), (0, 0, 1), (0, 0, -1), (0, -1, 0)] {
            let n = c + BlockPos::new(dx, dy, dz);
            if (n.x - start.x).abs() > 12 || (n.y - start.y).abs() > 12 || (n.z - start.z).abs() > 12 || prev.contains_key(&n) {
                continue;
            }
            // голова в n, тело клеткой ниже: вбок и вниз пролезаем только высотой в 2 блока
            if !pass(&n) || (dy <= 0 && !pass(&below(&n))) {
                continue;
            }
            prev.insert(n, c);
            q.push_back(n);
        }
    }
    None
}

fn swim_up(bot: &Client, st: &State) {
    let wet = underwater(bot);
    let air = bot.ecs.lock().get::<azalea::entity::metadata::AirSupply>(bot.entity).map(|a| a.0);
    let mut b = bot.clone();
    let mut m = st.mem.lock();
    if let Some(a) = air {
        if a > 0 {
            m.air_seen = true;
        }
        if a < m.last_air {
            m.air_drop_tick = m.tick;
        }
        m.last_air = a;
    }
    // сервер знает точно: если запас воздуха уже приходил и не убывает, глаза над водой,
    // даже когда по блокам выходит иначе (тонкий слой текущей воды у лица)
    let wet = wet && (!m.air_seen || m.tick.saturating_sub(m.air_drop_tick) <= 5 || air.is_some_and(|a| a <= 0));
    // меньше 5 с воздуха: всплывать при любых параметрах, их обучение такого не видело
    let critical = m.air_seen && air.is_some_and(|a| a < 100);
    let low_air = critical || (m.air_seen && air.is_some_and(|a| (a as f64) < p("air_surface")));
    if wet {
        m.wet_ticks += 1;
    } else {
        m.wet_ticks = 0;
    }
    if !m.surfacing {
        // после застревания дать мозгу поработать, если воздуха хватает
        let cooled = m.tick >= m.surf_cool_until || low_air;
        if !(cooled && (m.wet_ticks as f64 >= p("swim_wet_ticks") || (wet && low_air))) {
            return;
        }
        m.surfacing = true;
        m.air_hold = critical;
        m.surf_since = m.tick;
        m.surf_rest = 0;
        m.shore = None;
        m.air_wp = None;
        m.waypoints.clear();
        let key = m.task.as_ref().map(|t| format!("{:?}", t.kind));
        if key != m.surf_key {
            m.surf_key = key;
            m.surfacings = 0;
        }
        m.surfacings += 1;
        let giveup = p("water_giveup");
        let drop_task = giveup > 0.0 && m.surfacings as f64 >= giveup && m.task.is_some();
        if drop_task {
            m.task = None;
            m.surf_key = None;
            m.surfacings = 0;
        }
        drop(m);
        bot.stop_pathfinding();
        let pos = bot.position();
        let eb = BlockPos::from(Vec3::new(pos.x, pos.y + 1.51, pos.z));
        let (eh, es) = {
            let world = bot.world();
            let w = world.read();
            (water_height(&w, &eb), w.get_block_state(&eb).map(|s| format!("{:?}", Box::<dyn azalea::blocks::Block>::from(s))))
        };
        tracing::info!(
            "{}: под водой, всплываю{} (воздух {air:?}, y {:.2}, глаза в {es:?} высотой {eh:.2})",
            bot.username(),
            if drop_task { " и бросаю задачу: она тянет в воду" } else { "" },
            pos.y
        );
        b.set_jumping(true);
        return;
    }
    b.set_jumping(true);
    // к ближайшему воздуху, а не строго вверх: под потолком прыжок только прижимает к камню
    if wet && (m.tick % 10 == 0 || m.air_wp.is_none()) {
        m.air_wp = air_route(bot);
    }
    let routed = wet && m.air_wp.is_some();
    if let Some(wp) = m.air_wp.filter(|_| wet) {
        let eye = bot.eye_position();
        let c = Vec3::new(wp.x as f64 + 0.5, wp.y as f64 + 0.5, wp.z as f64 + 0.5);
        b.set_jumping(c.y + 0.3 >= eye.y);
        // тело шириной 0.6 пролезает в шахту 1x1, только если центр в 0.2 от середины клетки
        if (c.x - eye.x).hypot(c.z - eye.z) > 0.15 {
            b.look_at(Vec3::new(c.x, eye.y, c.z));
            b.walk(azalea::WalkDirection::Forward);
        } else {
            b.walk(azalea::WalkDirection::None);
        }
    }
    let shore_r = p("shore_r");
    if shore_r > 0.0 && !routed {
        if m.shore.is_none() || m.tick % 20 == 0 {
            m.shore = find_shore(bot, shore_r);
        }
        if let Some(s) = m.shore {
            let eye = bot.eye_position();
            b.look_at(Vec3::new(s.x, eye.y, s.z));
            b.walk(azalea::WalkDirection::Forward);
        }
    }
    if wet {
        m.surf_rest = 0;
    } else {
        m.surf_rest += 1;
    }
    let pos = bot.position();
    let at_shore = m.shore.map_or(true, |s| (s.x - pos.x).hypot(s.z - pos.z) < 1.5);
    if m.air_hold && air.is_some_and(|a| a >= 250) {
        m.air_hold = false;
    }
    let rested = !wet && m.surf_rest as f64 >= p("surface_rest") && !m.air_hold;
    // застрял под потолком или берег недостижим: через 15 с отдать управление мозгу
    // путь к воздуху есть: плыть дальше, пока не кончится воздух; без пути через 15 с
    let stuck = m.tick.saturating_sub(m.surf_since) > if m.air_wp.is_some() { 600 } else { 300 };
    if (rested && at_shore) || stuck {
        if stuck {
            tracing::info!("{}: всплыть не вышло за 15 с (воздух {air:?}, y {:.2})", bot.username(), pos.y);
            m.surf_cool_until = m.tick + 100;
        }
        m.surfacing = false;
        m.shore = None;
        m.rethink = true;
        drop(m);
        b.set_jumping(false);
        b.walk(azalea::WalkDirection::None);
    }
}

/// ближайший видимый враг-игрок в радиусе
fn nearest_enemy_player(pos: Vec3, r: f64) -> Option<(String, Vec3)> {
    let sh = shared();
    let w = sh.world.read();
    w.players
        .iter()
        .filter(|(n, s)| !sh.is_ours(n) && !s.invulnerable && s.at.elapsed() < Duration::from_secs(3) && s.pos.distance_to(&pos) < r)
        .min_by(|a, b| a.1.pos.distance_to(&pos).total_cmp(&b.1.pos.distance_to(&pos)))
        .map(|(n, s)| (n.clone(), s.pos))
}

fn engage_at(bot: &Client, st: &State, me: &str, target: Vec3) {
    engage_mob(bot, st, me, Mob { id: MinecraftEntityId(0), pos: target, kind: MobKind::Melee });
}

/// идти бить моба; текущее дело бросить, после боя мозг выберет заново
fn engage_mob(bot: &Client, st: &State, me: &str, mob: Mob) {
    let old = {
        let mut m = st.mem.lock();
        m.waypoints.clear();
        m.task.take()
    };
    if let Some(Task { kind: TaskKind::Collect(bp), .. }) = old {
        unclaim(me, bp);
    }
    inv::select_weapon(bot);
    if mob.pos.distance_to(&bot.position()) > 2.5 {
        bot.goto(RadiusGoal { pos: mob.pos, radius: 2.0 });
    } else {
        bot.stop_pathfinding();
    }
}

/// сверху или сбоку от блока лава или вода: сломаешь, и она потечёт на тебя.
/// вода тоже: копая камень у реки, бот сам затапливал свой закуток и тонул в нём
fn near_fluid(bot: &Client, bp: BlockPos) -> bool {
    let world = bot.world();
    let w = world.read();
    [(0, 1, 0), (1, 0, 0), (-1, 0, 0), (0, 0, 1), (0, 0, -1)]
        .iter()
        .any(|&(x, y, z)| w.get_block_state(&(bp + BlockPos::new(x, y, z))).is_some_and(|s| Block::from(s) == Block::Lava || watery(s)))
}

/// путь по штольне к углу c. спуск: RadiusGoal радиусом 0.5 (ровно этот блок) с жадной эвристикой, у BlockPosGoal
/// спуск в эвристике почти бесплатный, и сквозь сотню блоков камня A* не находит ни шага вниз. по своей высоте: шагами
/// короче перемычки до соседней штольни. к далёкому углу A* пошёл бы по старой штольне и прорубал бы к цели поперёк
/// (пройти дешевле, чем копать), и обратная ветка не копалась бы; на таком шаге прямо дешевле всего, а лаву A* обходит
fn strip_goto(bot: &Client, c: BlockPos) {
    let here = BlockPos::from(bot.position());
    if (here.y - c.y).abs() > 3 {
        bot.goto(RadiusGoal { pos: c.center(), radius: 0.5 });
        return;
    }
    let (dx, dz) = (c.x - here.x, c.z - here.z);
    let len = (p("strip_spacing") as i32 - 1).max(2);
    let step = |d: i32| d.signum() * d.abs().min(len);
    let next = if dx.abs() >= dz.abs() { BlockPos::new(here.x + step(dx), c.y, c.z) } else { BlockPos::new(c.x, c.y, here.z + step(dz)) };
    bot.goto(BlockPosGoal(next));
}

/// последний отрезок пути: к блоку, который надо сломать, идём туда, откуда до него дотянуться
fn goto_final(bot: &Client, kind: &TaskKind, target: Vec3, radius: f32) {
    match kind {
        // ReachBlockPosGoal считает квадрат расстояния в i32: на десятках тысяч блоков (после телепорта) azalea падает
        TaskKind::Collect(bp) if bp.center().distance_to(&bot.position()) < 48.0 => {
            let chunk_storage = bot.world().read().chunks.clone();
            bot.goto(ReachBlockPosGoal { pos: *bp, chunk_storage });
        }
        TaskKind::Strip(_, bp) => strip_goto(bot, *bp),
        _ => bot.goto(RadiusGoal { pos: target, radius }),
    }
}

fn travel(bot: &Client, st: &State, kind: &TaskKind, target: Vec3, radius: f32) {
    let pos = bot.position();
    let mut m = st.mem.lock();
    m.waypoints.clear();
    if pos.distance_to(&target) > 64.0 {
        if let Some(route) = shared().nav.lock().route(pos, target) {
            if route.len() >= 2 {
                let first = route[0];
                m.waypoints = route.into();
                drop(m);
                bot.goto(RadiusGoal { pos: first.center(), radius: 2.5 });
                return;
            }
        }
    }
    drop(m);
    goto_final(bot, kind, target, radius);
}

fn set_task(bot: &Client, st: &State, kind: TaskKind, target: Vec3, radius: f32) {
    let p = bot.position();
    tracing::debug!("{} {:?} -> {:.0} {:.0} {:.0} ({:.0} бл.)", bot.username(), kind, target.x, target.y, target.z, p.distance_to(&target));
    st.mem.lock().task = Some(Task { kind: kind.clone(), target, radius, started: Instant::now(), dist0: p.distance_to(&target) });
    travel(bot, st, &kind, target, radius);
}

fn follow_waypoints(bot: &Client, st: &State) {
    let pos = bot.position();
    let mut m = st.mem.lock();
    if m.busy {
        // крафт, плавка, добыча: не уходить от верстака или печи
        return;
    }
    let Some(front) = m.waypoints.front().copied() else { return };
    if pos.distance_to(&front.center()) > 3.5 {
        return;
    }
    m.waypoints.pop_front();
    let next = m.waypoints.front().copied();
    let task = m.task.clone();
    drop(m);
    match (next, task) {
        (Some(n), _) => bot.goto(RadiusGoal { pos: n.center(), radius: 2.5 }),
        (None, Some(t)) => goto_final(bot, &t.kind, t.target, t.radius),
        _ => {}
    }
}

fn unclaim(me: &str, bp: BlockPos) {
    if let Some(r) = shared().world.write().resources.get_mut(&bp) {
        if r.claimed_by.as_deref() == Some(me) {
            r.claimed_by = None;
        }
    }
}

/// блок недостижим: отпустить и не брать пару минут
fn block_res(me: &str, bp: BlockPos) {
    if let Some(r) = shared().world.write().resources.get_mut(&bp) {
        if r.claimed_by.as_deref() == Some(me) {
            r.claimed_by = None;
        }
        r.blocked_until = Some(Instant::now() + Duration::from_secs(120));
    }
}

/// бросить текущую добычу: снять все свои заявки и очередь
fn release_claims(me: &str, st: &State) {
    if let Some(j) = st.mem.lock().job.as_mut() {
        j.queue.clear();
    }
    for r in shared().world.write().resources.values_mut() {
        if r.claimed_by.as_deref() == Some(me) {
            r.claimed_by = None;
        }
    }
}

fn report_status(bot: &Client, st: &State, me: &str, t: u64) {
    let sh = shared();
    let pos = bot.position();
    let health = bot.health();
    if health > 0.0 {
        st.mem.lock().dead = false;
    }
    let v = View::of(bot);
    let pick = v.best(items::pick_tier);
    let food_points = v.food_points();
    let job = {
        let mut m = st.mem.lock();
        m.pick = pick;
        m.food_points = food_points;
        m.has_golden = v.count(items::is_golden_apple) > 0;
        m.job.as_mut().map(|j| {
            let now = upkeep::have(j.need, &v);
            if now > j.last {
                j.progress += now - j.last;
                j.moved_at = Instant::now();
            }
            j.last = now;
            // зверей у базы выбили: дойти до новых и найти их дольше, чем свалить дерево. голодному бросать еду хуже всего
            let giveup = p("job_giveup") * if j.need == Need::Food { 3.0 } else { 1.0 };
            if j.progress < j.amount && !j.gave_up && j.moved_at.elapsed().as_secs_f64() > giveup {
                j.gave_up = true;
                metrics::with(me, |m, _| m.jobs_abandoned += 1);
                tracing::info!("{me}: бросил задачу #{}: {giveup} с без прироста, {:?} {}/{}", j.id, j.need, j.progress, j.amount);
            }
            let done = j.progress >= j.amount || j.gave_up;
            let announce = j.progress >= j.amount && !std::mem::replace(&mut j.announced, true);
            (j.id, j.progress, done, announce, j.need, j.amount)
        })
    };
    if let Some((id, progress, _, true, need, amount)) = job {
        metrics::with(me, |m, _| m.jobs_done += 1);
        tracing::info!("{me}: задача #{id} выполнена, {need:?} {progress}/{amount}");
    }
    let idle = st.mem.lock().task.is_none();
    metrics::sample(me, health, bot.hunger().food, idle, &upkeep::milestones(&v), [pos.x, pos.y, pos.z]);
    sh.bots.write().insert(
        me.to_string(),
        BotStatus {
            idx: st.idx,
            pos,
            health,
            food: bot.hunger().food,
            alive: health > 0.0,
            food_points,
            armor: (5..=8).map(|s| v.armor_tier(s)).sum(),
            weapon: v.best(items::weapon_score),
            pick,
            wants: upkeep::wants(&v),
            job_done: job.filter(|j| j.2).map(|j| j.0),
            job_progress: job.map_or(0, |j| j.1),
            loot: loot(&v),
        },
    );
    // телепорт (rtp, /spawn, смерть): старые цели и заявки остались далеко
    let jumped = std::mem::replace(&mut st.mem.lock().seen_at, Some(pos)).is_some_and(|p0| p0.distance_to(&pos) > 256.0);
    if jumped {
        tracing::info!("{me}: телепорт, бросаю старые цели");
        release_claims(me, st);
        {
            let mut m = st.mem.lock();
            m.task = None;
            m.waypoints.clear();
            m.last_pos = None;
            m.rethink = true;
            m.tp_seen = true;
        }
        bot.stop_pathfinding();
    }
    sh.nav.lock().observe(me, pos);
    if t % 100 != 0 {
        return;
    }
    if t % 200 == 0 {
        inv::resync(bot);
    }
    // застрял: 5 секунд без движения при активной задаче
    let mut m = st.mem.lock();
    // пока пасфайндер считает путь, бот стоит законно: длинный путь в debug-сборке считается дольше 5 с
    let calculating = bot.get_component::<azalea::pathfinder::Pathfinder>().is_some_and(|p| p.is_calculating);
    let still = !m.busy && !calculating && m.task.is_some() && m.last_pos.is_some_and(|lp| lp.distance_to(&pos) < 1.0);
    m.last_pos = Some(pos);
    m.stuck_n = if still { m.stuck_n.saturating_add(1) } else { 0 };
    // 10 с без движения, а не 5: одна пауза на прыжке или повороте ещё не застревание
    if m.stuck_n < 2 {
        return;
    }
    m.stuck_n = 0;
    let near_target = m.task.as_ref().is_some_and(|t| t.target.distance_to(&pos) < 5.0);
    if near_target {
        return;
    }
    m.waypoints.clear();
    let task = m.task.take();
    drop(m);
    sh.nav.lock().forget(pos);
    if let Some(Task { kind: TaskKind::Collect(bp), .. }) = task {
        block_res(me, bp);
    }
    bot.stop_pathfinding();
}

fn anchor(st: &State, pos: Vec3) -> (Vec3, f64) {
    let sh = shared();
    let dir = sh.dir.read();
    match dir.org {
        Org::Base => (dir.base.unwrap_or(pos), 96.0),
        Org::Solo => (pos, 64.0),
        Org::Squads => {
            let squad = st.idx / 4;
            let bots = sh.bots.read();
            let leader = bots
                .values()
                .filter(|b| b.alive && b.idx / 4 == squad)
                .min_by_key(|b| b.idx)
                .map_or(pos, |b| b.pos);
            // лидер убежал: собирать у него значит тащиться за сотни блоков сквозь пещеры. работаем у себя
            if leader.distance_to(&pos) > 96.0 {
                (pos, 64.0)
            } else {
                (leader, 32.0)
            }
        }
    }
}

/// от кого или откуда уходить: враг с решением avoid, любой враг при низком здоровье, зона из avoid
fn nearest_threat(pos: Vec3, health: f32) -> Option<Vec3> {
    let sh = shared();
    let dir = sh.dir.read();
    let zone = dir
        .avoid
        .iter()
        .filter(|(c, r)| c.distance_to(&pos) < *r)
        .map(|(c, _)| *c)
        .min_by(|a, b| a.distance_to(&pos).total_cmp(&b.distance_to(&pos)));
    let w = sh.world.read();
    let now = Instant::now();
    w.players
        .iter()
        .filter(|(n, s)| !sh.is_ours(n) && !s.invulnerable && now.duration_since(s.at) < Duration::from_secs(15))
        .filter(|(n, s)| {
            let d = s.pos.distance_to(&pos);
            let avoid = dir.posture == Posture::Evade || dir.engage.get(*n) == Some(&Engage::Avoid);
            (avoid && d < 20.0) || ((health as f64) < p("pvp_flee_hp") && d < 16.0)
        })
        .map(|(_, s)| s.pos)
        .min_by(|a, b| a.distance_to(&pos).total_cmp(&b.distance_to(&pos)))
        .or(zone)
}

/// враг или добыча рядом: пора брать оружие и не заниматься бытом
fn enemy_near(pos: Vec3, r: f64) -> bool {
    let sh = shared();
    let now = Instant::now();
    sh.world
        .read()
        .players
        .iter()
        .any(|(n, s)| !sh.is_ours(n) && !s.invulnerable && now.duration_since(s.at) < Duration::from_secs(3) && s.pos.distance_to(&pos) < r)
}

/// случайная точка на суше в r от center: верхний твёрдый блок столбца, не вода и не листва
fn surface_point(bot: &Client, center: Vec3, r: f64) -> Option<Vec3> {
    let world = bot.world();
    let w = world.read();
    let mut rng = rand::thread_rng();
    let (mut unloaded, mut wet) = (0, 0);
    for _ in 0..8 {
        let a: f64 = rng.gen_range(0.0..std::f64::consts::TAU);
        let (x, z) = ((center.x + a.cos() * r).floor() as i32, (center.z + a.sin() * r).floor() as i32);
        let top = (center.y as i32 + 80).min(319);
        for y in (top.max(-63)..=top).rev().chain((-63..top).rev()).take(400) {
            let Some(s) = w.get_block_state(&BlockPos::new(x, y, z)) else {
                unloaded += 1;
                break;
            };
            if s.is_air() {
                continue;
            }
            let b = Block::from(s);
            if watery(s) || b == Block::Lava {
                wet += 1;
                break;
            }
            if format!("{b:?}").ends_with("Leaves") {
                continue;
            }
            return Some(Vec3::new(x as f64 + 0.5, y as f64 + 1.0, z as f64 + 0.5));
        }
    }
    tracing::debug!("{}: суши в {r:.0} бл. не нашёл: не загружено {unloaded}, вода {wet}", bot.username());
    None
}

fn explore(bot: &Client, st: &State, center: Vec3, r: f64) {
    let a: f64 = rand::thread_rng().gen_range(0.0..std::f64::consts::TAU);
    let target = Vec3::new(center.x + a.cos() * r, center.y, center.z + a.sin() * r);
    set_task(bot, st, TaskKind::Goto, target, 4.0);
}

fn flee_from(bot: &Client, st: &State, me: &str, pos: Vec3, src: Vec3, dist: f64) {
    let old = {
        let mut m = st.mem.lock();
        if matches!(m.task, Some(Task { kind: TaskKind::Flee, .. })) {
            return;
        }
        m.task.take()
    };
    if let Some(Task { kind: TaskKind::Collect(bp), .. }) = old {
        unclaim(me, bp);
    }
    let d = src.distance_to(&pos).max(0.1);
    let mut away = Vec3::new(pos.x + (pos.x - src.x) / d * dist, pos.y, pos.z + (pos.z - src.z) / d * dist);
    // на ринге за стену не убежать: бот упрётся в неё или начнёт подкапываться
    let home = st.mem.lock().home;
    if let (Some(&r), Some(h)) = (crate::shared::FFA.get(), home) {
        let (dx, dz) = (away.x - h.x, away.z - h.z);
        let k = (dx * dx + dz * dz).sqrt();
        if k > r {
            away = Vec3::new(h.x + dx / k * r, away.y, h.z + dz / k * r);
        }
    }
    set_task(bot, st, TaskKind::Flee, away, 3.0);
}

fn fits(role: &Role, kind: &TaskKind) -> bool {
    match kind {
        TaskKind::Collect(_) => matches!(role, Role::Gather(j) if j.need != Need::Food),
        TaskKind::Hunt(n) => matches!(role, Role::Hunt(r) if r == n),
        TaskKind::Forage(_) => matches!(role, Role::Gather(j) if j.need == Need::Food),
        TaskKind::Strip(n, _) => matches!(role, Role::Gather(j) if j.need == *n),
        TaskKind::Investigate(p) => *role == Role::Investigate(*p),
        TaskKind::Reinforce(p) => *role == Role::Reinforce(*p),
        TaskKind::Pickup(_) => !matches!(role, Role::Hunt(_) | Role::Reinforce(_)),
        TaskKind::Goto => !matches!(role, Role::Hunt(_) | Role::Idle),
        TaskKind::Flee => true,
    }
}

/// животное: конкретное по id или ближайшее видимое в 64 блоках
fn find_animal(bot: &Client, want: Option<u32>) -> Option<(u32, Vec3)> {
    find_animal_r(bot, want, p("prey_r"))
}

fn find_animal_r(bot: &Client, want: Option<u32>, r: f64) -> Option<(u32, Vec3)> {
    let sh = shared();
    let eye = bot.eye_position();
    let inst = bot.component::<InstanceName>();
    let mut found = Vec::new();
    {
        let mut ecs = bot.ecs.lock();
        let mut q = ecs.query_filtered::<(&MinecraftEntityId, &Position, &InstanceName), (Animals, Without<Dead>)>();
        for (id, pos, i) in q.iter(&ecs) {
            if *i == inst && want.is_none_or(|w| w == id.0) {
                found.push((id.0, **pos));
            }
        }
    }
    if want.is_some() {
        return found.into_iter().next();
    }
    let world = bot.world();
    let w = world.read();
    found
        .into_iter()
        .filter(|(_, pp)| eye.distance_to(pp) < r)
        .filter(|(_, pp)| sh.level != Level::None || line_clear(&w, eye, animal_center(*pp), None))
        .min_by(|a, b| eye.distance_to(&a.1).total_cmp(&eye.distance_to(&b.1)))
}

/// выпавший предмет рядом, который ещё не пытались подобрать
fn nearest_drop(bot: &Client, st: &State, t: u64) -> Option<(u32, Vec3)> {
    let pos = bot.position();
    // рюкзак забит: поднять всё равно не выйдет
    if inv::free_slots(bot) == 0 {
        return None;
    }
    let inst = bot.component::<InstanceName>();
    let mut found = Vec::new();
    {
        let mut ecs = bot.ecs.lock();
        let mut q = ecs.query_filtered::<(&MinecraftEntityId, &Position, &InstanceName, Option<&azalea::entity::metadata::ItemItem>), With<azalea::entity::metadata::Item>>();
        for (id, p, i, item) in q.iter(&ecs) {
            // мусор не подбираем: сами же его выбросили
            let junk = item.is_some_and(|it| inv::junk_keep(&inv::slot_name(&it.0)) == Some(0));
            if *i == inst && !junk && pos.distance_to(&**p) < 8.0 {
                found.push((id.0, **p));
            }
        }
    }
    let mut m = st.mem.lock();
    // недоставаемый предмет не пробовать каждые 10 с
    m.tried_pickup.retain(|_, at| t - *at < 600);
    found
        .into_iter()
        .filter(|(id, _)| !m.tried_pickup.contains_key(id))
        .min_by(|a, b| pos.distance_to(&a.1).total_cmp(&pos.distance_to(&b.1)))
}

fn item_pos(bot: &Client, id: u32) -> Option<Vec3> {
    let mut ecs = bot.ecs.lock();
    let mut q = ecs.query_filtered::<(&MinecraftEntityId, &Position), With<azalea::entity::metadata::Item>>();
    q.iter(&ecs).find(|(eid, _)| eid.0 == id).map(|(_, p)| **p)
}

/// блок годится для добычи по задаче
fn minable(s: BlockState) -> bool {
    classify(s).is_some() || STONES.contains(&Block::from(s))
}

fn valid_target(bot: &Client, bp: BlockPos) -> bool {
    bot.world().read().get_block_state(&bp).is_some_and(minable)
}

/// ночью держаться ближе к своим, если так настроено
fn night_cap(r: f64) -> f64 {
    let nr = p("night_radius");
    if nr > 0.0 && is_night() {
        r.min(nr)
    } else {
        r
    }
}

/// радиус поиска для задачи: за рудой можно уйти дальше, чем за деревом
fn gather_area(st: &State, pos: Vec3, need: Need) -> (Vec3, f64) {
    let (anc, radius) = anchor(st, pos);
    let r = if need == Need::Logs { radius.max(p("logs_area")) } else { radius.max(p("ore_area")) };
    (anc, night_cap(r))
}

/// в зоне добычи. без xray (flat) руду копают на выбранной под неё глубине, и зона меряется по горизонтали:
/// иначе алмазы на -58 под базой на поверхности всегда дальше любого радиуса
fn in_area(flat: bool, bp: BlockPos, anc: Vec3, r: f64) -> bool {
    let c = bp.center();
    if flat {
        (c.x - anc.x).hypot(c.z - anc.z) <= r
    } else {
        c.distance_to(&anc) <= r
    }
}

/// верх столбца: первый сверху твёрдый блок, не листва, не бревно и не жидкость. None: столбец не прогружен
fn ground_y(w: &Instance, x: i32, z: i32) -> Option<i32> {
    for y in (-64..320).rev() {
        let s = w.get_block_state(&BlockPos::new(x, y, z))?;
        let b = Block::from(s);
        if s.is_air() || watery(s) || b == Block::Lava || LOGS.contains(&b) || format!("{b:?}").ends_with("Leaves") {
            continue;
        }
        return Some(y);
    }
    None
}

/// высота пола штолен под руду по генерации 1.18+: алмазы треугольником с пиком ниже бедрока (чем глубже, тем больше),
/// подземное железо треугольником -24..56 с пиком на 16, уголь треугольником 0..192 с пиком на 96.
/// не выше 8 блоков под поверхностью: штольня идёт в камне, а не по склону
fn strip_y(bot: &Client, need: Need, at: Vec3) -> i32 {
    let want = match need {
        Need::Diamond => p("strip_y_diamond"),
        Need::Iron => p("strip_y_iron"),
        _ => p("strip_y_coal"),
    } as i32;
    let ground = {
        let world = bot.world();
        let w = world.read();
        ground_y(&w, at.x.floor() as i32, at.z.floor() as i32).unwrap_or(at.y.floor() as i32)
    };
    want.min(ground - 8).max(-59)
}

/// руды не видно: следующий угол змейки штолен (Strip). сетка от якоря команды, у каждого бота своя четверть
fn strip_next(bot: &Client, st: &State, need: Need, pos: Vec3) {
    let sh = shared();
    let (anc, radius) = anchor(st, pos);
    // без night_cap: ночью участки не должны выпадать из обхода навсегда
    let radius = radius.max(p("ore_area"));
    let flat = |b: BlockPos, p: Vec3| (b.x as f64 + 0.5 - p.x).hypot(b.z as f64 + 0.5 - p.z);
    // своя сетка: якорь на месте (база) или бот у своего угла, и тот в зоне (одиночка, у него якорь он сам)
    let keep = st.mem.lock().strips.get(&need).is_some_and(|s| {
        flat(s.origin, anc) <= 24.0 || (flat(s.target(), pos) <= 96.0 && flat(s.target(), anc) <= radius)
    });
    if !keep {
        // старая сетка далеко (смерть, телепорт, бот-одиночка ушёл): размечаем новую там, где якорь сейчас
        let y = strip_y(bot, need, anc);
        let groups = sh.bot_names.len().div_ceil(4).max(1) as u32;
        let patch0 = (st.idx / 4) as u32 % groups;
        let s = Strip {
            origin: BlockPos::new(anc.x.floor() as i32, y, anc.z.floor() as i32),
            dir: st.idx % 4,
            patch: patch0,
            corner: 0,
            patch0,
            stride: groups,
            best: f64::MAX,
            best_at: Instant::now(),
            tries: 0,
        };
        tracing::info!("{}: штольни под {need:?} на y {y} от {:?}, сторона {:?}", bot.username(), s.origin, STRIP_DIRS[s.dir]);
        st.mem.lock().strips.insert(need, s);
    }
    let target = {
        let mut m = st.mem.lock();
        let s = m.strips.get_mut(&need).expect("strip set above");
        // участок вне зоны: следующий. зона пройдена вся: та же сетка на 4 блока выше, из старых штолен туда не видно
        let mut skipped = 0;
        while flat(s.center(), anc) > radius {
            s.next_patch();
            skipped += 1;
            if skipped % 64 == 0 {
                s.origin.y += 4;
                s.patch = s.patch0;
                tracing::info!("{}: участки под {need:?} кончились, штольни выше, y {}", bot.username(), s.origin.y);
            }
            if skipped >= 256 {
                break;
            }
        }
        s.tries += 1;
        // два захода подряд без продвижения (лава, вода, бедрок, застревание): угол пропустить
        if s.tries > 2 {
            tracing::info!("{}: к углу штольни {:?} не пробиться, следующий", bot.username(), s.target());
            s.advance();
            s.tries = 1;
        }
        s.best = pos.distance_to(&s.target().center());
        s.best_at = Instant::now();
        s.target()
    };
    set_task(bot, st, TaskKind::Strip(need, target), target.center(), 0.5);
}

/// взять ближайшее дерево или жилу целиком: заявка на все соседние блоки того же вида
fn claim_cluster(st: &State, me: &str, need: Need, pos: Vec3, limit: usize) -> Option<BlockPos> {
    let sh = shared();
    let (anc, radius) = gather_area(st, pos, need);
    let zones = sh.dir.read().avoid.clone();
    let now = Instant::now();
    let flat = !sh.xray_allowed();
    let mut cluster = {
        let mut wm = sh.world.write();
        let ok = |bp: &BlockPos, r: &Res| {
            need.matches(r)
                && r.claimed_by.is_none()
                && r.blocked_until.is_none_or(|b| b < now)
                && in_area(flat, *bp, anc, radius)
                && !zones.iter().any(|(z, zr)| bp.center().distance_to(z) < *zr)
        };
        let seed = wm
            .resources
            .iter()
            .filter(|(bp, r)| ok(bp, r))
            .map(|(bp, r)| (*bp, r.value as f64 / (1.0 + bp.center().distance_to(&pos) / 16.0)))
            .max_by(|a, b| a.1.total_cmp(&b.1))?
            .0;
        let mut cluster = vec![seed];
        let mut i = 0;
        while i < cluster.len() && cluster.len() < limit {
            let c = cluster[i];
            let near: Vec<BlockPos> = wm
                .resources
                .iter()
                .filter(|(bp, r)| ok(bp, r) && !cluster.contains(bp))
                .filter(|(bp, _)| (bp.x - c.x).abs() <= 2 && (bp.y - c.y).abs() <= 2 && (bp.z - c.z).abs() <= 2)
                .map(|(bp, _)| *bp)
                .collect();
            cluster.extend(near);
            i += 1;
        }
        cluster.truncate(limit);
        for bp in &cluster {
            if let Some(r) = wm.resources.get_mut(bp) {
                r.claimed_by = Some(me.to_string());
            }
        }
        cluster
    };
    // снизу вверх: срубив нижнее бревно, бот встаёт на его место и достаёт верхние
    let seed = cluster[0];
    cluster.sort_by_key(|b| (b.y, (b.x - seed.x).abs() + (b.z - seed.z).abs()));
    let first = cluster.remove(0);
    if let Some(j) = st.mem.lock().job.as_mut() {
        j.queue = cluster.into();
    }
    Some(first)
}

/// ближайший открытый камень: несколько блоков рядом друг с другом
fn claim_stone(bot: &Client, st: &State, limit: usize) -> Option<BlockPos> {
    let pos = bot.position();
    let states = STONE_STATES.get_or_init(|| states(&STONES));
    let mut found: Vec<BlockPos> = {
        let world = bot.world();
        let w = world.read();
        w.find_blocks(pos, states).take(256).filter(|bp| exposed(&w, *bp)).take(64).collect()
    };
    found.sort_by(|a, b| a.center().distance_to(&pos).total_cmp(&b.center().distance_to(&pos)));
    let first = *found.first()?;
    let rest: VecDeque<BlockPos> = found
        .into_iter()
        .skip(1)
        .filter(|b| b.center().distance_to(&first.center()) <= 4.0)
        .take(limit.saturating_sub(1))
        .collect();
    if let Some(j) = st.mem.lock().job.as_mut() {
        j.queue = rest;
    }
    Some(first)
}

/// нужное по задаче уже известно: разведку можно бросать
fn target_known(bot: &Client, st: &State, need: Need, pos: Vec3) -> bool {
    match need {
        Need::Food => find_animal(bot, None).is_some(),
        Need::Stone => false,
        _ => {
            let sh = shared();
            let (anc, radius) = gather_area(st, pos, need);
            let now = Instant::now();
            let flat = !sh.xray_allowed();
            sh.world.read().resources.iter().any(|(bp, r)| {
                need.matches(r) && r.claimed_by.is_none() && r.blocked_until.is_none_or(|b| b < now) && in_area(flat, *bp, anc, radius)
            })
        }
    }
}

fn forage(bot: &Client, st: &State, pos: Vec3) {
    // рядом пусто: идти к ближайшему зверю, которого видел кто-то из роя, а не в случайную сторону
    match find_animal(bot, None).or_else(|| find_animal_r(bot, None, 256.0)) {
        Some((id, p)) => {
            st.mem.lock().prey = Some(id);
            set_task(bot, st, TaskKind::Forage(id), p, 1.5);
        }
        None => {
            // у базы зверей уже выбили: искать дальше. звери живут на поверхности: из пещеры искать наверху
            let (anc, _) = anchor(st, pos);
            let near = p("forage_near");
            let far = p("forage_far").max(near + 1.0);
            let r = night_cap(rand::thread_rng().gen_range(near..far));
            match surface_point(bot, anc, r) {
                Some(t) => set_task(bot, st, TaskKind::Goto, t, 4.0),
                None => explore(bot, st, anc, r),
            }
        }
    }
}

fn look_around(bot: &Client, t: u64) {
    let a = (t as f64) * 0.35;
    let p = bot.eye_position();
    let mut b = bot.clone();
    b.look_at(Vec3::new(p.x + a.cos() * 8.0, p.y, p.z + a.sin() * 8.0));
}

fn set_busy(st: &State, t: u64, on: bool) {
    let mut m = st.mem.lock();
    m.busy = on;
    m.busy_since = t;
}

async fn eat_now(bot: &Client, st: &State, t: u64, golden: bool) {
    {
        let mut m = st.mem.lock();
        m.busy = true;
        m.busy_since = t;
        m.eating_until = t + 45;
    }
    if let Some(name) = inv::eat(bot, golden).await {
        metrics::with(&bot.username(), |m, _| m.eaten += 1);
        tracing::info!("{} съел {name}", bot.username());
    }
    set_busy(st, t, false);
}

async fn think(bot: Client, st: State, me: String, t: u64) {
    if !inv::alive(&bot) {
        return;
    }
    if crate::shared::HOLD_UNTIL.get().is_some_and(|d| Instant::now() < *d) && !st.mem.lock().tp_seen {
        return;
    }
    let sh = shared();
    {
        let mut m = st.mem.lock();
        if m.home.is_none() {
            m.home = Some(bot.position());
        }
        if m.surfacing {
            return;
        }
        if m.busy {
            // тики обрабатываются параллельно: t может оказаться старше busy_since
            if t.saturating_sub(m.busy_since) < 1200 {
                return;
            }
            m.busy = false;
        }
    }
    let pos = bot.position();
    let health = bot.health();
    let role = sh.dir.read().roles.get(&me).cloned().unwrap_or_default();
    let (food_points, has_golden) = {
        let m = st.mem.lock();
        (m.food_points, m.has_golden)
    };

    // 0. опасный звук рядом (взрыв, tnt, крипер): бежать немедленно
    let panic = {
        let mut m = st.mem.lock();
        match m.panic {
            Some((p, until)) if t < until => Some(p),
            Some(_) => {
                m.panic = None;
                None
            }
            None => None,
        }
    };
    if let Some(src) = panic {
        flee_from(&bot, &st, &me, pos, src, 16.0);
        return;
    }

    // 1а. враг рядом и здоровья хватает: дуэль по своей инициативе. сильнее приказа координатора избегать:
    // pvp_engage_r по умолчанию 0, так что в основном рое решает координатор
    let er = p("pvp_engage_r");
    let foe = if er > 0.0 && !matches!(role, Role::Hunt(_)) { nearest_enemy_player(pos, er) } else { None };
    match foe {
        Some((name, epos)) if (health as f64) >= p("pvp_attack_hp") && (health as f64) >= p("pvp_flee_hp") => {
            st.mem.lock().duel = Some(name);
            engage_at(&bot, &st, &me, epos);
            return;
        }
        _ => st.mem.lock().duel = None,
    }

    // 1. угроза или зона, которую надо покинуть
    if !matches!(role, Role::Hunt(_) | Role::Reinforce(_)) {
        if let Some(th) = nearest_threat(pos, health) {
            st.mem.lock().duel = None;
            flee_from(&bot, &st, &me, pos, th, p("pvp_retreat_dist"));
            return;
        }
    }


    // 1б. мобы: от крипера отойти, с малым здоровьем уйти, остальных бить первым
    let mobs = hostile_mobs(&bot, p("ranged_engage").max(16.0) + 2.0);
    let nearest = |pred: &dyn Fn(MobKind) -> bool, r: f64| {
        mobs.iter()
            .filter(|m| pred(m.kind) && m.pos.distance_to(&pos) < r)
            .min_by(|a, b| a.pos.distance_to(&pos).total_cmp(&b.pos.distance_to(&pos)))
            .copied()
    };
    if let Some(c) = nearest(&|k| k == MobKind::Creeper, p("creeper_flee")) {
        flee_from(&bot, &st, &me, pos, c.pos, p("creeper_flee") + 8.0);
        return;
    }
    if (health as f64) < p("flee_hp") {
        if let Some(m) = nearest(&|k| k != MobKind::Creeper, 10.0) {
            flee_from(&bot, &st, &me, pos, m.pos, p("flee_dist"));
            return;
        }
    } else if let Some(m) = nearest(&|k| k == MobKind::Melee, p("melee_engage")).or_else(|| nearest(&|k| k == MobKind::Ranged, p("ranged_engage"))) {
        engage_mob(&bot, &st, &me, m);
        return;
    }

    // 2. бой рядом: оружие в руку, золотое яблоко на низком здоровье; иначе быт
    let task_kind = st.mem.lock().task.as_ref().map(|t| t.kind.clone());
    let prey_close = matches!(st.mem.lock().task, Some(Task { kind: TaskKind::Forage(_), target, .. }) if target.distance_to(&pos) < 8.0);
    let fighting = enemy_near(pos, 12.0) || prey_close || nearest(&|_| true, 10.0).is_some();
    if fighting {
        // броня в бою важнее всего остального: надеть сразу, а не ждать затишья
        if inv::equip_armor(&bot).await {
            return;
        }
        inv::select_weapon(&bot);
        if (health as f64) < p("golden_hp") && has_golden {
            eat_now(&bot, &st, t, true).await;
            return;
        }
        let safe = nearest_enemy_player(pos, p("pvp_eat_safe")).is_none();
        if (health as f64) < p("pvp_eat_hp") && food_points > 0 && safe && bot.hunger().food < 20 {
            eat_now(&bot, &st, t, false).await;
            return;
        }
    } else {
        let due = st.mem.lock().upkeep_next <= t;
        if due {
            st.mem.lock().upkeep_next = t + 20;
            let food = bot.hunger().food;
            if food_points > 0 && (food as f64 <= p("eat_hunger") || ((health as f64) < p("eat_hp") && food < 20)) {
                eat_now(&bot, &st, t, false).await;
                return;
            }
            set_busy(&st, t, true);
            let did = upkeep::run(&bot, food_points < 10).await;
            set_busy(&st, t, false);
            if did {
                // крафт мог остановить движение: продолжить путь к текущей цели
                let cur = st.mem.lock().task.clone();
                if let Some(c) = cur {
                    travel(&bot, &st, &c.kind, c.target, c.radius);
                }
                return;
            }
        }
        if !matches!(role, Role::Hunt(_) | Role::Reinforce(_)) && task_kind.is_none() {
            if let Some((id, p)) = nearest_drop(&bot, &st, t) {
                st.mem.lock().tried_pickup.insert(id, t);
                set_task(&bot, &st, TaskKind::Pickup(id), p, 1.0);
                return;
            }
        }
    }

    // 3. текущая задача
    let task = st.mem.lock().task.clone();
    if let Some(task) = task {
        if !fits(&role, &task.kind) {
            if matches!(task.kind, TaskKind::Collect(_)) {
                release_claims(&me, &st);
            }
            st.mem.lock().task = None;
            bot.stop_pathfinding();
        } else {
            match &task.kind {
                TaskKind::Collect(bp) => {
                    let bp = *bp;
                    let c = bp.center();
                    if bot.eye_position().distance_to(&c) <= 4.5 {
                        let state = bot.world().read().get_block_state(&bp);
                        let Some(s) = state.filter(|s| minable(*s)) else {
                            // руды на месте нет. воздух или жидкость: её выкопали (часто пасфайндер другого бота
                            // по пути) или взорвали. фейк выдаёт себя тем, что на месте руды обычный камень
                            let res = sh.world.write().resources.remove(&bp);
                            let rock = state.is_some_and(|s| !s.is_air() && !matches!(Block::from(s), Block::Water | Block::Lava));
                            if rock && res.is_some_and(|r| r.via_xray && r.kind == ResKind::Ore) {
                                sh.xray.report_fake(&me, bp);
                            }
                            let mut m = st.mem.lock();
                            m.task = None;
                            m.rethink = true;
                            return;
                        };
                        bot.stop_pathfinding();
                        set_busy(&st, t, true);
                        inv::select_tool_for(&bot, s);
                        let mut b = bot.clone();
                        b.look_at(c);
                        if inv::alive(&bot) {
                            let _ = tokio::time::timeout(Duration::from_secs(20), b.mine(bp)).await;
                        }
                        sh.world.write().resources.remove(&bp);
                        // без xray жила открывается по мере копания: соседей видно сразу, а не через 5 с
                        if !sh.xray_allowed() {
                            scan_resources(&bot);
                        }
                        tracing::info!("{me} добыл {:?} {bp:?}", Block::from(s));
                        metrics::with(&me, |m, _| m.mined += 1);
                        let mut m = st.mem.lock();
                        m.busy = false;
                        m.task = None;
                        m.rethink = true;
                        return;
                    }
                    // на дорогу ~3 блока в секунду сверх таймаута, иначе дерево в 100 блоках бросается на полпути
                    if task.started.elapsed().as_secs_f64() > p("collect_timeout") + task.dist0 / 3.0 {
                        block_res(&me, bp);
                        st.mem.lock().task = None;
                    } else {
                        return;
                    }
                }
                TaskKind::Hunt(name) => {
                    let seen = sh.world.read().players.get(name).cloned();
                    match seen.filter(|s| s.at.elapsed() < Duration::from_secs(20)) {
                        Some(s) => {
                            if s.pos.distance_to(&task.target) > 2.0 {
                                set_task(&bot, &st, TaskKind::Hunt(name.clone()), s.pos, 1.5);
                            }
                            if s.pos.distance_to(&pos) < 6.0 {
                                let mut b = bot.clone();
                                b.look_at(Vec3::new(s.pos.x, s.pos.y + 1.5, s.pos.z));
                            }
                            return;
                        }
                        None => st.mem.lock().task = None,
                    }
                }
                TaskKind::Forage(id) => match find_animal(&bot, Some(*id)) {
                    Some((_, p)) => {
                        if p.distance_to(&task.target) > 2.0 {
                            set_task(&bot, &st, TaskKind::Forage(*id), p, 1.5);
                        }
                        if p.distance_to(&pos) < 5.0 {
                            let mut b = bot.clone();
                            b.look_at(animal_center(p));
                        }
                        return;
                    }
                    None => {
                        let near = task.target.distance_to(&pos) < 6.0;
                        let mut m = st.mem.lock();
                        m.task = None;
                        m.prey = None;
                        if near {
                            tracing::info!("{me} добыл животное");
                            metrics::with(&me, |m, _| m.animals += 1);
                        }
                        // сначала подобрать мясо, потом следующая добыча
                        m.rethink = true;
                        return;
                    }
                },
                TaskKind::Investigate(bp) | TaskKind::Reinforce(bp) => {
                    let c = bp.center();
                    if pos.distance_to(&c) > 6.0 && task.started.elapsed() < Duration::from_secs(60) {
                        return;
                    }
                    // на месте: осмотреться; если никого не видно, контакт закрыт
                    look_around(&bot, t);
                    if !enemy_near(pos, 16.0) {
                        sh.ears.lock().resolve_near(c, 12.0);
                    }
                    st.mem.lock().task = None;
                    return;
                }
                TaskKind::Pickup(id) => match item_pos(&bot, *id) {
                    // предмет падает или катится: идём за ним, пока не исчез (подобрали)
                    Some(p) if task.started.elapsed() < Duration::from_secs(8) => {
                        if p.distance_to(&task.target) > 0.7 {
                            if let Some(tk) = st.mem.lock().task.as_mut() {
                                tk.target = p;
                            }
                            bot.goto(RadiusGoal { pos: p, radius: 1.0 });
                        }
                        return;
                    }
                    _ => {
                        let mut m = st.mem.lock();
                        m.task = None;
                        m.rethink = true;
                        return;
                    }
                },
                TaskKind::Strip(need, c) => {
                    let (need, c) = (*need, *c);
                    let here = BlockPos::from(pos);
                    let arrived = (here.x - c.x).abs() + (here.z - c.z).abs() <= 1 && (here.y - c.y).abs() <= 1;
                    let d = pos.distance_to(&c.center());
                    let mut stalled = false;
                    {
                        let mut m = st.mem.lock();
                        let moved = m.strips.get_mut(&need).is_some_and(|s| {
                            if arrived {
                                s.advance();
                                true
                            } else if d < s.best - 1.0 {
                                s.best = d;
                                s.best_at = Instant::now();
                                s.tries = 0;
                                true
                            } else {
                                // 20 с ни на блок ближе: тупик (лава, вода), заход окончен
                                stalled = s.best_at.elapsed() > Duration::from_secs(20);
                                false
                            }
                        });
                        // штольня продвигается: задача жива, хоть руды пока и нет (job_giveup считает только добычу)
                        if moved {
                            if let Some(j) = m.job.as_mut() {
                                j.moved_at = Instant::now();
                            }
                        }
                    }
                    // в стене показалась нужная руда: сначала она, потом дальше по штольне
                    let found = target_known(&bot, &st, need, pos);
                    let late = task.started.elapsed().as_secs_f64() > 30.0 + task.dist0 * 3.0;
                    if !arrived && !found && !late && !stalled {
                        // шаг пройден: следующий (маршрут по графу ведёт follow_waypoints)
                        let idle = bot.get_component::<azalea::pathfinder::Pathfinder>().is_some_and(|p| p.goal.is_none() && !p.is_calculating);
                        if idle && st.mem.lock().waypoints.is_empty() {
                            strip_goto(&bot, c);
                        }
                        return;
                    }
                    st.mem.lock().task = None;
                }
                TaskKind::Goto | TaskKind::Flee => {
                    let flee = matches!(task.kind, TaskKind::Flee);
                    let limit = if flee { 10 } else { 60 };
                    let arrived = pos.distance_to(&task.target) <= 4.0 || task.started.elapsed() >= Duration::from_secs(limit);
                    // разведка ради ресурса: как только нужное нашлось, идём к нему
                    let found = !flee && matches!(&role, Role::Gather(j) if target_known(&bot, &st, j.need, pos));
                    if !arrived && !found {
                        return;
                    }
                    st.mem.lock().task = None;
                }
            }
        }
    }

    // 4. новая задача по роли
    match role {
        Role::Gather(job) => {
            // новая задача от координатора: прогресс с нуля, старые заявки отпускаем
            let fresh = st.mem.lock().job.as_ref().is_none_or(|j| j.id != job.id);
            if fresh {
                release_claims(&me, &st);
                let last = upkeep::have(job.need, &View::of(&bot));
                st.mem.lock().job = Some(JobRun {
                    id: job.id,
                    need: job.need,
                    amount: job.amount,
                    progress: 0,
                    last,
                    announced: false,
                    moved_at: Instant::now(),
                    gave_up: false,
                    queue: VecDeque::new(),
                });
                tracing::info!("{me}: задача #{} добыть {} {:?}", job.id, job.amount, job.need);
            }
            let (done, remaining) = {
                let m = st.mem.lock();
                let j = m.job.as_ref().expect("job set above");
                (j.progress >= j.amount || j.gave_up, j.amount.saturating_sub(j.progress))
            };
            // без xray руду не найти прогулкой по поверхности: её копают штольнями
            let strip = !sh.xray_allowed();
            if done {
                // ждём следующую задачу рядом со своими
                let (anc, _) = anchor(&st, pos);
                if pos.distance_to(&anc) > 16.0 {
                    set_task(&bot, &st, TaskKind::Goto, anc, 4.0);
                }
                return;
            }
            // ночь: вернуться к своим, если ушёл дальше разрешённого
            let nr = p("night_radius");
            if nr > 0.0 && is_night() {
                let (anc, _) = anchor(&st, pos);
                // в штольне ночь не страшнее дня: под якорем значит у якоря
                let d = if strip && job.need.is_ore() { (pos.x - anc.x).hypot(pos.z - anc.z) } else { pos.distance_to(&anc) };
                if d > nr {
                    release_claims(&me, &st);
                    set_task(&bot, &st, TaskKind::Goto, anc, 4.0);
                    return;
                }
            }
            if job.need == Need::Food {
                forage(&bot, &st, pos);
                return;
            }
            // следующий блок того же дерева или жилы, без повторного поиска
            let next = loop {
                let q = st.mem.lock().job.as_mut().and_then(|j| j.queue.pop_front());
                match q {
                    Some(bp) if near_fluid(&bot, bp) => block_res(&me, bp),
                    Some(bp) if valid_target(&bot, bp) => break Some(bp),
                    Some(bp) => {
                        unclaim(&me, bp);
                        shared().world.write().resources.remove(&bp);
                    }
                    None => break None,
                }
            };
            let limit = (remaining as usize + p("claim_extra") as usize).clamp(4, 24);
            let next = next.or_else(|| match job.need {
                Need::Stone => claim_stone(&bot, &st, limit),
                n => claim_cluster(&st, &me, n, pos, limit),
            });
            match next {
                Some(bp) if near_fluid(&bot, bp) => {
                    block_res(&me, bp);
                    st.mem.lock().rethink = true;
                }
                Some(bp) => set_task(&bot, &st, TaskKind::Collect(bp), bp.center(), 3.0),
                None if strip && job.need.is_ore() => strip_next(&bot, &st, job.need, pos),
                None => {
                    let (anc, _) = gather_area(&st, pos, job.need);
                    explore(&bot, &st, anc, night_cap(p("explore_r")));
                }
            }
        }
        Role::Guard => {
            let (anc, _) = anchor(&st, pos);
            if pos.distance_to(&anc) > 8.0 {
                set_task(&bot, &st, TaskKind::Goto, anc, 4.0);
            }
        }
        Role::Scout => {
            if let Some(&r) = crate::shared::FFA.get() {
                let home = st.mem.lock().home.unwrap_or(pos);
                let mut rng = rand::thread_rng();
                let (a, d) = (rng.gen_range(0.0..std::f64::consts::TAU), r * rng.gen::<f64>().sqrt());
                set_task(&bot, &st, TaskKind::Goto, Vec3::new(home.x + a.cos() * d, home.y, home.z + a.sin() * d), 2.0);
            } else {
                // разведка по поверхности: из пещеры explore водил бы по пещере
                let (anc, _) = anchor(&st, pos);
                match surface_point(&bot, anc, 96.0) {
                    Some(t) => set_task(&bot, &st, TaskKind::Goto, t, 4.0),
                    None => explore(&bot, &st, anc, 96.0),
                }
            }
        }
        Role::Hunt(name) => {
            let seen = sh.world.read().players.get(&name).cloned();
            if let Some(s) = seen.filter(|s| s.at.elapsed() < Duration::from_secs(20)) {
                set_task(&bot, &st, TaskKind::Hunt(name), s.pos, 1.5);
            }
        }
        Role::Investigate(bp) => set_task(&bot, &st, TaskKind::Investigate(bp), bp.center(), 3.0),
        Role::Reinforce(bp) => set_task(&bot, &st, TaskKind::Reinforce(bp), bp.center(), 3.0),
        Role::Idle => {}
    }
}

fn on_death(bot: &Client, st: &State, cause: Option<String>) {
    let task = {
        let mut m = st.mem.lock();
        if m.dead {
            drop(m);
            // azalea шлёт смерть дважды: по здоровью (без причины), потом пакетом с сообщением. причину дописываем
            if let Some(c) = cause.filter(|c| !c.is_empty()) {
                metrics::with(&bot.username(), |mm, _| {
                    if let Some(d) = mm.deaths.last_mut().filter(|d| d.cause.is_empty()) {
                        d.cause = c;
                    }
                });
            }
            return;
        }
        m.dead = true;
        m.task.as_ref().map_or("none".to_string(), |t| format!("{:?}", t.kind))
    };
    let sh = shared();
    let me = bot.username();
    let pos = bot.position();
    {
        let armor = sh.bots.read().get(&me).map_or(0, |b| b.armor);
        let underwater = underwater(bot);
        let mobs_near = hostile_mobs(bot, 8.0).len() as u32;
        let hunger = bot.hunger().food;
        let cause = cause.unwrap_or_default();
        metrics::with(&me, |m, t| {
            let hp_before = m.hp_prev;
            m.deaths.push(metrics::Death { t, cause, night: is_night(), hp_before, hunger, armor, task, y: pos.y as i32, underwater, mobs_near });
        });
    }
    {
        let mut w = sh.world.write();
        w.deaths.push_back((pos, Instant::now()));
        while w.deaths.len() > 128 {
            w.deaths.pop_front();
        }
        for r in w.resources.values_mut() {
            if r.claimed_by.as_deref() == Some(me.as_str()) {
                r.claimed_by = None;
            }
        }
    }
    if let Some(b) = sh.bots.write().get_mut(&me) {
        b.alive = false;
    }
    let mut m = st.mem.lock();
    m.task = None;
    m.waypoints.clear();
    m.busy = false;
    m.prey = None;
    m.panic = None;
    tracing::warn!("{me} погиб на {pos:?}");
}

/// игрок по id сущности: позиция и ник
fn player_info(bot: &Client, id: u32) -> Option<(Vec3, Option<String>)> {
    let inst = bot.component::<InstanceName>();
    let (pos, uuid) = {
        let mut ecs = bot.ecs.lock();
        let mut q = ecs.query_filtered::<(&MinecraftEntityId, &Position, &EntityUuid, &InstanceName), With<Player>>();
        q.iter(&ecs).find(|(eid, _, _, i)| eid.0 == id && **i == inst).map(|(_, p, u, _)| (**p, **u))
    }?;
    let name = bot.tab_list().get(&uuid).map(|i| i.profile.name.clone());
    Some((pos, name))
}

/// слух: звуки, разрушение блоков другими игроками (level event 2001), взрывы, урон по игрокам
fn on_packet(bot: &Client, st: &State, p: &ClientboundGamePacket) {
    if let ClientboundGamePacket::SetTime(t) = p {
        // 1.21.1: отрицательное время значит, что смена суток выключена
        DAY_TIME.store((t.day_time as i64).abs(), std::sync::atomic::Ordering::Relaxed);
        return;
    }
    let mut trusted = false;
    let (src, kind) = match p {
        // звук урона в 1.21 клиент играет сам по этому пакету, отдельного Sound нет
        ClientboundGamePacket::DamageEvent(e) => {
            let sh = shared();
            let Some((vpos, vname)) = player_info(bot, e.entity_id) else { return };
            let ours = |n: &Option<String>| n.as_deref().is_some_and(|n| sh.is_ours(n));
            match e.source_cause_id.0.and_then(|id| player_info(bot, id)) {
                // бьём мы: координатор и так знает
                Some((_, a)) if ours(&a) => return,
                // чужой бьёт кого-то, в том числе нашего: источник шума атакующий
                Some((apos, _)) => {
                    trusted = true;
                    (apos, SoundKind::Combat)
                }
                // моб, падение, огонь: интересно только про чужих
                None if ours(&vname) => return,
                None => (vpos, SoundKind::Combat),
            }
        }
        ClientboundGamePacket::Sound(s) => {
            // в 1.21.1 звук приходит как Holder (id+1), а azalea читает его как голый id
            let raw = azalea::registry::Registry::to_u32(&s.sound);
            let Some(real) = raw.checked_sub(1).and_then(<azalea::registry::SoundEvent as azalea::registry::Registry>::from_u32) else { return };
            let name = real.to_string();
            tracing::trace!("{} звук {name} {:?}", bot.username(), s.source);
            let Some(k) = hearing::classify(&name, s.source) else { return };
            (Vec3::new(s.x as f64 / 8.0, s.y as f64 / 8.0, s.z as f64 / 8.0), k)
        }
        ClientboundGamePacket::LevelEvent(e) if e.event_type == 2001 => (e.pos.center(), SoundKind::Mining),
        ClientboundGamePacket::Explode(e) => (Vec3::new(e.x, e.y, e.z), SoundKind::Danger),
        _ => return,
    };
    // эти два события сервер шлёт далеко, а клиент проигрывает их звук максимум на 16 блоков.
    // Без читов слышим только то, что услышал бы человек
    let local = matches!(p, ClientboundGamePacket::DamageEvent(_) | ClientboundGamePacket::LevelEvent(_));
    if local && shared().level == Level::None && bot.eye_position().distance_to(&src) > 16.0 {
        return;
    }
    if let Some(danger) = hearing::hear(&bot.username(), bot.eye_position(), src, kind, trusted) {
        let mut m = st.mem.lock();
        let until = m.tick + 60;
        m.panic = Some((danger, until));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn strip_patches_are_neighbours() {
        for n in 0..200 {
            let (a, b) = (Strip::cell(n), Strip::cell(n + 1));
            assert!((a.0 - b.0).abs() <= 1 && (a.1 - b.1).abs() <= 1, "{n}: {a:?} -> {b:?}");
            assert!(a.0 >= 0 && a.1 >= 0);
        }
        let all: HashSet<(i32, i32)> = (0..55).map(Strip::cell).collect();
        assert_eq!(all.len(), 55, "участки не повторяются");
    }

    #[test]
    fn strip_corners_snake() {
        let mut s = Strip { origin: BlockPos::new(0, -58, 0), dir: 0, patch: 0, corner: 0, patch0: 0, stride: 1, best: f64::MAX, best_at: Instant::now(), tries: 0 };
        let (len, gap, legs) = Strip::dims();
        let mut prev = s.target();
        assert_eq!(prev, BlockPos::new(0, -58, 0));
        for k in 1..2 * legs as u32 {
            s.advance();
            let c = s.target();
            // штольня по x на всю длину, сдвиг по z на шаг
            if k % 2 == 1 {
                assert_eq!(((c.x - prev.x).abs(), c.z - prev.z), (len, 0), "угол {k}");
            } else {
                assert_eq!((c.x - prev.x, c.z - prev.z), (0, gap), "угол {k}");
            }
            assert_eq!(c.y, -58);
            prev = c;
        }
        s.advance();
        assert_eq!((s.patch, s.corner), (1, 0));
    }
}
