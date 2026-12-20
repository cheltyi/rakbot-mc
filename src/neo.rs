//! рукопожатие NeoForge. модовый сервер пускает только клиента, который подтвердил все его каналы
//! и ответил на проверки конфигурации; ванильный клиент кикается ещё до входа в мир

use azalea::app::{App, First, Plugin};
use azalea::buf::UnsizedByteArray;
use azalea::core::resource_location::ResourceLocation;
use azalea::ecs::prelude::*;
use azalea::packet_handling::configuration::{send_packet_events, ConfigurationPacketEvent};
use azalea::protocol::packets::configuration::serverbound_custom_payload_packet::ServerboundCustomPayloadPacket;
use azalea::protocol::packets::configuration::ClientboundConfigurationPacket;
use azalea::raw_connection::RawConnection;
use azalea::buf::McBufReadable;
use azalea_chat::translatable_component::StringOrComponent;
use azalea_chat::FormattedText;
use parking_lot::Mutex;
use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::OnceLock;

/// куда сохранять выученные каналы сервера
pub static FILE: OnceLock<PathBuf> = OnceLock::new();

#[derive(serde::Serialize, serde::Deserialize, Clone, Debug, Default)]
struct Chan {
    version: String,
    /// 0 к серверу, 1 к клиенту, None в обе стороны
    flow: Option<u8>,
}

/// каналы модов сервера. список сервер не сообщает, зато в отказе объясняет, чего не хватило; учимся за несколько переподключений
fn chans() -> &'static Mutex<BTreeMap<String, Chan>> {
    static C: OnceLock<Mutex<BTreeMap<String, Chan>>> = OnceLock::new();
    C.get_or_init(|| {
        // своё состояние, иначе затравка из репозитория (каналы модпака, выученные на локальном сервере)
        let m = FILE
            .get()
            .and_then(|f| std::fs::read(f).ok())
            .or_else(|| std::fs::read("params/neo_channels.json").ok())
            .and_then(|b| serde_json::from_slice(&b).ok())
            .unwrap_or_default();
        Mutex::new(m)
    })
}

/// встроенные каналы NeoForge: они необязательные, поэтому отказ про них молчит, но без них сервер падает,
/// пытаясь отправить, например, extensible_enum_data
const BUILTIN: &[(&str, Option<u8>)] = &[
    ("neoforge:config_file", Some(1)),
    ("neoforge:frozen_registry_sync_start", Some(1)),
    ("neoforge:frozen_registry", Some(1)),
    ("neoforge:frozen_registry_sync_completed", None),
    ("neoforge:known_registry_data_maps", Some(1)),
    ("neoforge:extensible_enum_data", Some(1)),
    ("neoforge:feature_flags", Some(1)),
    ("neoforge:known_registry_data_maps_reply", Some(0)),
    ("neoforge:extensible_enum_ack", Some(0)),
    ("neoforge:feature_flags_ack", Some(0)),
    ("neoforge:advanced_add_entity", Some(1)),
    ("neoforge:advanced_open_screen", Some(1)),
    ("neoforge:auxiliary_light_data", Some(1)),
    ("neoforge:registry_data_map_sync", Some(1)),
    ("neoforge:advanced_container_set_data", Some(1)),
    ("neoforge:custom_time_packet", Some(1)),
    ("neoforge:sync_attachments", Some(1)),
];

fn query() -> Vec<u8> {
    let mut c = chans().lock().clone();
    for (id, flow) in BUILTIN {
        c.entry(id.to_string()).or_insert(Chan { version: "1".into(), flow: *flow });
    }
    let mut o = Vec::new();
    // ConnectionProtocol: PLAY = 1, CONFIGURATION = 4. каждый канал объявляем в обоих как необязательный: лишний сервер отбросит
    put_varint(&mut o, 2);
    for proto in [4, 1] {
        put_varint(&mut o, proto);
        put_varint(&mut o, c.len() as i32);
        for (id, ch) in c.iter() {
            put_string(&mut o, id.as_bytes());
            put_string(&mut o, ch.version.as_bytes());
            match ch.flow {
                Some(f) => o.extend_from_slice(&[1, f]),
                None => o.push(0),
            }
            o.push(1);
        }
    }
    o
}

fn plain(a: &StringOrComponent) -> String {
    match a {
        StringOrComponent::String(s) => s.clone(),
        StringOrComponent::FormattedText(f) => f.to_string(),
    }
}

