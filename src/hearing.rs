//! слух: классификация звуков, пеленги, триангуляция несколькими ботами, акустические контакты
use crate::params::p;
use crate::shared::*;
use azalea::protocol::packets::game::clientbound_sound_packet::SoundSource;
use azalea::Vec3;
use rand::Rng;
use std::collections::{HashSet, VecDeque};
use std::time::{Duration, Instant};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, serde::Serialize)]
#[serde(rename_all = "lowercase")]
pub enum SoundKind {
    /// взрыв, подожжённый tnt, шипящий крипер, молния
    Danger,
    /// удары, урон, щит, тотем
    Combat,
    /// лук, арбалет, трезубец, жемчуг, зелья
    Ranged,
    Footsteps,
    /// кто-то ломает блоки
    Mining,
    /// кто-то ставит блоки
    Building,
    /// сундуки, двери, печи: признак базы
    Container,
    Eating,
    /// прочие звуки игроков
    Activity,
}

impl SoundKind {
    pub fn priority(self) -> u8 {
        match self {
            Self::Danger => 5,
            Self::Combat => 4,
            Self::Ranged => 3,
            Self::Mining | Self::Building | Self::Container => 2,
            Self::Footsteps | Self::Eating => 1,
            Self::Activity => 0,
        }
    }

    fn family(self) -> u8 {
        match self {
            Self::Danger => 0,
            Self::Combat | Self::Ranged => 1,
            _ => 2,
        }
    }

    /// фоновая активность: такую от своих ботов отбрасываем
    pub fn ambient(self) -> bool {
        self.family() == 2
    }
}

pub fn classify(name: &str, source: SoundSource) -> Option<SoundKind> {
    let n = name.strip_prefix("minecraft:").unwrap_or(name);
    let players = matches!(source, SoundSource::Players);
    let k = if n.contains("explode")
        || n == "entity.tnt.primed"
        || n == "entity.creeper.primed"
        || n.contains("lightning_bolt")
        || n == "entity.wither.spawn"
    {
        SoundKind::Danger
    } else if n.starts_with("entity.player.attack")
        || n.starts_with("entity.player.hurt")
        || n == "entity.player.death"
        || n.starts_with("item.shield.")
        || n == "item.totem.use"
    {
        SoundKind::Combat
    } else if n.contains("arrow.shoot")
        || n.contains("crossbow.shoot")
        || n.contains("arrow.hit")
        || n == "item.trident.throw"
        || n == "entity.ender_pearl.throw"
        || n == "entity.splash_potion.throw"
    {
        SoundKind::Ranged
    } else if n.ends_with(".step") && players {
        SoundKind::Footsteps
    } else if n.starts_with("block.") && n.ends_with(".place") {
        SoundKind::Building
    } else if n.starts_with("block.") && n.ends_with(".break") {
        SoundKind::Mining
    } else if n.contains("chest.") || n.contains("barrel.") || n.contains("door.") || n.contains("fence_gate.")
        || n.contains("shulker_box.") || n.contains("furnace.") || n.contains("anvil.") || n.contains("smithing_table")
    {
        SoundKind::Container
    } else if n == "entity.generic.eat" || n == "entity.player.burp" || n == "entity.generic.drink" {
        SoundKind::Eating
    } else if players {
        SoundKind::Activity
    } else {
        return None;
    };
    Some(k)
}

pub struct Contact {
    pub id: u64,
    pub kind: SoundKind,
    pub pos: Vec3,
    /// радиус неопределённости позиции, блоков
    pub sigma: f64,
    pub last: Instant,
    pub hits: u32,
    pub bots: HashSet<String>,
    bearings: VecDeque<(Instant, String, Vec3, Vec3)>,
    pub identified: Option<String>,
    pub resolved: bool,
}

#[derive(Default)]
pub struct Ears {
    pub contacts: Vec<Contact>,
    next: u64,
}

fn lerp(a: Vec3, b: Vec3, t: f64) -> Vec3 {
    Vec3::new(a.x + (b.x - a.x) * t, a.y + (b.y - a.y) * t, a.z + (b.z - a.z) * t)
}

