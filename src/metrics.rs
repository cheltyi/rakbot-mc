//! метрики эпизода для арен: что происходило с каждым ботом. пишется в json раз в 3 секунды
use parking_lot::Mutex;
use serde::Serialize;
use std::collections::{BTreeMap, HashMap};
use std::path::PathBuf;
use std::sync::OnceLock;
use std::time::{Duration, Instant};

#[derive(Default, Serialize, Clone, Debug)]
pub struct Death {
    pub t: f64,
    pub cause: String,
    pub night: bool,
    pub hp_before: f32,
    pub hunger: u32,
    pub armor: u32,
    pub task: String,
    pub y: i32,
    pub underwater: bool,
    pub mobs_near: u32,
}

#[derive(Default, Serialize, Clone, Debug)]
pub struct BotM {
    pub deaths: Vec<Death>,
    pub damage_taken: f32,
    pub samples: u32,
    pub hp_sum: f64,
    pub hunger_sum: f64,
    /// выборки с пустой шкалой голода
    pub starving: u32,
    /// выборки со шкалой ниже 7: нельзя бежать
    pub hungry: u32,
    /// выборки без дела
    pub idle: u32,
    pub mined: u32,
    pub animals: u32,
    pub eaten: u32,
    pub jobs_done: u32,
    pub jobs_abandoned: u32,
    /// веха -> секунда эпизода, когда впервые достигнута
    pub milestones: BTreeMap<String, f64>,
    /// [unix-время, x, y, z] раз в 2 секунды
    pub track: Vec<[f64; 4]>,
    #[serde(skip)]
    pub last_hp: Option<f32>,
    #[serde(skip)]
    pub hp_prev: f32,
}

struct Rec {
    start: Instant,
    bots: HashMap<String, BotM>,
    /// что координатор считал источниками звука: {t: unix, list: [...]}
    contacts: Vec<serde_json::Value>,
}

pub fn unix() -> f64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0.0, |d| d.as_secs_f64())
}

pub fn contacts(list: Vec<serde_json::Value>) {
    if let Some(r) = REC.get() {
        r.lock().contacts.push(serde_json::json!({ "t": unix(), "list": list }));
    }
}

static REC: OnceLock<Mutex<Rec>> = OnceLock::new();

pub fn start(path: PathBuf) {
    let _ = REC.set(Mutex::new(Rec { start: Instant::now(), bots: HashMap::new(), contacts: Vec::new() }));
    tokio::spawn(async move {
        loop {
            tokio::time::sleep(Duration::from_secs(3)).await;
            if let Err(e) = flush(&path) {
                tracing::warn!("метрики не записались: {e}");
            }
        }
    });
}

fn flush(path: &PathBuf) -> anyhow::Result<()> {
    let Some(r) = REC.get() else { return Ok(()) };
    let json = {
        let r = r.lock();
        serde_json::to_string(&serde_json::json!({ "elapsed": r.start.elapsed().as_secs_f64(), "bots": r.bots, "contacts": r.contacts }))?
    };
    let tmp = path.with_extension("tmp");
    std::fs::write(&tmp, json)?;
    std::fs::rename(&tmp, path)?;
    Ok(())
}

pub fn with(name: &str, f: impl FnOnce(&mut BotM, f64)) {
    if let Some(r) = REC.get() {
        let mut r = r.lock();
        let t = r.start.elapsed().as_secs_f64();
        f(r.bots.entry(name.to_string()).or_default(), t);
    }
}

/// выборка состояния раз в полсекунды
pub fn sample(name: &str, hp: f32, hunger: u32, idle: bool, reached: &[String], pos: [f64; 3]) {
    with(name, |m, t| {
        let now = unix();
        if m.track.last().is_none_or(|l| now - l[0] >= 2.0) {
            m.track.push([now, pos[0], pos[1], pos[2]]);
        }
        if let Some(l) = m.last_hp {
            if hp < l {
                m.damage_taken += l - hp;
            }
        }
        m.last_hp = Some(hp);
        if hp <= 0.0 {
            return;
        }
        m.hp_prev = hp;
        m.samples += 1;
        m.hp_sum += hp as f64;
        m.hunger_sum += hunger as f64;
        m.starving += (hunger == 0) as u32;
        m.hungry += (hunger < 7) as u32;
        m.idle += idle as u32;
        for r in reached {
            m.milestones.entry(r.clone()).or_insert(t);
        }
    });
}