/// причина отказа по каналу: ключ перевода и аргументы, без обёртки с именем мода
fn reason(f: &FormattedText) -> Option<(String, Vec<String>)> {
    let FormattedText::Translatable(t) = f else { return None };
    if t.key == "neoforge.network.negotiation.failure.mod" {
        if let Some(StringOrComponent::FormattedText(inner)) = t.args.get(1) {
            return reason(inner);
        }
    }
    Some((t.key.clone(), t.args.iter().map(plain).collect()))
}

fn learn(b: &[u8]) {
    let mut i = 0;
    let Some(n) = varint(b, &mut i) else { return };
    let mut c = chans().lock();
    for _ in 0..n {
        let Some(id) = string(b, &mut i).map(|s| String::from_utf8_lossy(s).into_owned()) else { return };
        let mut cur = std::io::Cursor::new(&b[i..]);
        let Ok(f) = FormattedText::read_from(&mut cur) else {
            tracing::warn!("neo: не разобрал причину отказа по {id}");
            return;
        };
        i += cur.position() as usize;
        let Some((key, args)) = reason(&f) else { continue };
        let flow = |s: &str| match s {
            "SERVERBOUND" => Some(0),
            "CLIENTBOUND" => Some(1),
            _ => None,
        };
        let e = c.entry(id.clone()).or_default();
        match key.trim_start_matches("neoforge.network.negotiation.failure.") {
            // канала у нас нет: заводим, версию и направление уточнит следующий отказ
            "missing.server.client" => {}
            // аргументы: сначала сторона сервера
            "flow.client.missing" | "flow.client.mismatch" => e.flow = args.first().and_then(|s| flow(s)),
            "flow.server.missing" => e.flow = None,
            // аргументы: версия клиента, версия сервера
            "version.mismatch" => e.version = args.get(1).cloned().unwrap_or_default(),
            _ => tracing::warn!("neo: {id}: непонятный отказ {key} {args:?}"),
        }
        tracing::debug!("neo: {id}: {key} {args:?} -> {e:?}");
    }
    tracing::info!("neo: каналов сервера известно {}", c.len());
    if let Some(f) = FILE.get() {
        let _ = std::fs::write(f, serde_json::to_vec_pretty(&*c).unwrap_or_default());
    }
}

pub struct NeoPlugin;

impl Plugin for NeoPlugin {
    fn build(&self, app: &mut App) {
        // до штатной обработки: ответ на neoforge:register должен уйти раньше pong, иначе сервер сочтёт клиент ванильным
        app.add_systems(First, answer.after(send_packet_events));
    }
}

fn answer(mut events: EventReader<ConfigurationPacketEvent>, conns: Query<&RawConnection>) {
    for ev in events.read() {
        let ClientboundConfigurationPacket::CustomPayload(p) = &ev.packet else { continue };
        let id = p.identifier.to_string();
        let data: &[u8] = &p.data;
        let reply: Option<(&str, Vec<u8>)> = match id.as_str() {
            // список каналов сервера возвращаем как свой: версии и направления совпадут
            "neoforge:register" => Some((id.as_str(), query())),
            "neoforge:modded_network_setup_failed" => {
                learn(data);
                None
            }
            "neoforge:frozen_registry_sync_completed" => Some((id.as_str(), vec![])),
            "neoforge:extensible_enum_data" => Some(("neoforge:extensible_enum_ack", vec![])),
            "neoforge:feature_flags" => Some(("neoforge:feature_flags_ack", vec![])),
            "neoforge:known_registry_data_maps" => data_maps_reply(data).map(|d| ("neoforge:known_registry_data_maps_reply", d)),
            "c:version" => Some(("c:version", vec![1, 1])),
            // задачи конфигурации модов: сервер ждёт подтверждения, иначе висим на загрузке
            "tacz:server_synced_entity_data_mapping" => Some(("tacz:acknowledge", vec![])),
            "bettercombat:config_sync" => Some(("bettercombat:ack", lp_string(b"bettercombat:config"))),
            "bettercombat:weapon_registry" => Some(("bettercombat:ack", lp_string(b"bettercombat:weapon_registry"))),
            "c:register" => Some(("c:register", data.to_vec())),
            "neoforge:frozen_registry" | "neoforge:frozen_registry_sync_start" | "neoforge:network" | "minecraft:register" | "minecraft:unregister" | "neoforge:config_file" => None,
            _ => {
                tracing::info!("neo: неизвестный пакет конфигурации {id} ({} байт)", data.len());
                None
            }
        };
        tracing::debug!("neo: {id} ({} байт) -> {:?}", data.len(), reply.as_ref().map(|r| r.0));
        let Some((rid, rdata)) = reply else { continue };
        let Ok(conn) = conns.get(ev.entity) else { continue };
        let pkt = ServerboundCustomPayloadPacket { identifier: ResourceLocation::new(rid), data: UnsizedByteArray::from(rdata) };
        if let Err(e) = conn.write_packet(pkt.get()) {
            tracing::warn!("neo: не отправил {rid}: {e:?}");
        }
    }
}