/// МНК-пересечение пеленгов на плоскости xz: точка с минимальной суммой квадратов
/// расстояний до всех лучей. Нужно минимум два разных бота и непараллельные пеленги
fn triangulate(b: &VecDeque<(Instant, String, Vec3, Vec3)>, now: Instant) -> Option<(f64, f64)> {
    let win = p("hear_tri_window");
    let recent: Vec<_> = b.iter().filter(|x| now.duration_since(x.0).as_secs_f64() < win).collect();
    let bots: HashSet<&String> = recent.iter().map(|x| &x.1).collect();
    if bots.len() < 2 {
        return None;
    }
    let (mut a11, mut a12, mut a22, mut b1, mut b2) = (0.0, 0.0, 0.0, 0.0, 0.0);
    for (_, _, p, d) in &recent {
        let l = (d.x * d.x + d.z * d.z).sqrt();
        if l < 1e-6 {
            continue;
        }
        let (ux, uz) = (d.x / l, d.z / l);
        let (m11, m12, m22) = (1.0 - ux * ux, -ux * uz, 1.0 - uz * uz);
        a11 += m11;
        a12 += m12;
        a22 += m22;
        b1 += m11 * p.x + m12 * p.z;
        b2 += m12 * p.x + m22 * p.z;
    }
    let det = a11 * a22 - a12 * a12;
    if det.abs() < 0.05 * recent.len() as f64 {
        return None;
    }
    Some(((a22 * b1 - a12 * b2) / det, (a11 * b2 - a12 * b1) / det))
}

impl Ears {
    /// учесть услышанное. bearing = None: позиция точная (legit/rage)
    /// meas: ошибка одного измерения в блоках (0 для точного)
    pub fn observe(&mut self, bot: &str, ear: Vec3, est: Vec3, bearing: Option<Vec3>, meas: f64, kind: SoundKind) -> (u64, Vec3, f64) {
        let now = Instant::now();
        self.contacts.retain(|c| now.duration_since(c.last) < Duration::from_secs(40));
        let best = self
            .contacts
            .iter()
            .enumerate()
            .filter(|(_, c)| c.kind.family() == kind.family() && now.duration_since(c.last).as_secs_f64() < p("hear_merge_secs"))
            .map(|(i, c)| (i, c.pos.distance_to(&est), c.sigma))
            .filter(|(_, d, s)| *d <= (s.max(4.0) + meas) * p("hear_match_k") + p("hear_match_add"))
            .min_by(|a, b| a.1.total_cmp(&b.1))
            .map(|x| x.0);
        let i = match best {
            Some(i) => {
                let c = &mut self.contacts[i];
                c.hits += 1;
                c.last = now;
                c.resolved = false;
                c.bots.insert(bot.to_string());
                if kind.priority() > c.kind.priority() {
                    c.kind = kind;
                }
                match bearing {
                    None => {
                        c.pos = est;
                        c.sigma = 1.0;
                    }
                    Some(dir) => {
                        c.bearings.push_back((now, bot.to_string(), ear, dir));
                        while c.bearings.len() > 12 {
                            c.bearings.pop_front();
                        }
                        let tri_max = p("hear_tri_max");
                        match triangulate(&c.bearings, now).filter(|q| (q.0 - est.x).hypot(q.1 - est.z) < tri_max) {
                            Some((x, z)) => {
                                c.pos = Vec3::new(x, (c.pos.y + est.y) / 2.0, z);
                                // пеленг ±4°: поперечная ошибка ~7% дальности
                                c.sigma = (ear.distance_to(&c.pos) * 0.07).max(3.0);
                            }
                            None => {
                                c.pos = lerp(c.pos, est, p("hear_blend"));
                                c.sigma = (c.sigma * p("hear_decay")).max(meas / (c.hits as f64).sqrt()).max(3.0);
                            }
                        }
                    }
                }
                i
            }
            None => {
                self.next += 1;
                self.contacts.push(Contact {
                    id: self.next,
                    kind,
                    pos: est,
                    sigma: if bearing.is_none() { 1.0 } else { meas.max(4.0) },
                    last: now,
                    hits: 1,
                    bots: HashSet::from([bot.to_string()]),
                    bearings: bearing.map(|d| (now, bot.to_string(), ear, d)).into_iter().collect(),
                    identified: None,
                    resolved: false,
                });
                self.contacts.len() - 1
            }
        };
        let c = &self.contacts[i];
        (c.id, c.pos, c.sigma)
    }

