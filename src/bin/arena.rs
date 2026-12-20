//! арены самообучения. 5 миров, в каждом одновременно играют две команды по 4 бота: чемпион (текущие параметры)
//! и претенденты. на ночи, экономике и голоде каждый бот-претендент пробует свою правку (4 варианта за раз),
//! лучший хайку отправляет на подтверждение полной командой. слух учится командой целиком: уши у команды общие.
//! экзамен сверяет сборку чемпионов с исходными умолчаниями и откатывает группы, которые всё испортили
#[path = "../jev.rs"]
mod jev;
#[path = "../params.rs"]
#[allow(dead_code)]
mod params;

use anyhow::{bail, Context, Result};
use clap::Parser;
use rand::Rng;
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio::process::{Child, Command};
use tokio::sync::Mutex;

type Params = BTreeMap<String, f64>;

#[derive(Parser)]
#[command(about = "арены самообучения rakbot")]
struct Args {
    /// корень проекта (там .env, testserver, target)
    #[arg(long, default_value = ".")]
    root: PathBuf,
    /// какие арены запускать
    #[arg(long, value_delimiter = ',', default_value = "night,economy,food,water,war,exam")]
    only: Vec<String>,
    #[arg(long, default_value_t = 4)]
    bots: usize,
    /// множитель длительности эпизодов (для отладки)
    #[arg(long, default_value_t = 1.0)]
    time_scale: f64,
    #[arg(long, default_value_t = 3)]
    decide_secs: u64,
    #[arg(long, default_value = "jev-latest")]
    jev_model: String,
    /// ник, которому дать op на аренах (зайти наблюдателем: /gamemode spectator)
    #[arg(long)]
    op: Option<String>,
    /// арены на NeoForge с модпаком из neoserver/ (моды и библиотеки общие, конфиги и мир свои)
    #[arg(long)]
    neo: bool,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Kind {
    Night,
    Economy,
    Food,
    Hearing,
    War,
    Exam,
    Water,
}

/// группы, которые проверяет экзамен (и может откатить)
const GROUPS: [&str; 4] = ["night", "economy", "food", "water"];
/// итоговый бот: лучшее со всех арен, включая войну (её экзамен не проверяет: там нет врагов-игроков).
/// слух больше не гоняется, но его чемпион (сейчас умолчания) остаётся в сборке
const COMPOSITE_GROUPS: [&str; 6] = ["night", "economy", "food", "hearing", "water", "war"];

struct Arena {
    kind: Kind,
    /// уровень читов ботов на арене
    level: &'static str,
    /// каждый бот-претендент со своей правкой (иначе команда целиком с одной)
    per_bot: bool,
    /// раскидать команды на ~100 тысяч блоков друг от друга, чтобы не мешали
    rtp: bool,
    name: &'static str,
    title: &'static str,
    /// префикс ников: <tag>C0.., <tag>T0..
    tag: &'static str,
    port: u16,
    rcon: u16,
    minutes: f64,
    difficulty: &'static str,
    goal: &'static str,
    score_doc: &'static str,
}

const ARENAS: &[Arena] = &[
    Arena {
        kind: Kind::Night,
        level: "legit",
        per_bot: true,
        rtp: true,
        name: "night",
        title: "ночь",
        tag: "nt",
        port: 25601,
        rcon: 25611,
        minutes: 10.0,
        difficulty: "normal",
        goal: "Survive a full night on normal difficulty while still gathering: few deaths, little damage taken, but bots must keep working (hiding and doing nothing is a failure). Bots start at dusk with a stone sword, a stone pickaxe and 16 bread.",
        score_doc: "team score = -5 * deaths - 0.1 * damage_taken + 0.05 * blocks_mined (sums over the team's 4 bots)",
    },
    Arena {
        kind: Kind::Economy,
        level: "legit",
        per_bot: true,
        rtp: true,
        name: "economy",
        title: "экономика",
        tag: "ec",
        port: 25602,
        rcon: 25612,
        minutes: 12.0,
        difficulty: "peaceful",
        goal: "Climb the tech tree as fast as possible from an empty inventory on peaceful difficulty: wooden pickaxe, stone pickaxe, furnace, iron, iron tools and armor, diamonds.",
        score_doc: "team score = mean over bots of sum(weight * (1 + time_left_fraction)) over reached milestones; weights: wooden_pickaxe 1, stone_pickaxe 2, furnace 2, iron_ingot 3, iron_pickaxe 4, iron_sword 2, each iron armor piece 2, diamond 5, diamond_pickaxe 6",
    },
    Arena {
        kind: Kind::Food,
        level: "legit",
        per_bot: true,
        rtp: true,
        name: "food",
        title: "голод",
        tag: "fd",
        port: 25603,
        rcon: 25613,
        minutes: 10.0,
        difficulty: "easy",
        goal: "Bots start with an empty hunger bar and no food in eternal daytime without hostile mobs. Find, hunt and eat animals to keep the hunger bar high.",
        score_doc: "team score = mean over bots of (mean hunger bar 0..20 - 10 * fraction of time starving at 0) + 0.2 * animals killed per bot",
    },
    Arena {
        kind: Kind::Hearing,
        level: "none",
        per_bot: false,
        rtp: true,
        name: "hearing",
        title: "слух",
        tag: "hr",
        port: 25605,
        rcon: 25615,
        minutes: 12.0,
        difficulty: "peaceful",
        goal: "Honest hearing (cheat level none: no ESP, sounds heard only nearby, bearing error 4 degrees, distance error 25%). Every minute a hidden miner starts breaking blocks underground 9-15 blocks from one bot of each team. The team must notice it, localize it from sound, and send a bot there; it must not chase phantom sounds.",
        score_doc: "per own hidden-miner event: 2 if a contact came within 15 blocks of it within 40 s, + 4 * max(0, 1 - best_error/30), + 4 * (1 - time_to_reach/120) if a bot got within 8 blocks within 120 s; minus 2 * average number of phantom contacts (farther than 25 blocks from every event) per coordinator snapshot",
    },
    Arena {
        kind: Kind::Water,
        level: "legit",
        per_bot: true,
        rtp: true,
        name: "water",
        title: "вода",
        tag: "wt",
        port: 25607,
        rcon: 25617,
        minutes: 10.0,
        difficulty: "peaceful",
        goal: "Ordinary gathering work (wood, stone, tools) from scratch on peaceful difficulty, but every team spawns on the bank of a river, so paths often cross water. Drowning is the most common cause of death in normal play. Keep working as well as on dry land and never drown; idling to stay out of the water is a failure.",
        score_doc: "per bot: -6 * drownings - 3 * other deaths + tech score (see economy) + 0.03 * blocks mined; team score = mean over bots",
    },
    Arena {
        kind: Kind::War,
        level: "legit",
        per_bot: false,
        rtp: false,
        name: "war",
        title: "война",
        tag: "wr",
        port: 25606,
        rcon: 25616,
        minutes: 5.0,
        difficulty: "peaceful",
        goal: "Bots fight each other in a free-for-all: 4 bots, each alone and each with its own parameters, identical gear (iron sword, full iron armor, 16 cooked beef, 2 golden apples), keepInventory, instant respawn at a shared spawn, eternal day, no mobs, no humans. The other bots are the only enemies. The bot with the best kill/death ratio after 5 minutes becomes the parent: next tour all 4 bots are its children, each with one more mutation.",
        score_doc: "per bot: smoothed K/D = (kills + 1) / (deaths + 1), only among bots with kills >= max(3, half the median kills of the tour); tours with fewer than 30 kills in total do not count",
    },
    Arena {
        kind: Kind::Exam,
        level: "legit",
        per_bot: false,
        rtp: true,
        name: "exam",
        title: "экзамен",
        tag: "ex",
        port: 25604,
        rcon: 25614,
        minutes: 15.0,
        difficulty: "easy",
        goal: "Normal survival from scratch on easy with day and night. Team C runs all accepted parameters together, team B runs the original defaults.",
        score_doc: "team score = mean over bots of tech score (see economy) + mean hunger / 4 - 3 * deaths per bot",
    },
];

/// общее состояние всех арен
struct Ctx {
    root: PathBuf,
    dir: PathBuf,
    args: Args,
    jev: Option<jev::Jev>,
    /// правки чемпионов и сборка общего файла параметров
    champ_lock: Mutex<()>,
}

#[tokio::main]
async fn main() -> Result<()> {
    let args = Args::parse();
    let root = std::fs::canonicalize(&args.root)?;
    dotenvy::from_path(root.join(".env")).ok();
    tracing_subscriber::fmt().with_env_filter("info").with_ansi(false).init();
    let dir = root.join("arenas");
    std::fs::create_dir_all(&dir)?;
    let jev = jev::Jev::from_env(args.jev_model.clone());
    if jev.is_none() {
        tracing::warn!("Jev недоступен: правки будут случайными");
    }
    let ctx = Arc::new(Ctx { root, dir, args, jev, champ_lock: Mutex::new(()) });
    rebuild_composite(&ctx)?;
    let mut tasks = Vec::new();
    for (i, a) in ARENAS.iter().enumerate().filter(|(_, a)| ctx.args.only.iter().any(|o| o == a.name)) {
        let ctx = ctx.clone();
        tasks.push(tokio::spawn(async move {
            // серверы стартуют не разом: меньше пиковая нагрузка
            tokio::time::sleep(Duration::from_secs(20 * i as u64)).await;
            run_arena(ctx, a).await
        }));
    }
    for t in tasks {
        if let Err(e) = t.await? {
            tracing::error!("арена упала: {e:#}");
        }
    }
    Ok(())
}

// ---------- rcon ----------

async fn rcon(port: u16, pass: &str, cmds: &[String]) -> Result<Vec<String>> {
    let mut s = tokio::time::timeout(Duration::from_secs(5), TcpStream::connect(("127.0.0.1", port))).await??;
    async fn send(s: &mut TcpStream, id: i32, ty: i32, body: &str) -> Result<()> {
        let mut b = Vec::with_capacity(body.len() + 14);
        b.extend_from_slice(&((body.len() + 10) as i32).to_le_bytes());
        b.extend_from_slice(&id.to_le_bytes());
        b.extend_from_slice(&ty.to_le_bytes());
        b.extend_from_slice(body.as_bytes());
        b.extend_from_slice(&[0, 0]);
        s.write_all(&b).await?;
        Ok(())
    }
    async fn recv(s: &mut TcpStream) -> Result<(i32, String)> {
        let mut l = [0u8; 4];
        s.read_exact(&mut l).await?;
        let len = i32::from_le_bytes(l) as usize;
        let mut b = vec![0u8; len];
        s.read_exact(&mut b).await?;
        let id = i32::from_le_bytes(b[0..4].try_into()?);
        Ok((id, String::from_utf8_lossy(&b[8..len.saturating_sub(2).max(8)]).into_owned()))
    }
    send(&mut s, 1, 3, pass).await?;
    let (id, _) = tokio::time::timeout(Duration::from_secs(5), recv(&mut s)).await??;
    if id == -1 {
        bail!("rcon: неверный пароль");
    }
    let mut out = Vec::new();
    for (i, c) in cmds.iter().enumerate() {
        send(&mut s, 2 + i as i32, 2, c).await?;
        let (_, body) = tokio::time::timeout(Duration::from_secs(40), recv(&mut s)).await??;
        out.push(body);
    }
    Ok(out)
}

// ---------- сервер ----------

struct Server {
    dir: PathBuf,
    port: u16,
    rcon_port: u16,
    pass: String,
    child: Option<Child>,
}

impl Server {
    fn new(ctx: &Ctx, a: &Arena) -> Result<Self> {
        let dir = ctx.dir.join(a.name);
        std::fs::create_dir_all(&dir)?;
        let (ts, shared) = if ctx.args.neo {
            (ctx.root.join("neoserver"), &["libraries", "mods"][..])
        } else {
            (ctx.root.join("testserver"), &["paper.jar", "libraries", "versions", "cache"][..])
        };
        for n in shared {
            let link = dir.join(n);
            // ссылка от прошлого режима (paper <-> neo) ведёт не туда: пересоздаём
            if std::fs::read_link(&link).is_ok_and(|t| t != ts.join(n)) {
                std::fs::remove_file(&link)?;
            }
            if std::fs::symlink_metadata(&link).is_err() {
                std::os::unix::fs::symlink(ts.join(n), &link).with_context(|| format!("symlink {n}"))?;
            }
        }
        std::fs::write(dir.join("eula.txt"), "eula=true\n")?;
        std::fs::write(dir.join("bukkit.yml"), "settings:\n  allow-end: false\n  connection-throttle: -1\n")?;
        let pass: String = rand::thread_rng().sample_iter(&rand::distributions::Alphanumeric).take(24).map(char::from).collect();
        Ok(Self { dir, port: a.port, rcon_port: a.rcon, pass, child: None })
    }

