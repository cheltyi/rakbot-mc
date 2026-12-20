//! надсмотрщик сверху (tools/haiku_coach.py). рой раз в цикл координатора пишет ему сводку в <state>/status.json,
//! он кладёт приказы в <state>/orders.json. Jev остаётся мозгом: приказ задаёт ему доктрину и цели
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::VecDeque;
use std::path::PathBuf;
use std::sync::OnceLock;
use std::time::SystemTime;

pub static DIR: OnceLock<PathBuf> = OnceLock::new();

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Aggression {
    Cautious,
    #[default]
    Normal,
    Aggressive,
}

impl Aggression {
    /// во сколько раз наша сила (квадрат численности) должна превышать их силу, чтобы нападать
    pub fn ratio(self) -> f64 {
        match self {
            Self::Cautious => 3.0,
            Self::Normal => 2.0,
            Self::Aggressive => 1.0,
        }
    }
}

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(default)]
pub struct Orders {
    /// unix-время, до которого приказ в силе: надсмотрщик замолчал, рой вернулся к своему
    pub until: f64,
    pub aggression: Aggression,
    /// economy/defend/hunt/evade поверх Jev; пусто или auto: решает Jev
    pub posture: Option<String>,
    /// gear/materials/food поверх Jev
    pub focus: Option<String>,
    pub targets: Vec<String>,
    pub avoid: Vec<String>,
    /// замысел словами, уходит Jev
    pub intent: String,
}

#[derive(Default)]
struct Book {
    chat: VecDeque<String>,
    kills: VecDeque<Value>,
    deaths: VecDeque<Value>,
    orders: Orders,
    mtime: Option<SystemTime>,
}

fn book() -> &'static Mutex<Book> {
    static B: OnceLock<Mutex<Book>> = OnceLock::new();
    B.get_or_init(Default::default)
}

fn push(q: &mut VecDeque<Value>, v: Value) {
    q.push_back(v);
    while q.len() > 50 {
        q.pop_front();
    }
}

/// строка чата, уже без дублей от разных ботов. системные сообщения о смерти дают счёт убийств и потерь
pub fn on_chat(text: &str, system: bool) {
    let sh = crate::shared::shared();
    let mut b = book().lock();
    b.chat.push_back(text.chars().take(200).collect());
    while b.chat.len() > 40 {
        b.chat.pop_front();
    }
    if !system {
        return;
    }
    let deathish = [" was ", " escape ", " fighting ", " died", " fell", " drowned", " burned", " blew up", " withered", " hit the ", " starved", " suffocated", " experienced kinetic"];
    let Some(cut) = deathish.iter().filter_map(|d| text.find(d)).min() else { return };
    let token = |s: &str| s.split(|c: char| !(c.is_alphanumeric() || c == '_')).filter(|w| !w.is_empty()).map(str::to_string).collect::<Vec<_>>();
    // перед ником бывают клан-теги и префиксы: жертва это последнее слово перед фразой
    let Some(victim) = token(&text[..cut]).pop() else { return };
    let victim = victim.as_str();
    let words = token(&text[cut..]);
    let by = text.split(" by ").nth(1).and_then(|r| r.split(|c: char| !(c.is_alphanumeric() || c == '_')).find(|w| !w.is_empty()));
    let t = crate::metrics::unix().round();
    if sh.bot_names.contains(victim) {
        push(&mut b.deaths, json!({ "t": t, "bot": victim, "by": by, "text": text }));
    } else if let Some(killer) = words.iter().find(|w| sh.bot_names.contains(w.as_str())) {
        tracing::info!("{killer} убил {victim}");
        push(&mut b.kills, json!({ "t": t, "bot": killer, "victim": victim }));
    }
}

/// действующий приказ: файл перечитывается, когда меняется
pub fn orders() -> Orders {
    let Some(dir) = DIR.get() else { return Orders::default() };
    let path = dir.join("orders.json");
    let mt = std::fs::metadata(&path).and_then(|m| m.modified()).ok();
    let mut b = book().lock();
    if mt != b.mtime {
        b.mtime = mt;
        match std::fs::read(&path).ok().map(|r| serde_json::from_slice::<Orders>(&r)) {
            Some(Ok(o)) => {
                tracing::info!("приказ надсмотрщика: {:?} posture={:?} targets={:?} {}", o.aggression, o.posture, o.targets, o.intent);
                b.orders = o;
            }
            Some(Err(e)) => tracing::warn!("orders.json не читается: {e}"),
            None => b.orders = Orders::default(),
        }
    }
    if b.orders.until < crate::metrics::unix() { Orders::default() } else { b.orders.clone() }
}

pub fn write_status(mut v: Value) {
    let Some(dir) = DIR.get() else { return };
    {
        let b = book().lock();
        v["t"] = json!(crate::metrics::unix().round());
        v["kills"] = json!(b.kills);
        v["bot_deaths"] = json!(b.deaths);
        v["chat_last"] = json!(b.chat);
        v["orders_in_effect"] = json!((b.orders.until >= crate::metrics::unix()).then(|| b.orders.clone()));
    }
    let path = dir.join("status.json");
    let tmp = path.with_extension("tmp");
    if let Err(e) = std::fs::write(&tmp, v.to_string()).and_then(|_| std::fs::rename(&tmp, &path)) {
        tracing::warn!("status.json не записался: {e}");
    }
}