    pub fn identify(&mut self, id: u64, name: String) {
        if let Some(c) = self.contacts.iter_mut().find(|c| c.id == id) {
            c.identified = Some(name);
        }
    }

    /// проверили место и никого не нашли
    pub fn resolve_near(&mut self, pos: Vec3, r: f64) {
        for c in &mut self.contacts {
            if c.pos.distance_to(&pos) <= r {
                c.resolved = true;
            }
        }
    }

    pub fn active(&self) -> impl Iterator<Item = &Contact> {
        let now = Instant::now();
        self.contacts.iter().filter(move |c| !c.resolved && now.duration_since(c.last) < Duration::from_secs(20))
    }
}

/// обработать звук, услышанный ботом. Возвращает позицию опасности, от которой надо бежать сейчас
/// trusted: источник точно чужой (например, атакующий нашего бота), фильтр своих не нужен
pub fn hear(me: &str, ear: Vec3, src: Vec3, kind: SoundKind, trusted: bool) -> Option<Vec3> {
    let sh = shared();
    let d = ear.distance_to(&src);
    if d < 2.0 {
        return None;
    }
    // свои шаги, добыча и стройка; свои удары и урон по своим (о них координатор и так знает)
    let own_r = if kind.ambient() { p("hear_own_ambient") } else { p("hear_own") };
    if !trusted && kind != SoundKind::Danger && sh.bots.read().values().any(|b| b.alive && b.pos.distance_to(&src) < own_r) {
        return None;
    }
    // союзники (вторая команда на арене): их шум тоже не наш интерес
    if !trusted
        && kind != SoundKind::Danger
        && sh.friend_pos.read().values().any(|(fp, at)| at.elapsed() < Duration::from_secs(3) && fp.distance_to(&src) < own_r)
    {
        return None;
    }
    let (est, bearing, meas) = if sh.level == Level::None {
        // честный слух: направление с ошибкой ±4°, расстояние на глаз ±25%
        let mut rng = rand::thread_rng();
        let dir = Vec3::new((src.x - ear.x) / d, (src.y - ear.y) / d, (src.z - ear.z) / d);
        let (s, c) = rng.gen_range(-4.0f64..4.0).to_radians().sin_cos();
        let dir = Vec3::new(dir.x * c - dir.z * s, dir.y, dir.x * s + dir.z * c);
        let dist = d * rng.gen_range(0.75..1.25);
        (Vec3::new(ear.x + dir.x * dist, ear.y + dir.y * dist, ear.z + dir.z * dist), Some(dir), d * 0.25)
    } else {
        (src, None, 0.0)
    };
    let (id, pos, sigma) = sh.ears.lock().observe(me, ear, est, bearing, meas, kind);
    let now = Instant::now();
    let who = {
        let w = sh.world.read();
        w.players
            .iter()
            .filter(|(n, s)| !sh.is_ours(n) && now.duration_since(s.at) < Duration::from_secs(5))
            .map(|(n, s)| (n, s.pos.distance_to(&pos)))
            .filter(|(_, dd)| *dd <= sigma.max(6.0))
            .min_by(|a, b| a.1.total_cmp(&b.1))
            .map(|(n, _)| n.clone())
    };
    if let Some(name) = who {
        sh.ears.lock().identify(id, name.clone());
        if sigma <= 6.0 {
            // знакомого игрока ведём на слух, даже если он ушёл из поля зрения
            if let Some(s) = sh.world.write().players.get_mut(&name) {
                s.at = now;
                s.pos = pos;
            }
        }
    }
    tracing::debug!("{me} слышит {kind:?} в {d:.0} бл., контакт #{id} σ={sigma:.1}");
    (kind == SoundKind::Danger && pos.distance_to(&ear) < 12.0).then_some(pos)
}