    async fn cmd(&self, cmds: &[&str]) -> Result<Vec<String>> {
        let cmds: Vec<String> = cmds.iter().map(|s| s.to_string()).collect();
        rcon(self.rcon_port, &self.pass, &cmds).await
    }

    /// свежий мир с новым сидом
    async fn start(&mut self, ctx: &Ctx, seed: i64, difficulty: &str, flat: bool) -> Result<()> {
        self.stop().await;
        for w in ["world", "world_nether", "world_the_end"] {
            let p = self.dir.join(w);
            if p.starts_with(&ctx.dir) && p.exists() {
                std::fs::remove_dir_all(&p)?;
            }
        }
        let tpl = std::fs::read_to_string(ctx.root.join("testserver/server.properties"))?;
        let over: BTreeMap<&str, String> = [
            ("server-port", self.port.to_string()),
            ("enable-rcon", "true".into()),
            ("rcon.port", self.rcon_port.to_string()),
            ("rcon.password", self.pass.clone()),
            ("level-seed", seed.to_string()),
            ("level-name", "world".into()),
            ("difficulty", difficulty.into()),
            ("view-distance", "6".into()),
            ("simulation-distance", "6".into()),
            ("spawn-protection", "0".into()),
            ("online-mode", "false".into()),
            ("allow-nether", "false".into()),
            ("max-players", "20".into()),
            ("sync-chunk-writes", "false".into()),
            ("motd", format!("rakbot arena {}", self.port)),
            ("level-type", if flat { "minecraft:flat".into() } else { "minecraft:normal".into() }),
        ]
        .into_iter()
        .collect();
        let mut seen = Vec::new();
        let mut props: Vec<String> = tpl
            .lines()
            .map(|l| match l.split_once('=') {
                Some((k, _)) if over.contains_key(k) => {
                    seen.push(k.to_string());
                    format!("{k}={}", over[k])
                }
                _ => l.to_string(),
            })
            .collect();
        for (k, v) in &over {
            if !seen.iter().any(|s| s == k) {
                props.push(format!("{k}={v}"));
            }
        }
        std::fs::write(self.dir.join("server.properties"), props.join("\n") + "\n")?;
        let log = std::fs::File::create(self.dir.join("server.out"))?;
        let jvm: Vec<String> = if ctx.args.neo {
            // строка запуска NeoForge из run.sh установщика: @libraries/.../unix_args.txt
            let run = std::fs::read_to_string(ctx.root.join("neoserver/run.sh"))?;
            let unix = run.split_whitespace().find(|w| w.starts_with("@libraries/") && w.ends_with("unix_args.txt")).context("в neoserver/run.sh нет unix_args.txt")?;
            ["-Xms1G", "-Xmx2G", unix, "nogui"].map(String::from).to_vec()
        } else {
            ["-Xms512M", "-Xmx1280M", "-Dspark.backgroundProfiler=false", "-jar", "paper.jar", "--nogui"].map(String::from).to_vec()
        };
        let child = Command::new("java")
            .args(&jvm)
            .current_dir(&self.dir)
            .stdin(Stdio::null())
            .stdout(log.try_clone()?)
            .stderr(log)
            .kill_on_drop(true)
            .spawn()?;
        self.child = Some(child);
        let t0 = Instant::now();
        loop {
            tokio::time::sleep(Duration::from_secs(1)).await;
            let out = std::fs::read_to_string(self.dir.join("server.out")).unwrap_or_default();
            if out.contains("Done (") {
                break;
            }
            if let Some(c) = self.child.as_mut() {
                if let Ok(Some(st)) = c.try_wait() {
                    bail!("сервер вышел при старте: {st}");
                }
            }
            if t0.elapsed() > Duration::from_secs(300) {
                bail!("сервер не поднялся за 5 минут");
            }
        }
        Ok(())
    }

    async fn stop(&mut self) {
        let Some(mut c) = self.child.take() else { return };
        let _ = self.cmd(&["stop"]).await;
        if tokio::time::timeout(Duration::from_secs(60), c.wait()).await.is_err() {
            let _ = c.kill().await;
        }
    }
}

// ---------- эпизод ----------

struct Team {
    prefix: String,
    params: Params,
    /// ник -> личные правки
    bots: BTreeMap<String, Params>,
}

impl Team {
    fn new(prefix: String, params: Params) -> Self {
        Self { prefix, params, bots: BTreeMap::new() }
    }