fn varint(b: &[u8], i: &mut usize) -> Option<i32> {
    let mut v = 0i32;
    for s in 0..5 {
        let x = *b.get(*i)?;
        *i += 1;
        v |= ((x & 0x7f) as i32) << (7 * s);
        if x & 0x80 == 0 {
            return Some(v);
        }
    }
    None
}

fn string<'a>(b: &'a [u8], i: &mut usize) -> Option<&'a [u8]> {
    let n = varint(b, i)? as usize;
    let s = b.get(*i..*i + n)?;
    *i += n;
    Some(s)
}

fn put_varint(o: &mut Vec<u8>, mut v: i32) {
    loop {
        let x = (v & 0x7f) as u8;
        v = ((v as u32) >> 7) as i32;
        if v == 0 {
            o.push(x);
            return;
        }
        o.push(x | 0x80);
    }
}

fn lp_string(s: &[u8]) -> Vec<u8> {
    let mut o = Vec::new();
    put_string(&mut o, s);
    o
}

fn put_string(o: &mut Vec<u8>, s: &[u8]) {
    put_varint(o, s.len() as i32);
    o.extend_from_slice(s);
}

/// сервер перечисляет свои data maps (реестр -> [(id, обязательная)]), отвечаем что знаем их все
fn data_maps_reply(b: &[u8]) -> Option<Vec<u8>> {
    let mut i = 0;
    let mut o = Vec::new();
    let n = varint(b, &mut i)?;
    put_varint(&mut o, n);
    for _ in 0..n {
        put_string(&mut o, string(b, &mut i)?);
        let m = varint(b, &mut i)?;
        put_varint(&mut o, m);
        for _ in 0..m {
            put_string(&mut o, string(b, &mut i)?);
            i += 1;
        }
    }
    Some(o)
}

/// пароль бота для EasyLogin: случайный, один раз на бота, лежит рядом с выученными каналами
pub fn password(name: &str) -> String {
    static P: OnceLock<Mutex<BTreeMap<String, String>>> = OnceLock::new();
    let path = FILE.get().map(|f| f.with_file_name("passwords.json"));
    let m = P.get_or_init(|| Mutex::new(path.as_ref().and_then(|p| std::fs::read(p).ok()).and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default()));
    let mut m = m.lock();
    if let Some(p) = m.get(name) {
        return p.clone();
    }
    use rand::Rng;
    let p: String = rand::thread_rng().sample_iter(rand::distributions::Alphanumeric).take(14).map(char::from).collect();
    m.insert(name.to_string(), p.clone());
    if let Some(path) = path {
        let _ = std::fs::write(path, serde_json::to_vec_pretty(&*m).unwrap_or_default());
    }
    p
}

/// ответ на подсказки EasyLogin в чате. true, если что-то отправили
pub fn on_chat(bot: &azalea::Client, text: &str, last: &mut u64, now: u64) -> bool {
    if now < *last + 60 {
        return false;
    }
    let name = bot.username();
    let cmd = if text.contains("/register") && !text.contains("already registered") {
        let p = password(&name);
        format!("/register {p} {p}")
    } else if text.contains("/login") {
        format!("/login {}", password(&name))
    } else {
        return false;
    };
    *last = now;
    tracing::info!("{name}: вход через EasyLogin ({})", cmd.split(' ').next().unwrap_or(""));
    bot.chat(&cmd);
    true
}

/// чат слышат все боты разом: в лог одна копия (target chat, его читает надсмотрщик)
pub fn log_chat(text: &str) -> bool {
    static SEEN: parking_lot::Mutex<Vec<(String, std::time::Instant)>> = parking_lot::const_mutex(Vec::new());
    let mut s = SEEN.lock();
    s.retain(|(_, t)| t.elapsed() < std::time::Duration::from_secs(5));
    if s.iter().any(|(x, _)| x == text) {
        return false;
    }
    s.push((text.to_string(), std::time::Instant::now()));
    tracing::info!(target: "chat", "{text}");
    true
}
