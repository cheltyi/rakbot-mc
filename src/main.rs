mod brain;
mod coach;
mod coord;
mod hearing;
mod inv;
mod items;
mod jev;
mod metrics;
mod nav;
mod neo;
mod params;
mod shared;
mod upkeep;

use azalea::prelude::*;
use azalea::swarm::prelude::*;
use clap::Parser;
use shared::{Level, Shared, XrayGuard, SHARED};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

#[derive(Parser)]
#[command(about = "rakbot: координированный рой ботов для Minecraft 1.21.1")]
struct Args {
    /// адрес сервера host[:port]
    #[arg(long)]
    server: String,
    /// уровень: none (честно), esp (legit без xray), legit (esp + xray), rage (legit + killaura)
    #[arg(long, value_enum)]
    level: Level,
    #[arg(long, default_value_t = 4)]
    bots: usize,
    /// ники ботов: <prefix>0, <prefix>1, ...
    #[arg(long, default_value = "rak")]
    prefix: String,
    /// пауза между подключениями (bukkit connection-throttle по умолчанию 4000 мс)
    #[arg(long, default_value_t = 4500)]
    join_delay_ms: u64,
    /// как часто координатор пересматривает решения, сек
    #[arg(long, default_value_t = 5)]
    decide_secs: u64,
    #[arg(long, default_value = "jev-latest")]
    jev_model: String,
    /// не звать Jev, только правила
    #[arg(long)]
    no_jev: bool,
    /// окно для детекта фейковой руды, сек
    #[arg(long, default_value_t = 600)]
    xray_window_secs: u64,
    /// сколько несовпадений руды в окне выключают xray навсегда
    #[arg(long, default_value_t = 3)]
    xray_threshold: usize,
    #[arg(long, default_value = "state")]
    state_dir: PathBuf,
    /// json с параметрами поведения (см. params.rs); без него умолчания
    #[arg(long)]
    params: Option<PathBuf>,
    /// куда писать метрики эпизода (для арен)
    #[arg(long)]
    metrics: Option<PathBuf>,
    /// префиксы ников союзников через запятую: не враги
    #[arg(long, value_delimiter = ',')]
    friends: Vec<String>,
    /// ждать телепорта (rtp арены) до 2 минут, ничего не делая
    #[arg(long)]
    hold_until_tp: bool,
    /// арена все против всех: без координатора, бродить в этом радиусе от точки появления
    #[arg(long)]
    ffa: Option<f64>,
}

#[derive(Resource, Clone, Default)]
struct SwarmState;

fn main() -> anyhow::Result<()> {
    // большие async-функции мозга в debug-сборке не влезают в стандартные 2 МБ стека воркера
    tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .thread_stack_size(16 * 1024 * 1024)
        .build()?
        .block_on(run())
}

async fn run() -> anyhow::Result<()> {
    dotenvy::dotenv().ok();
    let _ = tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| "info,azalea=warn,azalea_client=warn,azalea_protocol=warn".into()),
        )
        .try_init();
    let args = Args::parse();

    // без --params играет итоговая сборка арен, если она есть
    let pfile = args.params.clone().or_else(|| Some(PathBuf::from("arenas/champion.json")).filter(|p| p.exists()));
    if let Some(p) = &pfile {
        params::load(p)?;
        tracing::info!("параметры из {}", p.display());
    }
    // цены стройки в пасфайндере общие на процесс
    azalea::pathfinder::costs::set_build_costs(params::p("build_block_value") as f32, params::p("tool_wear_scale") as f32);
    if args.hold_until_tp {
        let _ = shared::HOLD_UNTIL.set(std::time::Instant::now() + Duration::from_secs(120));
    }
    if let Some(r) = args.ffa {
        let _ = shared::FFA.set(r);
    }
    if let Some(m) = &args.metrics {
        metrics::start(m.clone());
    }
    let names: Vec<String> = (0..args.bots).map(|i| format!("{}{}", args.prefix, i)).collect();
    let xray = XrayGuard::new(&args.state_dir, Duration::from_secs(args.xray_window_secs), args.xray_threshold);
    if !xray.enabled() {
        tracing::warn!("xray отключён ранее ({}/xray_disabled)", args.state_dir.display());
    }
    let _ = neo::FILE.set(args.state_dir.join("neo_channels.json"));
    let _ = coach::DIR.set(args.state_dir.clone());
    // хозяина не трогаем никогда, даже если забыли --friends
    let mut friends = args.friends.clone();
    if !friends.iter().any(|f| f == "chel_tyi") {
        friends.push("chel_tyi".into());
    }
    let _ = SHARED.set(Arc::new(Shared::new(args.level, names.iter().cloned().collect(), friends, xray)));

    let jev = if args.no_jev { None } else { jev::Jev::from_env(args.jev_model.clone()) };
    tracing::info!("level={:?} bots={} jev={}", args.level, args.bots, jev.is_some());
    tokio::spawn(coord::run(jev, Duration::from_secs(args.decide_secs)));

    let mut builder = SwarmBuilder::new().set_handler(brain::handle).set_swarm_handler(swarm_handle).add_plugins(neo::NeoPlugin);
    for (idx, name) in names.iter().enumerate() {
        builder = builder.add_account_with_state(Account::offline(name), brain::State { idx, name: name.clone(), mem: Default::default() });
    }
    match builder.join_delay(Duration::from_millis(args.join_delay_ms)).start(args.server.as_str()).await {
        Err(e) => Err(anyhow::anyhow!("swarm: {e:?}")),
        Ok(_) => Ok(()),
    }
}

/// azalea при реконнекте берёт старую entity аккаунта, а дисконнект снимает с неё не всё. со старым InstanceName
/// `logged_in()` врёт и Tick идёт ещё в login/config: игровые пакеты улетают не в то состояние и сервер кикает
/// "unknown packet id 10" на каждом входе. без MinecraftEntityId снова срабатывает Event::Login
fn forget_world(swarm: &Swarm, account: &Account) {
    let mut ecs = swarm.ecs_lock.lock();
    let Some(e) = ecs.resource::<azalea::entity::indexing::EntityUuidIndex>().get(&account.uuid_or_offline()) else { return };
    if let Some(mut em) = ecs.get_entity_mut(e) {
        em.remove::<azalea::world::InstanceName>();
        em.remove::<azalea::world::MinecraftEntityId>();
        // Mining живёт вне MineBundle: бот, кикнутый посреди копания, на новом входе находит Mining без MineBlockPos,
        // и azalea паникует в своей системе. ECS после этого мёртв целиком: все боты замирают, процесс жив
        em.remove::<azalea::mining::Mining>();
    }
}

async fn swarm_handle(mut swarm: Swarm, event: SwarmEvent, _state: SwarmState) -> anyhow::Result<()> {
    if let SwarmEvent::Disconnect(account, opts) = &event {
        let name = account.username.clone();
        tracing::warn!("{name} отключился, переподключаю через 5 с");
        if let Some(b) = shared::shared().bots.write().get_mut(&name) {
            b.alive = false;
        }
        let idx = name
            .trim_start_matches(|c: char| !c.is_ascii_digit())
            .parse()
            .unwrap_or(0);
        tokio::time::sleep(Duration::from_secs(5)).await;
        forget_world(&swarm, account);
        swarm
            .add_and_retry_forever_with_opts(account, brain::State { idx, name: name.clone(), mem: Default::default() }, opts)
            .await;
    }
    Ok(())
}