    fn file(&self) -> Value {
        let mut v = json!(self.params);
        if !self.bots.is_empty() {
            v["bots"] = json!(self.bots);
        }
        v
    }
}

/// скрытый шахтёр для арены слуха: (unix-время начала, точка, чей)
type Noise = Vec<(f64, [f64; 3], String)>;

/// итог команды за эпизод
#[derive(Clone)]
struct Outcome {
    score: f64,
    report: Value,
}

/// мир эпизода: сид и угол, от которого rtp раскидывает команды
fn new_world() -> (i64, f64) {
    let mut r = rand::thread_rng();
    (r.gen(), r.gen_range(0.0..std::f64::consts::TAU))
}

fn mean(xs: impl IntoIterator<Item = f64>) -> f64 {
    let v: Vec<f64> = xs.into_iter().collect();
    v.iter().sum::<f64>() / v.len().max(1) as f64
}

/// зеркальная пара: тот же мир и те же две точки rtp, во втором эпизоде стороны меняются местами
/// (кто заходит первым и куда его кидает). перекос места и порядка гасится, разница остаётся за параметрами.
/// итоги всегда в порядке [teams[0], teams[1]], в отчёте поле slot: 0 = заходили первыми
async fn pair(ctx: &Ctx, a: &Arena, srv: &mut Server, teams: [&Team; 2]) -> Result<(Vec<[Outcome; 2]>, i64)> {
    let w = new_world();
    let (o1, seed, _) = episode_n(ctx, a, srv, &[teams[0], teams[1]], ctx.args.bots, w).await?;
    let (o2, _, _) = episode_n(ctx, a, srv, &[teams[1], teams[0]], ctx.args.bots, w).await?;
    let tag = |o: &Outcome, slot: u8| {
        let mut o = o.clone();
        o.report["slot"] = json!(slot);
        o
    };
    Ok((vec![[tag(&o1[0], 0), tag(&o1[1], 1)], [tag(&o2[1], 1), tag(&o2[0], 0)]], seed))
}

/// команды по n ботов в одном свежем мире; на войне каждый сам за себя
async fn episode_n(ctx: &Ctx, a: &Arena, srv: &mut Server, teams: &[&Team], per_team: usize, world: (i64, f64)) -> Result<(Vec<Outcome>, i64, Vec<Value>)> {
    let seed = world.0;
    srv.start(ctx, seed, a.difficulty, a.kind == Kind::War).await?;
    let mut setup = vec!["gamerule doInsomnia false", "gamerule doWeatherCycle false", "weather clear", "gamerule announceAdvancements false"];
    match a.kind {
        Kind::Night => setup.extend(["time set 12000", "gamerule doDaylightCycle true"]),
        Kind::Economy => setup.extend(["time set 0", "gamerule doDaylightCycle true"]),
        Kind::Food => setup.extend(["time set 1000", "gamerule doDaylightCycle false", "gamerule doMobSpawning false"]),
        Kind::Exam => setup.extend(["time set 0", "gamerule doDaylightCycle true"]),
        Kind::Hearing => setup.extend(["time set 1000", "gamerule doDaylightCycle false", "gamerule doMobSpawning false"]),
        Kind::Water => setup.extend(["time set 1000", "gamerule doDaylightCycle false"]),
        Kind::War => setup.extend([
            "time set 6000",
            "gamerule doDaylightCycle false",
            "gamerule doMobSpawning false",
            "gamerule keepInventory true",
            "gamerule doImmediateRespawn true",
            "gamerule spawnRadius 8",
            "setworldspawn 0 -60 0",
        ]),
    }
    let op = ctx.args.op.as_ref().map(|n| format!("op {n}"));
    if let Some(o) = &op {
        setup.push(o.as_str());
    }
    srv.cmd(&setup).await?;
    let exe = std::env::current_exe()?.with_file_name("rakbot");
    let mut kids = Vec::new();
    for (i, t) in teams.iter().enumerate() {
        let friends: Vec<&str> = if a.kind == Kind::War {
            Vec::new()
        } else {
            teams.iter().enumerate().filter(|(j, _)| *j != i).map(|(_, t)| t.prefix.as_str()).collect()
        };
        let pfile = srv.dir.join(format!("params_{}.json", t.prefix));
        std::fs::write(&pfile, serde_json::to_string_pretty(&t.file())?)?;
        let mfile = srv.dir.join(format!("metrics_{}.json", t.prefix));
        let _ = std::fs::remove_file(&mfile);
        let state = srv.dir.join(format!("state_{}", t.prefix));
        std::fs::create_dir_all(&state)?;
        let log = std::fs::File::create(srv.dir.join(format!("bots_{}.log", t.prefix)))?;
        let child = Command::new(&exe)
            .args(["--server", &format!("localhost:{}", srv.port), "--level", a.level])
            .args(["--bots", &per_team.to_string(), "--prefix", &t.prefix])
            .args(if friends.is_empty() { vec![] } else { vec!["--friends".to_string(), friends.join(",")] })
            .args(["--decide-secs", &ctx.args.decide_secs.to_string(), "--join-delay-ms", "1500"])
            .args(if a.rtp { vec!["--hold-until-tp"] } else { vec![] })
            .args(if a.kind == Kind::War { vec!["--ffa", "12"] } else { vec![] })
            .arg("--params")
            .arg(&pfile)
            .arg("--metrics")
            .arg(&mfile)
            .arg("--state-dir")
            .arg(&state)
            .current_dir(&ctx.root)
            // на модпаке рецепты и команды с модовыми типами azalea не парсит: десятки ошибок на каждый подобранный предмет
            .env("RUST_LOG", if ctx.args.neo { "info,azalea=warn,azalea_client=warn,azalea_client::packet_handling::game=off,azalea_protocol=warn,bevy_log=off" } else { "info,azalea=warn,azalea_client=warn,azalea_protocol=warn,bevy_log=off" })
            .stdin(Stdio::null())
            .stdout(log.try_clone()?)
            .stderr(log)
            .kill_on_drop(true)
            .spawn()?;
        kids.push(child);
        tokio::time::sleep(Duration::from_millis(700)).await;
    }
    // ждём всех
    let want = per_team * teams.len();
    let t0 = Instant::now();
    loop {
        tokio::time::sleep(Duration::from_secs(2)).await;
        let n = srv
            .cmd(&["list"])
            .await
            .ok()
            .and_then(|o| o[0].split_whitespace().nth(2).and_then(|x| x.parse::<usize>().ok()))
            .unwrap_or(0);
        if n >= want {
            break;
        }
        if t0.elapsed() > Duration::from_secs(120) {
            bail!("за 2 минуты зашло {n} из {want} ботов");
        }
    }
    if a.rtp {
        rtp(srv, teams, per_team, world.1, a.kind == Kind::Water).await?;
    }
    match a.kind {
        Kind::War => {
            // ринг 48x48 из невидимых стен вокруг спавна (0, 0): разойтись некуда, убежать за край нельзя.
            // стены до бедрока, иначе бот подкапывается под них. боты бродят в 12 блоках от точки появления (--ffa)
            let (y, y0, y1) = (-60, -64, -50);
            let (x0, x1, z0, z1) = (-24, 24, -24, 24);
            let walls = [
                format!("fill {x0} {y0} {z0} {x1} {y1} {z0} minecraft:barrier"),
                format!("fill {x0} {y0} {z1} {x1} {y1} {z1} minecraft:barrier"),
                format!("fill {x0} {y0} {z0} {x0} {y1} {z1} minecraft:barrier"),
                format!("fill {x1} {y0} {z0} {x1} {y1} {z1} minecraft:barrier"),
            ];
            let refs: Vec<&str> = walls.iter().map(|s| s.as_str()).collect();
            let o = srv.cmd(&refs).await?;
            tracing::info!("[{}] ринг на y={y}: {o:?}", a.title);
            let gear = srv.cmd(&[
                "give @a minecraft:iron_sword 1",
                "give @a minecraft:iron_helmet 1",
                "give @a minecraft:iron_chestplate 1",
                "give @a minecraft:iron_leggings 1",
                "give @a minecraft:iron_boots 1",
                "give @a minecraft:cooked_beef 16",
                "give @a minecraft:golden_apple 2",
            ])
            .await?;
            tracing::info!("[{}] снаряжение: {:?}", a.title, gear.first());
        }
        Kind::Night => {
            srv.cmd(&["give @a minecraft:stone_sword 1", "give @a minecraft:stone_pickaxe 1", "give @a minecraft:bread 16"]).await?;
        }
        Kind::Food => {
            srv.cmd(&["effect give @a minecraft:hunger 12 255 true"]).await?;
        }
        _ => {}
    }
    let secs = a.minutes * 60.0 * ctx.args.time_scale;
    let start = Instant::now();
    let mut noise: Noise = Vec::new();
    let mut next_noise = 40.0;
    while start.elapsed().as_secs_f64() < secs {
        tokio::time::sleep(Duration::from_secs(5)).await;
        if a.kind == Kind::Hearing && start.elapsed().as_secs_f64() >= next_noise && start.elapsed().as_secs_f64() < secs - 60.0 {
            next_noise += 60.0;
            match hidden_miners(ctx, srv, teams).await {
                Ok(ev) => noise.extend(ev),
                Err(e) => tracing::warn!("[{}] шахтёр не вышел: {e:#}", a.title),
            }
        }
        for (k, t) in kids.iter_mut().zip(teams.iter()) {
            if let Ok(Some(st)) = k.try_wait() {
                bail!("процесс команды {} упал ({st}), эпизод не считается", t.prefix);
            }
        }
    }
    // последняя запись метрик раз в 3 с
    tokio::time::sleep(Duration::from_secs(4)).await;
    for mut k in kids {
        let _ = k.kill().await;
    }
    let mut out = Vec::new();
    let mut raw = Vec::new();
    for t in teams {
        let m: Value = serde_json::from_str(&std::fs::read_to_string(srv.dir.join(format!("metrics_{}.json", t.prefix)))?)?;
        out.push(outcome(a.kind, &m, secs, &noise, &t.prefix));
        raw.push(m);
    }
    srv.stop().await;
    Ok((out, seed, raw))
}

/// команды в разные концы мира: ~50 тысяч от центра в противоположные стороны, точка возрождения там же.
/// в океане spreadplayers отказывает (нет сухого места): тогда соседний угол
/// ближайшая к точке река (арена воды)
async fn locate_river(srv: &Server, x: f64, z: f64) -> Option<(f64, f64)> {
    let out = srv.cmd(&[&format!("execute positioned {x} 64 {z} run locate biome #minecraft:is_river")]).await.ok()?;
    let inner = out.first()?.split_once('[')?.1.split_once(']')?.0.to_string();
    let parts: Vec<&str> = inner.split(',').map(|p| p.trim()).collect();
    Some((parts.first()?.parse().ok()?, parts.get(2)?.parse().ok()?))
}

async fn rtp(srv: &Server, teams: &[&Team], per_team: usize, ang: f64, near_river: bool) -> Result<()> {
    let n = teams.len() as f64;
    for (i, t) in teams.iter().enumerate() {
        let p = &t.prefix;
        let mut cmds = vec![format!("team add {p}")];
        for k in 0..per_team {
            cmds.push(format!("team join {p} {p}{k}"));
        }
        let refs: Vec<&str> = cmds.iter().map(|s| s.as_str()).collect();
        srv.cmd(&refs).await?;
        let mut done = false;
        for attempt in 0..10 {
            let shift = ((attempt + 1) / 2) as f64 * 0.12 * if attempt % 2 == 0 { 1.0 } else { -1.0 };
            let a = ang + std::f64::consts::TAU * i as f64 / n + shift;
            let (mut cx, mut cz) = ((a.cos() * 50_000.0).round(), (a.sin() * 50_000.0).round());
            if near_river {
                match locate_river(srv, cx, cz).await {
                    Some((x, z)) => (cx, cz) = (x, z),
                    None => tracing::warn!("rtp {p}: реку у {cx} {cz} не нашёл"),
                }
            }
            let out = srv.cmd(&[&format!("spreadplayers {cx} {cz} 2 24 false @a[team={p}]")]).await?;
            if out[0].starts_with("Spread") {
                done = true;
                break;
            }
            tracing::debug!("rtp {p}: {}", out[0]);
        }
        if !done {
            bail!("rtp {p}: сухого места не нашлось");
        }
        for k in 0..per_team {
            let name = format!("{p}{k}");
            if let Some(pos) = bot_pos(srv, &name).await {
                srv.cmd(&[&format!("spawnpoint {name} {} {} {}", pos[0].floor(), pos[1].floor(), pos[2].floor())]).await?;
            }
        }
    }
    Ok(())
}

async fn bot_pos(srv: &Server, name: &str) -> Option<[f64; 3]> {
    let o = srv.cmd(&[&format!("data get entity {name} Pos")]).await.ok()?;
    let s = &o[0];
    let (a, b) = (s.find('[')?, s.rfind(']')?);
    let v: Vec<f64> = s[a + 1..b].split(',').filter_map(|x| x.trim().trim_end_matches('d').parse().ok()).collect();
    (v.len() == 3).then(|| [v[0], v[1], v[2]])
}

/// у одного случайного бота каждой команды под землёй начинает копать невидимка:
/// одинаковые расстояние, глубина и направление для обеих команд, чтобы было честно
async fn hidden_miners(ctx: &Ctx, srv: &Server, teams: &[&Team]) -> Result<Noise> {
    let (idx, dist, ang, depth, axis) = {
        let mut r = rand::thread_rng();
        (r.gen_range(0..ctx.args.bots), r.gen_range(9.0..15.0f64), r.gen_range(0.0..std::f64::consts::TAU), r.gen_range(2.0..6.0f64).round(), r.gen_bool(0.5))
    };
    let mut origins = Vec::new();
    for t in teams {
        let name = format!("{}{idx}", t.prefix);
        let Some(p) = bot_pos(srv, &name).await else { continue };
        origins.push(([(p[0] + ang.cos() * dist).floor(), (p[1] - depth).floor(), (p[2] + ang.sin() * dist).floor()], t.prefix.clone()));
    }
    if origins.is_empty() {
        bail!("ботов не нашёл");
    }
    let t0 = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH)?.as_secs_f64();
    for k in 0..8 {
        let mut cmds = Vec::new();
        for (o, _) in &origins {
            let (x, y, z) = if axis { (o[0] + k as f64, o[1], o[2]) } else { (o[0], o[1], o[2] + k as f64) };
            cmds.push(format!("setblock {x} {y} {z} minecraft:stone"));
            cmds.push(format!("setblock {x} {y} {z} minecraft:air destroy"));
        }
        let refs: Vec<&str> = cmds.iter().map(|s| s.as_str()).collect();
        srv.cmd(&refs).await?;
        tokio::time::sleep(Duration::from_millis(1500)).await;
    }
    Ok(origins.into_iter().map(|(o, who)| (t0, o, who)).collect())
}

