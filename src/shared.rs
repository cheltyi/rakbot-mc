use crate::nav::Nav;
use azalea::{BlockPos, Vec3};
use parking_lot::{Mutex, RwLock};
use std::collections::{HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

#[derive(Clone, Copy, Debug, PartialEq, Eq, clap::ValueEnum, serde::Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Level {
    /// только то, что бот видит или слышит сам (плюс общая связь)
    None,
    /// legit без xray: esp и слух как у legit, а руду бот видит только глазами и ищет штольнями
    Esp,
    /// всё, что прогрузил сервер: esp, xray
    Legit,
    /// legit + killaura
    Rage,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Org {
    Base,
    Squads,
    #[default]
    Solo,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Posture {
    #[default]
    Economy,
    Defend,
    Hunt,
    Evade,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Engage {
    Attack,
    Avoid,
    Ignore,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum Role {
    #[default]
    Idle,
    /// добыча с объёмом: «добудь N бревен / железа / еды»
    Gather(Job),
    Guard,
    Scout,
    Hunt(String),
    /// проверить источник звука
    Investigate(BlockPos),
    /// помочь своим там, где слышен бой
    Reinforce(BlockPos),
}

/// что добывать
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, serde::Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Need {
    Logs,
    Stone,
    Coal,
    Iron,
    Diamond,
    /// мясо, в очках сытости
    Food,
}

impl Need {
    pub fn matches(self, r: &Res) -> bool {
        use azalea::registry::Block as B;
        match self {
            Need::Logs => r.kind == ResKind::Log,
            Need::Coal => matches!(r.block, B::CoalOre | B::DeepslateCoalOre),
            Need::Iron => matches!(r.block, B::IronOre | B::DeepslateIronOre),
            Need::Diamond => matches!(r.block, B::DiamondOre | B::DeepslateDiamondOre),
            Need::Stone | Need::Food => false,
        }
    }

    /// руда в толще камня: без xray её ищут штольнями
    pub fn is_ore(self) -> bool {
        matches!(self, Need::Coal | Need::Iron | Need::Diamond)
    }

    /// минимальный уровень кирки: 1 деревянная, 2 каменная, 3 железная
    pub fn pick_needed(self) -> u32 {
        match self {
            Need::Logs | Need::Food => 0,
            Need::Stone | Need::Coal => 1,
            Need::Iron => 2,
            Need::Diamond => 3,
        }
    }
}

/// задача от координатора. Новый id = новая задача, прогресс с нуля
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Job {
    pub id: u64,
    pub need: Need,
    pub amount: u32,
}

#[derive(Clone, Debug)]
pub struct Sighting {
    pub pos: Vec3,
    pub at: Instant,
    /// креатив или наблюдатель: бить бессмысленно, в расчёт сил не входит
    pub invulnerable: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ResKind {
    Ore,
    Log,
}

#[derive(Clone, Debug)]
pub struct Res {
    pub kind: ResKind,
    pub value: u32,
    pub via_xray: bool,
    pub claimed_by: Option<String>,
    pub block: azalea::registry::Block,
    /// недостижим (не дошли, застряли): не брать до этого момента
    pub blocked_until: Option<Instant>,
}

#[derive(Clone, Debug, Default)]
pub struct BotStatus {
    pub idx: usize,
    pub pos: Vec3,
    pub health: f32,
    pub food: u32,
    pub alive: bool,
    /// сколько голода восстановит еда в инвентаре
    pub food_points: u32,
    /// сумма уровней брони (0..24)
    pub armor: u32,
    pub weapon: u32,
    pub pick: u32,
    /// сколько чего боту не хватает до следующей ступени снаряжения
    pub wants: Vec<(Need, u32)>,
    /// id последней выполненной задачи
    pub job_done: Option<u64>,
    pub job_progress: u32,
    /// самое ценное в инвентаре: для сводки надсмотрщику
    pub loot: Vec<(String, i32)>,
}

#[derive(Default)]
pub struct World {
    pub players: HashMap<String, Sighting>,
    pub resources: HashMap<BlockPos, Res>,
    pub deaths: VecDeque<(Vec3, Instant)>,
}

#[derive(Clone, Debug, Default)]
pub struct Directives {
    pub org: Org,
    pub posture: Posture,
    pub engage: HashMap<String, Engage>,
    pub roles: HashMap<String, Role>,
    pub base: Option<Vec3>,
    /// зоны, которые надо обходить: центр и радиус
    pub avoid: Vec<(Vec3, f64)>,
    pub source: &'static str,
}

/// фейковая руда: если за окно `window` набралось >= threshold несовпадений
/// от >= 2 разных ботов в >= 2 разных регионах, xray выключается навсегда
pub struct XrayGuard {
    disabled: AtomicBool,
    file: PathBuf,
    events: Mutex<VecDeque<(Instant, String, (i32, i32))>>,
    window: Duration,
    threshold: usize,
}

impl XrayGuard {
    pub fn new(dir: &Path, window: Duration, threshold: usize) -> Self {
        let file = dir.join("xray_disabled");
        Self {
            disabled: AtomicBool::new(file.exists()),
            file,
            events: Mutex::new(VecDeque::new()),
            window,
            threshold: threshold.max(2),
        }
    }

    pub fn enabled(&self) -> bool {
        !self.disabled.load(Ordering::Relaxed)
    }

    pub fn report_fake(&self, bot: &str, pos: BlockPos) {
        if !self.enabled() {
            return;
        }
        let now = Instant::now();
        let mut ev = self.events.lock();
        // регион 128x128 блоков
        ev.push_back((now, bot.to_string(), (pos.x >> 7, pos.z >> 7)));
        while ev.front().is_some_and(|e| now.duration_since(e.0) > self.window) {
            ev.pop_front();
        }
        let bots: HashSet<&String> = ev.iter().map(|e| &e.1).collect();
        let regions: HashSet<(i32, i32)> = ev.iter().map(|e| e.2).collect();
        tracing::warn!(
            "fake ore at {pos:?} by {bot}: {} events, {} bots, {} regions in window",
            ev.len(),
            bots.len(),
            regions.len()
        );
        if ev.len() >= self.threshold && bots.len() >= 2 && regions.len() >= 2 {
            self.disabled.store(true, Ordering::Relaxed);
            if let Some(dir) = self.file.parent() {
                let _ = std::fs::create_dir_all(dir);
            }
            let _ = std::fs::write(&self.file, format!("{} fake ores, bots {:?}\n", ev.len(), bots));
            tracing::error!("xray отключён навсегда: руда на сервере фейковая");
        }
    }
}

/// время суток мира из SetTime (тики 0..24000)
pub static DAY_TIME: std::sync::atomic::AtomicI64 = std::sync::atomic::AtomicI64::new(1000);

/// арена с rtp: до телепорта (но не дольше этого момента) бот стоит. иначе он начинает копать у спавна,
/// его кидает за 50 тысяч блоков, и azalea переполняет i32 на квадрате расстояния до старого блока
pub static HOLD_UNTIL: OnceLock<std::time::Instant> = OnceLock::new();

/// арена «все против всех»: координатора нет, бот бродит в этом радиусе от точки появления и туда же отступает
pub static FFA: OnceLock<f64> = OnceLock::new();

pub fn is_night() -> bool {
    let t = DAY_TIME.load(Ordering::Relaxed).rem_euclid(24000);
    (12900..23100).contains(&t)
}

pub struct Shared {
    pub level: Level,
    pub bot_names: HashSet<String>,
    /// префиксы ников союзников: не враги, их шум не наш интерес (вторая команда на арене)
    pub friends: Vec<String>,
    /// где союзников видели в последний раз
    pub friend_pos: RwLock<HashMap<String, (Vec3, Instant)>>,
    pub world: RwLock<World>,
    pub bots: RwLock<HashMap<String, BotStatus>>,
    pub dir: RwLock<Directives>,
    pub nav: Mutex<Nav>,
    pub ears: Mutex<crate::hearing::Ears>,
    pub xray: XrayGuard,
}

impl Shared {
    pub fn new(level: Level, bot_names: HashSet<String>, friends: Vec<String>, xray: XrayGuard) -> Self {
        Self {
            level,
            bot_names,
            friends,
            friend_pos: Default::default(),
            world: Default::default(),
            bots: Default::default(),
            dir: Default::default(),
            nav: Default::default(),
            ears: Default::default(),
            xray,
        }
    }

    /// свой или союзник: не цель и не угроза
    pub fn is_ours(&self, name: &str) -> bool {
        self.bot_names.contains(name) || self.is_friend(name)
    }

    pub fn is_friend(&self, name: &str) -> bool {
        self.friends.iter().any(|p| name.starts_with(p.as_str()))
    }

    pub fn xray_allowed(&self) -> bool {
        matches!(self.level, Level::Legit | Level::Rage) && self.xray.enabled()
    }
}

pub static SHARED: OnceLock<Arc<Shared>> = OnceLock::new();

/// unix-секунда последнего тика любого бота: по ней координатор видит, что ECS azalea умер
pub static LAST_TICK: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

pub fn shared() -> &'static Arc<Shared> {
    SHARED.get().expect("shared state not initialized")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn guard(tag: &str) -> (XrayGuard, PathBuf) {
        let dir = std::env::temp_dir().join(format!("rakbot-test-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        (XrayGuard::new(&dir, Duration::from_secs(60), 3), dir)
    }

    #[test]
    fn one_bot_one_region_is_not_enough() {
        let (g, dir) = guard("a");
        for i in 0..10 {
            g.report_fake("rak0", BlockPos::new(i, 10, 0));
        }
        assert!(g.enabled());
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn several_bots_and_regions_disable_forever() {
        let (g, dir) = guard("b");
        g.report_fake("rak0", BlockPos::new(0, 10, 0));
        g.report_fake("rak1", BlockPos::new(500, 10, 0));
        assert!(g.enabled());
        g.report_fake("rak2", BlockPos::new(-900, 10, 300));
        assert!(!g.enabled());
        // после перезапуска остаётся выключенным
        let g2 = XrayGuard::new(&dir, Duration::from_secs(60), 3);
        assert!(!g2.enabled());
        let _ = std::fs::remove_dir_all(dir);
    }
}