fn dist3(a: [f64; 3], b: [f64; 3]) -> f64 {
    ((a[0] - b[0]).powi(2) + (a[1] - b[1]).powi(2) + (a[2] - b[2]).powi(2)).sqrt()
}

/// счёт слуха: заметили ли своего шахтёра, насколько точно, дошли ли, сколько фантомов
fn hearing_score(m: &Value, noise: &Noise, me: &str) -> (f64, Value) {
    let snaps: Vec<(f64, Vec<[f64; 3]>)> = m["contacts"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|s| {
            let pts = s["list"]
                .as_array()
                .into_iter()
                .flatten()
                .filter(|c| !matches!(c["kind"].as_str(), Some("danger" | "combat" | "ranged")))
                .filter_map(|c| Some([c["x"].as_f64()?, c["y"].as_f64()?, c["z"].as_f64()?]))
                .collect();
            (s["t"].as_f64().unwrap_or(0.0), pts)
        })
        .collect();
    let tracks: Vec<[f64; 4]> = m["bots"]
        .as_object()
        .into_iter()
        .flat_map(|b| b.values())
        .flat_map(|b| b["track"].as_array().into_iter().flatten())
        .filter_map(|p| Some([p[0].as_f64()?, p[1].as_f64()?, p[2].as_f64()?, p[3].as_f64()?]))
        .collect();
    let mut total = 0.0;
    let mut events = Vec::new();
    for (t0, o, _) in noise.iter().filter(|e| e.2 == me) {
        let mut err = 50.0f64;
        let mut latency = None;
        for (t, pts) in snaps.iter().filter(|s| s.0 >= *t0 && s.0 <= t0 + 40.0) {
            for p in pts {
                let d = dist3(*p, *o);
                err = err.min(d);
                if d <= 15.0 && latency.is_none() {
                    latency = Some(t - t0);
                }
            }
        }
        let reach = tracks
            .iter()
            .filter(|p| p[0] >= *t0 && p[0] <= t0 + 120.0 && dist3([p[1], p[2], p[3]], *o) <= 8.0)
            .map(|p| p[0] - t0)
            .fold(None, |a: Option<f64>, x| Some(a.map_or(x, |a| a.min(x))));
        let s = if latency.is_some() { 2.0 } else { 0.0 } + 4.0 * (1.0 - err / 30.0).max(0.0) + reach.map_or(0.0, |r| 4.0 * (1.0 - r / 120.0));
        total += s;
        events.push(json!({ "score": (s * 10.0).round() / 10.0, "best_error": err.round(), "detected_after_s": latency.map(|x| x.round()), "reached_after_s": reach.map(|x| x.round()) }));
    }
    let (mut phantoms, mut n) = (0.0, 0.0);
    for (_, pts) in &snaps {
        n += 1.0;
        phantoms += pts.iter().filter(|p| noise.iter().all(|e| dist3(**p, e.1) > 25.0)).count() as f64;
    }
    let phantom_rate = if n > 0.0 { phantoms / n } else { 0.0 };
    total -= 2.0 * phantom_rate;
    (total, json!({ "events": events, "phantom_contacts_per_snapshot": (phantom_rate * 100.0).round() / 100.0 }))
}

// ---------- счёт ----------

fn milestone_weight(n: &str) -> f64 {
    match n {
        "wooden_pickaxe" => 1.0,
        "stone_pickaxe" => 2.0,
        "furnace" => 2.0,
        "iron_ingot" => 3.0,
        "iron_pickaxe" => 4.0,
        "iron_sword" => 2.0,
        "diamond" => 5.0,
        "diamond_pickaxe" => 6.0,
        n if n.starts_with("iron_armor_") => 2.0,
        _ => 0.0,
    }
}

fn outcome(kind: Kind, m: &Value, secs: f64, noise: &Noise, me: &str) -> Outcome {
    let empty = serde_json::Map::new();
    let bots = m["bots"].as_object().unwrap_or(&empty);
    let n = bots.len().max(1) as f64;
    let f = |b: &Value, k: &str| b[k].as_f64().unwrap_or(0.0);
    let mut per_bot = Vec::new();
    let mut deaths_all = Vec::new();
    let (mut deaths, mut damage, mut mined, mut animals, mut tech_sum, mut food_sum) = (0.0, 0.0, 0.0, 0.0, 0.0, 0.0);
    let mut bot_sum = 0.0;
    for (name, b) in bots {
        let samples = f(b, "samples").max(1.0);
        let d = b["deaths"].as_array().map_or(0, |a| a.len()) as f64;
        let tech: f64 = b["milestones"]
            .as_object()
            .map(|ms| ms.iter().map(|(k, t)| milestone_weight(k) * (1.0 + ((secs - t.as_f64().unwrap_or(secs)) / secs).max(0.0))).sum())
            .unwrap_or(0.0);
        let mean_hunger = f(b, "hunger_sum") / samples;
        let starving = f(b, "starving") / samples;
        deaths += d;
        damage += f(b, "damage_taken");
        mined += f(b, "mined");
        animals += f(b, "animals");
        tech_sum += tech;
        food_sum += mean_hunger - 10.0 * starving;
        // счёт одного бота по формуле арены: для отбора вариантов
        let drowned = b["deaths"]
            .as_array()
            .map_or(0, |a| a.iter().filter(|x| x["cause"].as_str().is_some_and(|c| c.contains("drown")) || x["underwater"] == true).count()) as f64;
        let bot_score = match kind {
            Kind::Water => -6.0 * drowned - 3.0 * (d - drowned) + tech + 0.03 * f(b, "mined"),
            Kind::Night => -5.0 * d - 0.1 * f(b, "damage_taken") + 0.05 * f(b, "mined"),
            Kind::Economy => tech,
            Kind::Food => mean_hunger - 10.0 * starving + 0.2 * f(b, "animals"),
            _ => 0.0,
        };
        for x in b["deaths"].as_array().into_iter().flatten() {
            let mut x = x.clone();
            x["bot"] = json!(name);
            deaths_all.push(x);
        }
        bot_sum += bot_score;
        per_bot.push(json!({
            "bot": name,
            "deaths": d,
            "drowned": drowned,
            "damage_taken": (f(b, "damage_taken") * 10.0).round() / 10.0,
            "mined": f(b, "mined"),
            "animals": f(b, "animals"),
            "eaten": f(b, "eaten"),
            "mean_hp": ((f(b, "hp_sum") / samples) * 10.0).round() / 10.0,
            "mean_hunger": (mean_hunger * 10.0).round() / 10.0,
            "starving_frac": (starving * 100.0).round() / 100.0,
            "idle_frac": ((f(b, "idle") / samples) * 100.0).round() / 100.0,
            "jobs_done": f(b, "jobs_done"),
            "jobs_abandoned": f(b, "jobs_abandoned"),
            "milestones": b["milestones"],
            "tech": (tech * 10.0).round() / 10.0,
            "score": (bot_score * 100.0).round() / 100.0,
        }));
    }
    let score = match kind {
        Kind::Night => -5.0 * deaths - 0.1 * damage + 0.05 * mined,
        Kind::Economy => tech_sum / n,
        Kind::Food => food_sum / n + 0.2 * animals / n,
        Kind::Exam => tech_sum / n + bots.values().map(|b| f(b, "hunger_sum") / f(b, "samples").max(1.0)).sum::<f64>() / n / 4.0 - 3.0 * deaths / n,
        Kind::Water => bot_sum / n,
        Kind::Hearing | Kind::War => 0.0,
    };
    let (score, hearing) = if kind == Kind::Hearing {
        let (s, h) = hearing_score(m, noise, me);
        (s, Some(h))
    } else {
        (score, None)
    };
    let score = (score * 100.0).round() / 100.0;
    deaths_all.truncate(16);
    Outcome {
        score,
        report: json!({
            "score": score,
            "totals": { "deaths": deaths, "damage_taken": damage.round(), "mined": mined, "animals": animals, "mean_tech": ((tech_sum / n) * 10.0).round() / 10.0 },
            "bots": per_bot,
            "deaths": deaths_all,
            "hearing": hearing,
        }),
    }
}

// ---------- чемпионы ----------

fn read_json<T: serde::de::DeserializeOwned + Default>(p: &Path) -> T {
    std::fs::read_to_string(p).ok().and_then(|s| serde_json::from_str(&s).ok()).unwrap_or_default()
}

fn group_specs(group: &str) -> Vec<&'static params::Spec> {
    params::SPECS.iter().filter(|s| s.group == group).collect()
}

/// принятые версии группы, последняя = чемпион
fn versions(ctx: &Ctx, group: &str) -> Vec<Params> {
    read_json(&ctx.dir.join(group).join("versions.json"))
}

fn champion_group(ctx: &Ctx, group: &str) -> Params {
    let mut p: Params = group_specs(group).iter().map(|s| (s.name.to_string(), s.default)).collect();
    if let Some(v) = versions(ctx, group).last() {
        p.extend(v.clone());
    }
    p
}

/// умолчания + чемпионы всех групп: этим играет основной рой (arenas/champion.json, rakbot берёт его сам)
fn composite(ctx: &Ctx) -> Params {
    let mut p = params::defaults();
    for g in COMPOSITE_GROUPS {
        p.extend(champion_group(ctx, g));
    }
    p
}

fn rebuild_composite(ctx: &Ctx) -> Result<()> {
    std::fs::write(ctx.dir.join("champion.json"), serde_json::to_string_pretty(&composite(ctx))?)?;
    Ok(())
}

fn history(ctx: &Ctx, name: &str, last: usize) -> Vec<Value> {
    let s = std::fs::read_to_string(ctx.dir.join(name).join("history.jsonl")).unwrap_or_default();
    let all: Vec<Value> = s.lines().filter_map(|l| serde_json::from_str(l).ok()).collect();
    all[all.len().saturating_sub(last)..].to_vec()
}

fn append_history(ctx: &Ctx, name: &str, v: &Value) -> Result<()> {
    use std::io::Write;
    let mut f = std::fs::OpenOptions::new().create(true).append(true).open(ctx.dir.join(name).join("history.jsonl"))?;
    writeln!(f, "{v}")?;
    Ok(())
}

// ---------- Jev: предложение правок ----------

type Changes = BTreeMap<String, [f64; 2]>;

/// одна идея Jev: какой параметр, насколько вероятно поможет, куда сдвинуть (в шагах по 10% диапазона)
struct Idea {
    spec: &'static params::Spec,
    prob: f64,
    k: f64,
}

fn step(s: &params::Spec, k: f64) -> f64 {
    let mut d = (s.max - s.min) / 10.0 * k;
    if s.int && d.abs() < 1.0 && k != 0.0 {
        d = k.signum();
    }
    d
}

/// сдвинуть параметр; упёрлись в границу: в другую сторону
fn shifted(s: &params::Spec, v: f64, k: f64) -> f64 {
    let n = params::clamp(s.name, v + step(s, k));
    if n == v {
        params::clamp(s.name, v - step(s, k))
    } else {
        n
    }
}

/// недавно эта правка в эту сторону уже провалилась (отбор или подтверждение)
fn failed_recently(hist: &[Value], champ: &Params, name: &str, k: f64) -> bool {
    hist.iter().rev().take(12).any(|h| {
        matches!(h["verdict"].as_str(), Some("reject" | "screened_out" | "lost"))
            && h["changes"][name].as_array().is_some_and(|v| {
                let (from, to) = (v[0].as_f64().unwrap_or(0.0), v[1].as_f64().unwrap_or(0.0));
                (to - from).signum() == k.signum() && from == champ[name]
            })
    })
}

/// Jev ранжирует параметры группы: свежие идеи впереди, проваленные недавно в конце
async fn jev_ideas(ctx: &Ctx, a: &Arena, champ: &Params, hist: &[Value]) -> Option<Vec<Idea>> {
    let j = ctx.jev.as_ref()?;
    let specs = group_specs(a.name);
    let lessons: Vec<&Value> = hist.iter().rev().filter_map(|h| h.get("lesson")).filter(|l| l.as_str().is_some_and(|s| !s.is_empty())).take(8).collect();
    let trials: Vec<Value> = hist
        .iter()
        .rev()
        .take(16)
        .map(|h| json!({ "stage": h["stage"], "changes": h["changes"], "champion_score": h["champion_score"], "challenger_score": h["challenger_score"], "verdict": h["verdict"], "judge_reason": h["reason"], "event": h["event"] }))
        .collect();
    let last = hist.iter().rev().find_map(|h| h.get("champion_report")).cloned().unwrap_or(Value::Null);
    let state = json!({
        "arena": a.name,
        "goal": a.goal,
        "score": a.score_doc,
        "parameters": specs.iter().map(|s| json!({ "name": s.name, "value": champ[s.name], "default": s.default, "min": s.min, "max": s.max, "meaning": s.desc })).collect::<Vec<_>>(),
        "recent_trials_newest_first": trials,
        "judge_lessons_newest_first": lessons,
        "last_champion_episode": last,
    });
    let mut q = serde_json::Map::new();
    for s in &specs {
        let about = json!({ "parameter": s.name, "current": champ[s.name], "range": [s.min, s.max], "meaning": s.desc });
        q.insert(format!("{}__change", s.name), json!({
            "type": "noul",
            "instructions": {
                "question": "Given the recent trials, deaths, their causes and the judge's lessons, how likely is it that changing this parameter will improve the score? Parameters that recently failed to help when changed are unlikely.",
                "about": about,
            }
        }));
        q.insert(format!("{}__dir", s.name), json!({
            "type": "choice",
            "instructions": { "question": "If this parameter is changed, in which direction and by how much?", "about": about },
            "criteria": {
                "lower_much": "Decrease by about 30% of its range.",
                "lower": "Decrease by about 10% of its range.",
                "raise": "Increase by about 10% of its range.",
                "raise_much": "Increase by about 30% of its range.",
            }
        }));
    }
    let ans = match j.decide(&state, &Value::Object(q)).await {
        Ok(a) => a,
        Err(e) => {
            tracing::warn!("[{}] Jev не ответил: {e:#}", a.title);
            return None;
        }
    };
    let mut ideas: Vec<Idea> = specs
        .iter()
        .filter_map(|s| {
            let prob = ans[format!("{}__change", s.name)]["noul"].as_f64()?;
            let k = match jev::choice(&ans, &format!("{}__dir", s.name)) {
                Some("lower_much") => -3.0,
                Some("lower") => -1.0,
                Some("raise_much") => 3.0,
                _ => 1.0,
            };
            Some(Idea { spec: s, prob, k })
        })
        .collect();
    ideas.sort_by(|x, y| {
        let fx = failed_recently(hist, champ, x.spec.name, x.k);
        let fy = failed_recently(hist, champ, y.spec.name, y.k);
        fx.cmp(&fy).then(y.prob.total_cmp(&x.prob))
    });
    tracing::info!(
        "[{}] Jev: {}",
        a.title,
        ideas.iter().map(|i| format!("{} {:+} {:.2}", i.spec.name, i.k, i.prob)).collect::<Vec<_>>().join(", ")
    );
    Some(ideas)
}

fn changes_of(champ: &Params, cand: &Params) -> Changes {
    cand.iter().filter(|(k, v)| champ.get(*k) != Some(v)).map(|(k, v)| (k.clone(), [champ[k], *v])).collect()
}

fn random_idea(a: &Arena, avoid: &[&str]) -> Idea {
    let specs: Vec<&'static params::Spec> = group_specs(a.name).into_iter().filter(|s| !avoid.contains(&s.name)).collect();
    let specs = if specs.is_empty() { group_specs(a.name) } else { specs };
    let mut r = rand::thread_rng();
    let s = specs[r.gen_range(0..specs.len())];
    let k = if r.gen_bool(0.5) { 1.0 } else { -1.0 } * if r.gen_bool(0.3) { 3.0 } else { 1.0 };
    Idea { spec: s, prob: 0.0, k }
}

/// команда целиком с 1..3 правками (слух)
async fn propose(ctx: &Ctx, a: &Arena, champ: &Params, hist: &[Value]) -> (Params, Changes, &'static str) {
    let mut cand = champ.clone();
    let mut source = "random";
    if let Some(ideas) = jev_ideas(ctx, a, champ, hist).await {
        let fresh: Vec<&Idea> = ideas.iter().filter(|i| !failed_recently(hist, champ, i.spec.name, i.k)).collect();
        let mut picked: Vec<&Idea> = fresh.iter().filter(|i| i.prob >= 0.5).take(3).copied().collect();
        if picked.is_empty() {
            picked.extend(fresh.first().copied());
        }
        for i in picked {
            cand.insert(i.spec.name.into(), shifted(i.spec, champ[i.spec.name], i.k));
            source = "jev";
        }
    }
    if cand == *champ {
        let i = random_idea(a, &[]);
        cand.insert(i.spec.name.into(), shifted(i.spec, champ[i.spec.name], i.k));
    }
    let ch = changes_of(champ, &cand);
    (cand, ch, source)
}

/// по одной правке на каждого бота-претендента: n разных идей сразу
async fn propose_variants(ctx: &Ctx, a: &Arena, champ: &Params, hist: &[Value], n: usize) -> Vec<(Params, Changes, &'static str)> {
    let ideas = jev_ideas(ctx, a, champ, hist).await.unwrap_or_default();
    let mut out: Vec<(Params, Changes, &'static str)> = Vec::new();
    let mut used: Vec<&str> = Vec::new();
    for i in ideas.iter().filter(|i| !failed_recently(hist, champ, i.spec.name, i.k)) {
        if out.len() >= n {
            break;
        }
        let mut cand = champ.clone();
        cand.insert(i.spec.name.into(), shifted(i.spec, champ[i.spec.name], i.k));
        used.push(i.spec.name);
        let ch = changes_of(champ, &cand);
        out.push((cand, ch, "jev"));
    }
    // идей не хватило: случайные шаги по нетронутым параметрам
    while out.len() < n {
        let i = random_idea(a, &used);
        used.push(i.spec.name);
        let mut cand = champ.clone();
        cand.insert(i.spec.name.into(), shifted(i.spec, champ[i.spec.name], i.k));
        let ch = changes_of(champ, &cand);
        out.push((cand, ch, "random"));
    }
    out
}

// ---------- хайку: судья ----------

const JUDGE_SYSTEM: &str = "You supervise self-improvement of a Minecraft bot swarm. In each trial two teams of bots play the same freshly generated world at the same time: CHAMPION runs the current parameters, CHALLENGER runs the same parameters with a few changes proposed by an optimizer model (Jev). Results are noisy: one death, a lucky ore vein or a spawn next to animals swings a team score a lot, so look at per-bot numbers and causes, not only the total. Decide:\n- accept: the challenger is better in a way that is consistent across bots and plausibly caused by the changed parameters, and nothing important regressed.\n- reject: worse, equal, within noise, or the gain comes from gaming the score (for example bots hide or idle so they take no damage but do no work, or skip fights only because no mob came near).\n- rerun: promising but within noise; the same pair is played once more on a new world. Only allowed when rerun_allowed is true.\nSet gaming=true if either team looks like it exploits the score instead of playing better. Write lesson: one or two concrete sentences in English for the optimizer about what the evidence (deaths, causes, contexts, idle time, milestones) suggests to try or avoid next. Write reason: one or two sentences in Russian for the human operator, plain language. Runs come in mirrored pairs: the same world twice, and between the two episodes the teams swap join order and spawn spot (field slot: 0 = joined first). Luck of the spot cancels within a pair, so compare the teams over the whole pair, and be suspicious of a gain that shows up in only one episode of it.";

const EXAM_SYSTEM: &str = "You audit a self-improving Minecraft bot swarm. Four training arenas (night: combat and survival parameters, economy: gathering and job parameters, food: foraging and eating parameters, water: swimming and drowning parameters) each accept parameter changes on their own. Every exam round, team C plays with all accepted parameters together and team B plays with the original defaults, in the same fresh world at the same time. Over rounds C should match or beat B. Exam results are noisy too; a single round is weak evidence. Decide status: ok (C is fine), watch (possibly worse, not enough evidence), regress (C is clearly and repeatedly worse than B, or a specific recent change obviously broke something). Only with regress, list in rollback the groups whose recent accepted changes most likely caused it; each rollback undoes that group's last accepted change. Write reason in Russian, one or two sentences for the human operator, and lesson: one concrete English sentence for the optimizers. Each round is a mirrored pair: the same world twice, the teams swap join order and spawn spot between the episodes, so compare C and B over both episodes.";

async fn haiku(ctx: &Ctx, system: &str, prompt: &Value, schema: &Value) -> Result<Value> {
    let mut c = Command::new("claude")
        .args(["-p", "--model", "haiku", "--tools", "", "--setting-sources", "", "--no-session-persistence", "--output-format", "json"])
        .arg("--json-schema")
        .arg(schema.to_string())
        .arg("--system-prompt")
        .arg(system)
        .current_dir(&ctx.dir)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .spawn()?;
    let mut stdin = c.stdin.take().context("stdin")?;
    stdin.write_all(serde_json::to_string_pretty(prompt)?.as_bytes()).await?;
    drop(stdin);
    let out = tokio::time::timeout(Duration::from_secs(300), c.wait_with_output()).await??;
    let v: Value = serde_json::from_slice(&out.stdout).context("ответ claude не json")?;
    if v["is_error"] == true {
        bail!("claude: {}", v["result"]);
    }
    let s = v["structured_output"].clone();
    if s.is_null() {
        bail!("claude без structured_output");
    }
    Ok(s)
}

/// шум: разница счёта на экзаменах, где обе команды играли одинаковыми параметрами
fn noise_reference(ctx: &Ctx) -> Vec<f64> {
    history(ctx, "exam", 50)
        .iter()
        .filter(|h| h["same_params"] == true && h["mirrored"] == true)
        .filter_map(|h| Some(h["champion_score"].as_f64()? - h["challenger_score"].as_f64()?))
        .collect()
}

async fn judge(ctx: &Ctx, a: &Arena, changes: &Changes, runs: &[([Outcome; 2], i64)], hist: &[Value], rerun_allowed: bool) -> (String, String, String, bool, &'static str) {
    let specs: BTreeMap<&str, &str> = group_specs(a.name).iter().map(|s| (s.name, s.desc)).collect();
    let prompt = json!({
        "arena": a.name,
        "goal": a.goal,
        "score": a.score_doc,
        "changes": changes.iter().map(|(k, v)| json!({ "parameter": k, "from": v[0], "to": v[1], "meaning": specs.get(k.as_str()) })).collect::<Vec<_>>(),
        "rerun_allowed": rerun_allowed,
        "runs": runs.iter().map(|(o, seed)| json!({ "seed": seed, "champion": o[0].report, "challenger": o[1].report })).collect::<Vec<_>>(),
        "recent_trials_newest_first": hist.iter().rev().take(6).map(|h| json!({ "changes": h["changes"], "champion_score": h["champion_score"], "challenger_score": h["challenger_score"], "verdict": h["verdict"] })).collect::<Vec<_>>(),
        "noise_reference_same_params_score_differences": noise_reference(ctx),
    });
    let mut verdicts = vec!["accept", "reject"];
    if rerun_allowed {
        verdicts.push("rerun");
    }
    let schema = json!({
        "type": "object",
        "properties": {
            "verdict": { "type": "string", "enum": verdicts },
            "reason": { "type": "string" },
            "lesson": { "type": "string" },
            "gaming": { "type": "boolean" }
        },
        "required": ["verdict", "reason", "lesson", "gaming"]
    });
    match haiku(ctx, JUDGE_SYSTEM, &prompt, &schema).await {
        Ok(v) => (
            v["verdict"].as_str().unwrap_or("reject").to_string(),
            v["reason"].as_str().unwrap_or("").to_string(),
            v["lesson"].as_str().unwrap_or("").to_string(),
            v["gaming"].as_bool().unwrap_or(false),
            "haiku",
        ),
        Err(e) => {
            tracing::warn!("[{}] хайку не ответил: {e:#}", a.title);
            // запасное правило: явный перевес во всех прогонах
            let ok = runs.iter().all(|(o, _)| o[1].score - o[0].score > (0.2 * o[0].score.abs()).max(1.0));
            (if ok { "accept" } else { "reject" }.into(), "хайку недоступен, решено правилом".into(), String::new(), false, "rule")
        }
    }
}

// ---------- циклы арен ----------

async fn run_arena(ctx: Arc<Ctx>, a: &'static Arena) -> Result<()> {
    let mut srv = Server::new(&ctx, a)?;
    let mut gen = history(&ctx, a.name, usize::MAX).iter().filter_map(|h| h["gen"].as_u64()).max().unwrap_or(0);
    loop {
        gen += 1;
        let r = match a.kind {
            Kind::Exam => exam_round(&ctx, a, &mut srv, gen).await,
            Kind::War => war_tour(&ctx, a, &mut srv, gen).await,
            _ => train_round(&ctx, a, &mut srv, gen).await,
        };
        if let Err(e) = r {
            tracing::error!("[{}] поколение {gen} сорвалось: {e:#}", a.title);
            srv.stop().await;
            gen -= 1;
            tokio::time::sleep(Duration::from_secs(30)).await;
        }
    }
}

fn fmt_changes(c: &Changes) -> String {
    c.iter().map(|(k, v)| format!("{k} {}→{}", v[0], v[1])).collect::<Vec<_>>().join(", ")
}

const SCREEN_SYSTEM: &str = "You supervise self-improvement of a Minecraft bot swarm. SCREENING round: the CHAMPION team (4 bots) runs the current parameters; in the CHALLENGER team every bot runs a different single-parameter variant. All bots play the same fresh world at the same time. One bot per variant is weak evidence: results swing with luck (spawn spot, a creeper, an ore vein, animals nearby). Pick at most one variant whose bot clearly did better than the champion bots on the arena goal, for reasons plausibly linked to its change (look at its deaths and their causes, idle time, milestones, hunger). The picked variant is then confirmed with a full team, so prefer a plausible mechanism over lucky numbers. pick = index of the variant, or -1 if none stands out. Never pick a bot that games the score (hides, idles, avoids work). lesson: one or two concrete English sentences for the optimizer about what this screening suggests. reason: one or two sentences in Russian for the human operator. The screening is a mirrored pair: the same world twice, the teams swap join order and spawn spot between the episodes, so every bot has two results (results[0], results[1]); judge a variant by both together.";

async fn screen(ctx: &Ctx, a: &Arena, variants: &[(Params, Changes, &'static str)], p: &[[Outcome; 2]], prefix: &str) -> (i64, String, String, &'static str) {
    let bot = |i: usize| format!("{prefix}{i}");
    let find = |o: &Outcome, name: &str| o.report["bots"].as_array().and_then(|b| b.iter().find(|x| x["bot"] == name).cloned()).unwrap_or(Value::Null);
    let deaths = |o: &Outcome, name: &str| o.report["deaths"].as_array().map(|d| d.iter().filter(|x| x["bot"] == name).cloned().collect::<Vec<_>>()).unwrap_or_default();
    let prompt = json!({
        "arena": a.name,
        "goal": a.goal,
        "score": a.score_doc,
        "champion_bots_per_episode": p.iter().map(|o| json!({ "slot": o[0].report["slot"], "bots": o[0].report["bots"], "deaths": o[0].report["deaths"] })).collect::<Vec<_>>(),
        "variants": variants.iter().enumerate().map(|(i, v)| json!({
            "index": i,
            "bot": bot(i),
            "changes": v.1,
            "results": p.iter().map(|o| find(&o[1], &bot(i))).collect::<Vec<_>>(),
            "deaths": p.iter().flat_map(|o| deaths(&o[1], &bot(i))).collect::<Vec<_>>(),
        })).collect::<Vec<_>>(),
        "noise_reference_same_params_score_differences": noise_reference(ctx),
    });
    let schema = json!({
        "type": "object",
        "properties": { "pick": { "type": "integer" }, "reason": { "type": "string" }, "lesson": { "type": "string" } },
        "required": ["pick", "reason", "lesson"]
    });
    let score = |v: &Value| v["score"].as_f64().unwrap_or(f64::NEG_INFINITY);
    match haiku(ctx, SCREEN_SYSTEM, &prompt, &schema).await {
        Ok(v) => {
            let pick = v["pick"].as_i64().filter(|p| *p >= 0 && (*p as usize) < variants.len()).unwrap_or(-1);
            (pick, v["reason"].as_str().unwrap_or("").into(), v["lesson"].as_str().unwrap_or("").into(), "haiku")
        }
        Err(e) => {
            tracing::warn!("[{}] хайку не ответил на отборе: {e:#}", a.title);
            // правило: средний по двум эпизодам вариант лучше лучшего чемпиона (тоже в среднем по двум)
            let names: Vec<String> = p[0][0].report["bots"].as_array().into_iter().flatten().filter_map(|b| b["bot"].as_str().map(String::from)).collect();
            let best_champ = names.iter().map(|n| mean(p.iter().map(|o| score(&find(&o[0], n))))).fold(f64::NEG_INFINITY, f64::max);
            let best = (0..variants.len()).map(|i| (i, mean(p.iter().map(|o| score(&find(&o[1], &bot(i))))))).max_by(|x, y| x.1.total_cmp(&y.1));
            let pick = best.filter(|b| b.1 > best_champ).map_or(-1, |b| b.0 as i64);
            (pick, "хайку недоступен, отобрано правилом".into(), String::new(), "rule")
        }
    }
}

async fn train_round(ctx: &Ctx, a: &Arena, srv: &mut Server, gen: u64) -> Result<()> {
    if !a.per_bot {
        return train_team(ctx, a, srv, gen).await;
    }
    let hist = history(ctx, a.name, 40);
    let base = composite(ctx);
    let champ = champion_group(ctx, a.name);
    let variants = propose_variants(ctx, a, &champ, &hist, ctx.args.bots).await;
    tracing::info!(
        "[{}] поколение {gen}: отбор из {}: {}",
        a.title,
        variants.len(),
        variants.iter().map(|v| fmt_changes(&v.1)).collect::<Vec<_>>().join(" | ")
    );
    let ta = Team::new(format!("{}C", a.tag), base.clone());
    let mut tb = Team::new(format!("{}T", a.tag), base.clone());
    for (i, v) in variants.iter().enumerate() {
        tb.bots.insert(format!("{}{i}", tb.prefix), v.0.clone());
    }
    let (p, seed) = pair(ctx, a, srv, [&ta, &tb]).await?;
    let (pick, reason, lesson, by) = screen(ctx, a, &variants, &p, &tb.prefix).await;
    let scores = |r: &Value| -> Vec<(String, f64)> {
        r["bots"].as_array().into_iter().flatten().map(|b| (b["bot"].as_str().unwrap_or("").to_string(), b["score"].as_f64().unwrap_or(0.0))).collect()
    };
    // у каждого бота по результату с каждой точки
    let champ_scores: Vec<f64> = p.iter().flat_map(|o| scores(&o[0].report)).map(|x| x.1).collect();
    let champ_mean = mean(champ_scores.iter().copied());
    let var_of = |name: &str| -> Vec<f64> { p.iter().flat_map(|o| scores(&o[1].report)).filter(|x| x.0 == name).map(|x| x.1).collect() };
    let names: Vec<String> = (0..variants.len()).map(|i| format!("{}{i}", tb.prefix)).collect();
    tracing::info!(
        "[{}] поколение {gen}: чемпионы {:.2} {:?}, варианты {:?} → {} ({by}): {reason}",
        a.title,
        champ_mean,
        champ_scores,
        names.iter().map(|n| var_of(n)).collect::<Vec<_>>(),
        if pick >= 0 { format!("на подтверждение #{pick}") } else { "никто".into() }
    );
    for (i, v) in variants.iter().enumerate() {
        append_history(ctx, a.name, &json!({
            "gen": gen,
            "stage": "screen",
            "at": chrono_now(),
            "seed": seed,
            "mirrored": true,
            "source": v.2,
            "changes": v.1,
            "champion_score": (champ_mean * 100.0).round() / 100.0,
            "challenger_score": (mean(var_of(&names[i])) * 100.0).round() / 100.0,
            "verdict": if pick == i as i64 { "picked" } else { "screened_out" },
            "judge": by,
            "reason": if i == 0 { reason.clone() } else { String::new() },
            "lesson": if i == 0 { lesson.clone() } else { String::new() },
            "champion_report": if i == 0 { json!(p.iter().map(|o| o[0].report.clone()).collect::<Vec<_>>()) } else { Value::Null },
        }))?;
    }
    if pick < 0 {
        return Ok(());
    }
    let (cand, changes, source) = variants[pick as usize].clone();
    confirm(ctx, a, srv, gen, &base, cand, changes, source).await
}

/// команда целиком с одной правкой против чемпиона; хайку принимает, отвергает или просит переиграть
async fn confirm(ctx: &Ctx, a: &Arena, srv: &mut Server, gen: u64, base: &Params, cand: Params, changes: Changes, source: &'static str) -> Result<()> {
    let hist = history(ctx, a.name, 40);
    tracing::info!("[{}] поколение {gen}: проверка командой: {}", a.title, fmt_changes(&changes));
    let mut cand_full = base.clone();
    cand_full.extend(cand.clone());
    let ta = Team::new(format!("{}C", a.tag), base.clone());
    let tb = Team::new(format!("{}T", a.tag), cand_full);
    let (p, seed) = pair(ctx, a, srv, [&ta, &tb]).await?;
    let mut runs: Vec<([Outcome; 2], i64)> = p.into_iter().map(|o| (o, seed)).collect();
    let (mut verdict, mut reason, mut lesson, mut gaming, mut by) = judge(ctx, a, &changes, &runs, &hist, true).await;
    if verdict == "rerun" {
        tracing::info!("[{}] поколение {gen}: хайку просит ещё пару: {reason}", a.title);
        let (p, seed) = pair(ctx, a, srv, [&ta, &tb]).await?;
        runs.extend(p.into_iter().map(|o| (o, seed)));
        (verdict, reason, lesson, gaming, by) = judge(ctx, a, &changes, &runs, &hist, false).await;
    }
    let cs: Vec<f64> = runs.iter().map(|r| r.0[0].score).collect();
    let xs: Vec<f64> = runs.iter().map(|r| r.0[1].score).collect();
    tracing::info!("[{}] поколение {gen}: чемпион {cs:?}, претендент {xs:?} → {verdict} ({by}): {reason}", a.title);
    if verdict == "accept" {
        let _g = ctx.champ_lock.lock().await;
        let mut v = versions(ctx, a.name);
        v.push(cand.clone());
        std::fs::write(ctx.dir.join(a.name).join("versions.json"), serde_json::to_string_pretty(&v)?)?;
        rebuild_composite(ctx)?;
    }
    append_history(ctx, a.name, &json!({
        "gen": gen,
        "stage": "confirm",
        "at": chrono_now(),
        "source": source,
        "changes": changes,
        "champion_score": cs.iter().sum::<f64>() / cs.len() as f64,
        "challenger_score": xs.iter().sum::<f64>() / xs.len() as f64,
        "runs": cs.len(),
        "mirrored": true,
        "verdict": verdict,
        "judge": by,
        "reason": reason,
        "lesson": lesson,
        "gaming": gaming,
        "champion_report": runs.last().map(|r| r.0[0].report.clone()),
        "challenger_report": runs.last().map(|r| r.0[1].report.clone()),
    }))?;
    Ok(())
}

/// слух: уши у команды общие, поэтому правка проверяется сразу всей командой
async fn train_team(ctx: &Ctx, a: &Arena, srv: &mut Server, gen: u64) -> Result<()> {
    let hist = history(ctx, a.name, 30);
    let base = composite(ctx);
    let champ = champion_group(ctx, a.name);
    let (cand, changes, source) = propose(ctx, a, &champ, &hist).await;
    confirm(ctx, a, srv, gen, &base, cand, changes, source).await
}

/// меньше убийств за тур (на 5 минут) значит драки не было: тур не считается
const MIN_TOUR_KILLS: f64 = 30.0;

const WAR_SYSTEM: &str = "You referee an endless evolutionary tournament: 4 Minecraft bots with identical gear fight each other free-for-all (no humans). All 4 are children of the previous tour's winner, each with one extra mutation of its behaviour parameters (listed in changes). The parent of the next 4 is the bot with the best smoothed K/D, (kills+1)/(deaths+1), among bots that really fought (eligible: at least half the median kills and at least 3). Tours with too few kills in total are already discarded by code before you see them. Check that the tour was a real contest: bots actually fought each other (kills happened), nobody was stuck, disconnected or idle the whole time, and the top K/D is not an artifact (for example 1 kill and 0 deaths while everyone else idled). valid=false means no contest: the previous parent stays and breeds again. If valid, confirm the winner index (normally top_by_kd; another eligible bot only when the top one is clearly an artifact). lesson: one or two concrete English sentences for the optimizer about which behaviour won fights and why. reason: one or two sentences in Russian for the human operator.";

/// тур войны: 4 бота каждый сам за себя, лучший по К/Д остаётся, остальные три слота получают новые варианты
async fn war_tour(ctx: &Ctx, a: &Arena, srv: &mut Server, gen: u64) -> Result<()> {
    let hist = history(ctx, a.name, 40);
    let base = composite(ctx);
    let mut champ = champion_group(ctx, a.name);
    if versions(ctx, a.name).is_empty() {
        // предок: по умолчанию бот сам в драку не лезет, а здесь драка и есть смысл
        champ.insert("pvp_engage_r".into(), 24.0);
    }
    // все четверо: дети победителя прошлого тура, у каждого своя новая мутация
    let lineup = propose_variants(ctx, a, &champ, &hist, 4).await;
    tracing::info!("[{}] тур {gen}: дети победителя: {}", a.title, lineup.iter().map(|v| fmt_changes(&v.1)).collect::<Vec<_>>().join(" | "));
    let teams: Vec<Team> = lineup
        .iter()
        .enumerate()
        .map(|(i, v)| {
            let mut p = base.clone();
            p.extend(v.0.clone());
            Team::new(format!("{}{}", a.tag, (b'A' + i as u8) as char), p)
        })
        .collect();
    let refs: Vec<&Team> = teams.iter().collect();
    let (_, seed, raw) = episode_n(ctx, a, srv, &refs, 1, new_world()).await?;
    // кто кого: по сообщениям о смерти в логе сервера (он знает точно)
    let mut rows = Vec::new();
    let names: Vec<String> = teams.iter().map(|t| format!("{}0", t.prefix)).collect();
    let log = std::fs::read_to_string(srv.dir.join("server.out")).unwrap_or_default();
    // (жертва, строка о смерти)
    let deaths_log: Vec<(String, String)> = log
        .lines()
        .filter_map(|l| {
            let msg = l.split_once("]: ")?.1.trim();
            let victim = names.iter().find(|n| msg.starts_with(&format!("{n} ")))?;
            let rest = &msg[victim.len() + 1..];
            let death = ["was ", "died", "fell", "drowned", "hit the ground", "went ", "burned", "suffocated", "starved", "tried ", "left the confines", "walked ", "blew up"];
            (death.iter().any(|d| rest.starts_with(d)) && !rest.starts_with("was kicked")).then(|| (victim.clone(), msg.to_string()))
        })
        .collect();
    for (i, (m, n)) in raw.iter().zip(&names).enumerate() {
        let b = &m["bots"][n];
        let deaths = deaths_log.iter().filter(|(v, _)| v == n).count();
        let kills = deaths_log.iter().filter(|(v, msg)| v != n && (msg.ends_with(&format!(" by {n}")) || msg.contains(&format!(" by {n} ")))).count();
        rows.push(json!({
            "slot": i,
            "bot": n,
            "changes": lineup[i].1,
            "kills": kills,
            "deaths": deaths,
            "kd": (kills as f64 / deaths.max(1) as f64 * 100.0).round() / 100.0,
            "damage_taken": b["damage_taken"].as_f64().map(|x| x.round()),
            "mean_hp": (b["hp_sum"].as_f64().unwrap_or(0.0) / b["samples"].as_f64().unwrap_or(1.0).max(1.0) * 10.0).round() / 10.0,
            "death_causes": deaths_log.iter().filter(|(v, _)| v == n).map(|(_, m)| m.clone()).take(12).collect::<Vec<_>>(),
        }));
    }
    // в зачёт только те, кто реально дрался: не меньше половины медианы убийств и не меньше 3.
    // иначе побеждает отсидевшийся с 3/1, и вся линия скатывается в пассивность
    let kills_v: Vec<f64> = rows.iter().map(|r| r["kills"].as_f64().unwrap_or(0.0)).collect();
    let deaths_v: Vec<f64> = rows.iter().map(|r| r["deaths"].as_f64().unwrap_or(0.0)).collect();
    let mut sorted = kills_v.clone();
    sorted.sort_by(f64::total_cmp);
    let h = sorted.len() / 2;
    let median = if sorted.len() % 2 == 0 { (sorted[h - 1] + sorted[h]) / 2.0 } else { sorted[h] };
    let min_kills = (0.5 * median).max(3.0);
    let kd_s = |i: usize| (kills_v[i] + 1.0) / (deaths_v[i] + 1.0);
    for (i, r) in rows.iter_mut().enumerate() {
        r["kd_smoothed"] = json!((kd_s(i) * 100.0).round() / 100.0);
        r["eligible"] = json!(kills_v[i] >= min_kills);
    }
    let eligible: Vec<usize> = (0..rows.len()).filter(|&i| kills_v[i] >= min_kills).collect();
    let top = eligible.iter().copied().max_by(|&x, &y| kd_s(x).total_cmp(&kd_s(y)).then(kills_v[x].total_cmp(&kills_v[y])));
    let total_kills = kills_v.iter().sum::<f64>() as u64;
    let min_tour = (MIN_TOUR_KILLS * ctx.args.time_scale).round() as u64;
    let (valid, winner, reason, lesson, by) = match top {
        _ if total_kills < min_tour => (false, 0, format!("всего {total_kills} убийств при минимуме {min_tour}: почти не дрались"), String::new(), "rule"),
        None => (false, 0, "никто не набрал минимум убийств".to_string(), String::new(), "rule"),
        Some(top) => {
            let prompt = json!({
                "goal": a.goal,
                "score": a.score_doc,
                "bots": rows,
                "top_by_kd": top,
                "min_kills_to_win": min_kills,
                "recent_tours_newest_first": hist.iter().rev().filter(|h| h["stage"] == "tour_result").take(6).map(|h| json!({ "winner_slot": h["winner"], "valid": h["valid"], "reason": h["reason"] })).collect::<Vec<_>>(),
            });
            let schema = json!({
                "type": "object",
                "properties": { "valid": { "type": "boolean" }, "winner": { "type": "integer" }, "reason": { "type": "string" }, "lesson": { "type": "string" } },
                "required": ["valid", "winner", "reason", "lesson"]
            });
            match haiku(ctx, WAR_SYSTEM, &prompt, &schema).await {
                Ok(v) => (
                    v["valid"].as_bool().unwrap_or(false),
                    v["winner"].as_u64().map(|w| w as usize).filter(|w| eligible.contains(w)).unwrap_or(top),
                    v["reason"].as_str().unwrap_or("").to_string(),
                    v["lesson"].as_str().unwrap_or("").to_string(),
                    "haiku",
                ),
                Err(e) => {
                    tracing::warn!("[{}] хайку не ответил: {e:#}", a.title);
                    (true, top, "хайку недоступен, победитель по сглаженному К/Д".to_string(), String::new(), "rule")
                }
            }
        }
    };
    tracing::info!(
        "[{}] тур {gen}: {} → {} ({by}): {reason}",
        a.title,
        rows.iter().map(|r| format!("{} {}/{}", r["bot"].as_str().unwrap_or(""), r["kills"], r["deaths"])).collect::<Vec<_>>().join(", "),
        if valid { format!("размножается {}", names[winner]) } else { "не считается, размножается прошлый победитель".to_string() }
    );
    if valid {
        let _g = ctx.champ_lock.lock().await;
        let mut v = versions(ctx, a.name);
        v.push(lineup[winner].0.clone());
        std::fs::write(ctx.dir.join(a.name).join("versions.json"), serde_json::to_string_pretty(&v)?)?;
        rebuild_composite(ctx)?;
    }
    let best_kd = rows.iter().filter_map(|r| r["kd"].as_f64()).fold(0.0, f64::max);
    for (i, v) in lineup.iter().enumerate() {
        append_history(ctx, a.name, &json!({
            "gen": gen,
            "stage": "tour",
            "at": chrono_now(),
            "source": v.2,
            "changes": v.1,
            "champion_score": best_kd,
            "challenger_score": rows[i]["kd"],
            "verdict": if valid && winner == i { "won" } else { "lost" },
        }))?;
    }
    append_history(ctx, a.name, &json!({
        "gen": gen,
        "stage": "tour_result",
        "at": chrono_now(),
        "seed": seed,
        "valid": valid,
        "winner": winner,
        "bots": rows,
        "judge": by,
        "reason": reason,
        "lesson": lesson,
        "champion_report": rows[if valid { winner } else { 0 }],
    }))?;
    Ok(())
}

async fn exam_round(ctx: &Ctx, a: &Arena, srv: &mut Server, gen: u64) -> Result<()> {
    let comp = composite(ctx);
    let defaults = params::defaults();
    let same = comp == defaults;
    let diff: BTreeMap<&String, f64> = comp.iter().filter(|(k, v)| defaults.get(*k) != Some(v)).map(|(k, v)| (k, *v)).collect();
    tracing::info!("[{}] раунд {gen}: сборка чемпионов против умолчаний, отличий {}", a.title, diff.len());
    let ta = Team::new(format!("{}C", a.tag), comp.clone());
    let tb = Team::new(format!("{}B", a.tag), defaults);
    let (p, seed) = pair(ctx, a, srv, [&ta, &tb]).await?;
    let cs = mean(p.iter().map(|o| o[0].score));
    let bs = mean(p.iter().map(|o| o[1].score));
    // при равных параметрах разница по местам и есть перекос стенда: в первом эпизоде первой заходит сборка, во втором умолчания
    let first_adv = mean([p[0][0].score - p[0][1].score, p[1][1].score - p[1][0].score]);
    let mut rec = json!({
        "gen": gen,
        "at": chrono_now(),
        "seed": seed,
        "mirrored": true,
        "same_params": same,
        "composite_diff": diff,
        "champion_score": (cs * 100.0).round() / 100.0,
        "challenger_score": (bs * 100.0).round() / 100.0,
        "episodes": p.iter().map(|o| [o[0].score, o[1].score]).collect::<Vec<_>>(),
        "first_slot_advantage": (first_adv * 100.0).round() / 100.0,
        "champion_report": p.iter().map(|o| o[0].report.clone()).collect::<Vec<_>>(),
        "challenger_report": p.iter().map(|o| o[1].report.clone()).collect::<Vec<_>>(),
    });
    tracing::info!(
        "[{}] раунд {gen}: сборка {cs:.2} против умолчаний {bs:.2} (эпизоды {:?}), преимущество зашедших первыми {first_adv:.2}",
        a.title,
        p.iter().map(|o| [o[0].score, o[1].score]).collect::<Vec<_>>()
    );
    if !same {
        // какие правки приняты и когда: хайку ищет, что сломало
        let accepted: Vec<Value> = GROUPS
            .iter()
            .flat_map(|g| history(ctx, g, 40).into_iter().filter(|h| h["verdict"] == "accept").map(move |h| json!({ "group": g, "gen": h["gen"], "at": h["at"], "changes": h["changes"] })))
            .collect();
        let rounds: Vec<Value> = history(ctx, "exam", 10)
            .iter()
            .filter(|h| h["mirrored"] == true)
            .map(|h| json!({ "gen": h["gen"], "at": h["at"], "same_params": h["same_params"], "composite_diff": h["composite_diff"], "composite_score": h["champion_score"], "baseline_score": h["challenger_score"], "first_slot_advantage": h["first_slot_advantage"] }))
            .collect();
        let prompt = json!({
            "score": a.score_doc,
            "this_round": { "episodes": p.iter().map(|o| json!({ "composite": o[0].report, "baseline": o[1].report })).collect::<Vec<_>>(), "composite_diff_from_defaults": rec["composite_diff"] },
            "previous_rounds": rounds,
            "accepted_changes": accepted,
            "noise_reference_same_params_score_differences": noise_reference(ctx),
        });
        let schema = json!({
            "type": "object",
            "properties": {
                "status": { "type": "string", "enum": ["ok", "watch", "regress"] },
                "rollback": { "type": "array", "items": { "type": "string", "enum": GROUPS } },
                "reason": { "type": "string" },
                "lesson": { "type": "string" }
            },
            "required": ["status", "rollback", "reason", "lesson"]
        });
        match haiku(ctx, EXAM_SYSTEM, &prompt, &schema).await {
            Ok(v) => {
                let status = v["status"].as_str().unwrap_or("ok").to_string();
                let groups: Vec<String> = v["rollback"].as_array().into_iter().flatten().filter_map(|g| g.as_str().map(String::from)).collect();
                tracing::info!("[{}] раунд {gen}: хайку: {status} {groups:?}: {}", a.title, v["reason"]);
                if status == "regress" {
                    for g in &groups {
                        rollback(ctx, g, v["reason"].as_str().unwrap_or(""), v["lesson"].as_str().unwrap_or("")).await?;
                    }
                }
                rec["audit"] = v;
            }
            Err(e) => tracing::warn!("[{}] хайку не ответил: {e:#}", a.title),
        }
    }
    append_history(ctx, a.name, &rec)?;
    Ok(())
}

async fn rollback(ctx: &Ctx, group: &str, reason: &str, lesson: &str) -> Result<()> {
    let _g = ctx.champ_lock.lock().await;
    let mut v = versions(ctx, group);
    let Some(undone) = v.pop() else { return Ok(()) };
    std::fs::write(ctx.dir.join(group).join("versions.json"), serde_json::to_string_pretty(&v)?)?;
    rebuild_composite(ctx)?;
    tracing::warn!("[экзамен] откат группы {group}: {reason}");
    append_history(ctx, group, &json!({ "event": "rollback", "at": chrono_now(), "undone": undone, "verdict": "rollback", "reason": reason, "lesson": lesson }))
}

fn chrono_now() -> String {
    let s = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs());
    s.to_string()
}
