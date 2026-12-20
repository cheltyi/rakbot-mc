//! инвентарь: чтение, клики, хотбар, броня, еда, крафт через книгу рецептов, печь
use crate::items::*;
use azalea::auto_tool::AutoToolClientExt;
use azalea::blocks::{BlockState, BlockStates};
use azalea::container::{ContainerClientExt, ContainerHandle};
use azalea::entity::LookDirection;
use azalea::inventory::operations::{ClickOperation, ClickType, PickupClick, QuickMoveClick, SwapClick, ThrowClick};
use azalea::protocol::packets::game::serverbound_container_click_packet::ServerboundContainerClickPacket;
use azalea::inventory::{Inventory, ItemSlot, SetSelectedHotbarSlotEvent};
use azalea::pathfinder::goals::BlockPosGoal;
use azalea::prelude::*;
use azalea::protocol::packets::game::serverbound_container_close_packet::ServerboundContainerClosePacket;
use azalea::protocol::packets::game::serverbound_interact_packet::InteractionHand;
use azalea::protocol::packets::game::serverbound_place_recipe_packet::ServerboundPlaceRecipePacket;
use azalea::protocol::packets::game::serverbound_use_item_packet::ServerboundUseItemPacket;
use azalea::registry::Block;
use azalea::{BlockPos, ResourceLocation, Vec3};
use std::time::Duration;
use tokio::sync::broadcast::error::RecvError;

// меню игрока: 0 результат, 1-4 сетка 2x2, 5-8 броня, 9-35 рюкзак, 36-44 хотбар, 45 вторая рука
pub const HOTBAR0: usize = 36;
pub const HB_WEAPON: u8 = 0;
pub const HB_PICK: u8 = 1;
pub const HB_BLOCK: u8 = 7;
/// блоки под ноги для пасфайндера: мосты, столбы, ступеньки
pub const HB_SCAFFOLD: u8 = 6;
pub const HB_FOOD: u8 = 8;

/// бот ещё подключён: у отключённого azalea снимает компоненты
pub fn alive(bot: &Client) -> bool {
    bot.ecs.lock().get::<Inventory>(bot.entity).is_some()
}

/// закрыть окно; у отключившегося бота закрытие уронило бы ECS, такой хэндл просто забываем
fn close(bot: &Client, h: ContainerHandle) {
    if alive(bot) {
        drop(h);
    } else {
        std::mem::forget(h);
    }
}

pub fn raw_slots(bot: &Client) -> Vec<ItemSlot> {
    let ecs = bot.ecs.lock();
    ecs.get::<Inventory>(bot.entity).map(|i| i.inventory_menu.slots()).unwrap_or_default()
}

/// мусор: сколько такого держать. None: не мусор
pub fn junk_keep(n: &str) -> Option<i32> {
    const ZERO: [&str; 34] = [
        "dandelion", "poppy", "blue_orchid", "allium", "azure_bluet", "red_tulip", "orange_tulip", "white_tulip", "pink_tulip",
        "oxeye_daisy", "cornflower", "lily_of_the_valley", "sunflower", "lilac", "rose_bush", "peony", "pink_petals",
        "granite", "diorite", "andesite", "tuff", "calcite", "gravel", "sand", "red_sand", "wheat_seeds", "spider_eye",
        "poisonous_potato", "moss_block", "pointed_dripstone", "dripstone_block", "clay_ball", "netherrack", "mangrove_propagule",
    ];
    if ZERO.contains(&n) || n.ends_with("_sapling") || n.ends_with("azalea") {
        return Some(0);
    }
    match n {
        "dirt" | "coarse_dirt" | "rooted_dirt" | "rotten_flesh" => Some(16),
        "cobblestone" => Some(192),
        "cobbled_deepslate" => Some(64),
        _ => None,
    }
}

pub fn slot_name(s: &ItemSlot) -> String {
    name(s.kind())
}

/// свободные ячейки рюкзака и хотбара
pub fn free_slots(bot: &Client) -> usize {
    raw_slots(bot).iter().enumerate().filter(|(i, s)| (9..=44).contains(i) && s.is_empty()).count()
}

/// рюкзак почти полон: выбросить мусор стопками сверх запаса. иначе бот не подбирает ничего нового
/// и часами пытается поднять то, что лежит под ногами. true, если что-то выбросил
pub async fn drop_junk(bot: &Client) -> bool {
    if free_slots(bot) > 2 {
        return false;
    }
    if bot.ecs.lock().get::<Inventory>(bot.entity).map_or(0, |i| i.id) != 0 {
        return false;
    }
    let v = View::of(bot);
    let mut slots: Vec<_> = v.slots.iter().filter(|s| (9..=44).contains(&s.0)).collect();
    // запас держим в самых больших стопках
    slots.sort_by_key(|s| -s.2);
    let mut kept: std::collections::HashMap<&str, i32> = Default::default();
    let mut throw = Vec::new();
    for (idx, n, cnt) in slots {
        let Some(keep) = junk_keep(n) else { continue };
        let k = kept.entry(n.as_str()).or_default();
        if *k + cnt <= keep {
            *k += cnt;
            continue;
        }
        throw.push((*idx, format!("{cnt} {n}")));
    }
    if throw.is_empty() {
        return false;
    }
    // вперёд по штольне бот наступает на выброшенное через 2 с и подбирает обратно, так по кругу часами.
    // кидаем назад, откуда пришли: поворот должен дойти до сервера раньше клика
    let d = bot.component::<LookDirection>();
    let mut b = bot.clone();
    b.set_direction(d.y_rot + 180.0, 10.0);
    tokio::time::sleep(Duration::from_millis(150)).await;
    let mut thrown = Vec::new();
    for (idx, what) in throw {
        click(bot, 0, ThrowClick::All { slot: idx as u16 });
        thrown.push(what);
    }
    tracing::info!("{} выбросил мусор: {}", bot.username(), thrown.join(", "));
    resync(bot);
    true
}

/// azalea иногда теряет обновления рюкзака (закрытые окна, /clear и т.п.).
/// Холостой клик (слот -1) с заведомо чужим state_id: сервер в ответ присылает окно целиком
pub fn resync(bot: &Client) {
    let open = bot.ecs.lock().get::<Inventory>(bot.entity).map_or(0, |i| i.id);
    if open != 0 {
        return;
    }
    let _ = bot.write_packet(
        ServerboundContainerClickPacket {
            container_id: 0,
            state_id: 40000,
            slot_num: -1,
            button_num: 0,
            click_type: ClickType::Pickup,
            changed_slots: Default::default(),
            carried_item: ItemSlot::Empty,
        }
        .get(),
    );
}

/// при закрытии контейнера сервер считает, что клиент уже знает новое содержимое рюкзака
/// (в ванильном клиенте окна делят один инвентарь), а у azalea две копии: переносим руками
pub fn sync_back(bot: &Client) {
    let mut ecs = bot.ecs.lock();
    let Some(mut inv) = ecs.get_mut::<Inventory>(bot.entity) else { return };
    let Some(menu) = inv.container_menu.clone() else { return };
    let slots = menu.slots();
    for (k, i) in menu.player_slots_range().enumerate() {
        if let (Some(dst), Some(src)) = (inv.inventory_menu.slot_mut(9 + k), slots.get(i)) {
            *dst = src.clone();
        }
    }
}

/// снимок инвентаря: (индекс в меню игрока, имя, количество)
pub struct View {
    pub slots: Vec<(usize, String, i32)>,
}

impl View {
    pub fn of(bot: &Client) -> Self {
        let slots = raw_slots(bot)
            .iter()
            .enumerate()
            .filter(|(_, s)| !s.is_empty())
            .map(|(i, s)| (i, name(s.kind()), s.count()))
            .collect();
        Self { slots }
    }

    /// снимок инвентаря игрока изнутри открытого контейнера; offset = (первый слот игрока в окне) - 9
    pub fn of_menu(bot: &Client, offset: i32) -> Self {
        let slots = bot
            .menu()
            .slots()
            .iter()
            .enumerate()
            .filter(|(i, s)| !s.is_empty() && *i as i32 - offset >= 9)
            .map(|(i, s)| ((i as i32 - offset) as usize, name(s.kind()), s.count()))
            .collect();
        Self { slots }
    }

    fn store(&self) -> impl Iterator<Item = &(usize, String, i32)> {
        self.slots.iter().filter(|s| (9..=45).contains(&s.0))
    }

    pub fn count(&self, f: impl Fn(&str) -> bool) -> i32 {
        self.store().filter(|s| f(&s.1)).map(|s| s.2).sum()
    }

    pub fn best(&self, f: impl Fn(&str) -> u32) -> u32 {
        self.store().map(|s| f(&s.1)).max().unwrap_or(0)
    }

    /// лучший слот 9..=44 по оценке (0 = не подходит)
    pub fn find_best(&self, f: impl Fn(&str) -> u32) -> Option<(usize, String, u32)> {
        self.slots
            .iter()
            .filter(|s| (9..=44).contains(&s.0))
            .map(|s| (s.0, s.1.clone(), f(&s.1)))
            .filter(|x| x.2 > 0)
            .max_by_key(|x| x.2)
    }

    pub fn at(&self, idx: usize) -> Option<&str> {
        self.slots.iter().find(|s| s.0 == idx).map(|s| s.1.as_str())
    }

    pub fn armor_tier(&self, slot: usize) -> u32 {
        self.at(slot).and_then(armor).map_or(0, |a| a.1)
    }

    pub fn food_points(&self) -> u32 {
        self.store().map(|s| food_value(&s.1) * s.2.max(0) as u32).sum()
    }

    pub fn fuel(&self) -> f64 {
        self.store().map(|s| fuel_value(&s.1) * s.2 as f64).sum()
    }
}

pub async fn wait_ticks(bot: &Client, n: u32) {
    let mut rx = bot.get_tick_broadcaster();
    let mut left = n;
    while left > 0 {
        match rx.recv().await {
            Ok(()) => left -= 1,
            Err(RecvError::Lagged(k)) => left = left.saturating_sub(k as u32),
            Err(RecvError::Closed) => return,
        }
    }
}

pub fn select(bot: &Client, hb: u8) {
    let mut ecs = bot.ecs.lock();
    if ecs.get::<Inventory>(bot.entity).is_some() {
        ecs.send_event(SetSelectedHotbarSlotEvent { entity: bot.entity, slot: hb });
    }
}

pub fn selected(bot: &Client) -> u8 {
    let ecs = bot.ecs.lock();
    ecs.get::<Inventory>(bot.entity).map_or(0, |i| i.selected_hotbar_slot)
}

/// клик пакетом напрямую, без списка изменённых слотов. azalea кладёт туда предметы с компонентами
/// (прочность, чары) и кодирует их криво: сервер кикает за лишние байты. Без списка сервер
/// сам замечает расхождение и присылает настоящее содержимое окна
pub fn click(bot: &Client, window: u8, op: impl Into<ClickOperation>) {
    let op: ClickOperation = op.into();
    // у отключившегося бота компонентов уже нет
    let Some(state_id) = bot.ecs.lock().get::<Inventory>(bot.entity).map(|i| i.state_id) else { return };
    let _ = bot.write_packet(
        ServerboundContainerClickPacket {
            container_id: window,
            state_id,
            slot_num: op.slot_num().map_or(-999, |s| s as i16),
            button_num: op.button_num(),
            click_type: op.click_type(),
            changed_slots: Default::default(),
            carried_item: ItemSlot::Empty,
        }
        .get(),
    );
}

/// переложить слот меню игрока в ячейку хотбара (как цифра на клавиатуре)
pub fn to_hotbar(bot: &Client, idx: usize, hb: u8) {
    if idx != HOTBAR0 + hb as usize {
        click(bot, 0, SwapClick { source_slot: idx as u16, target_slot: hb });
    }
}

/// оружие в слот 0, кирка в слот 1. true, если что-то переложили
pub async fn arrange_hotbar(bot: &Client) -> bool {
    let mut moved = false;
    let wants: [(u8, fn(&str) -> u32); 2] = [(HB_WEAPON, weapon_score), (HB_PICK, pick_tier)];
    for (hb, score) in wants {
        let v = View::of(bot);
        if let Some((idx, _, sc)) = v.find_best(score) {
            let cur = v.at(HOTBAR0 + hb as usize).map_or(0, score);
            if idx != HOTBAR0 + hb as usize && sc > cur {
                to_hotbar(bot, idx, hb);
                wait_ticks(bot, 2).await;
                moved = true;
            }
        }
    }
    // пасфайндер строит только тем, что лежит в хотбаре
    let v = View::of(bot);
    let in_hotbar = (0..9).any(|i| v.at(HOTBAR0 + i).is_some_and(scaffold));
    if !in_hotbar {
        // грязь не жалко, камень нужен на крафт: при равных запасах берём грязь
        let pick = SCAFFOLD
            .iter()
            .map(|&n| (n, v.count(|x| x == n) * if n.contains("dirt") || n == "netherrack" { 2 } else { 1 }))
            .filter(|c| c.1 > 0)
            .max_by_key(|c| c.1);
        if let Some((n, _)) = pick {
            if let Some((idx, ..)) = v.find_best(|x| (x == n) as u32) {
                to_hotbar(bot, idx, HB_SCAFFOLD);
                wait_ticks(bot, 2).await;
                moved = true;
            }
        }
    }
    moved
}

/// то же, что scaffold_block в vendor/azalea/src/pathfinder/mining.rs
const SCAFFOLD: [&str; 11] = [
    "dirt", "coarse_dirt", "netherrack", "cobblestone", "cobbled_deepslate", "andesite", "diorite", "granite", "tuff", "blackstone", "stone",
];
fn scaffold(n: &str) -> bool {
    SCAFFOLD.contains(&n)
}

pub fn select_weapon(bot: &Client) {
    let v = View::of(bot);
    let has = v.at(HOTBAR0 + HB_WEAPON as usize).is_some_and(|n| weapon_score(n) > 0);
    if has && selected(bot) != HB_WEAPON {
        select(bot, HB_WEAPON);
    }
}

pub fn select_tool_for(bot: &Client, state: BlockState) {
    let best = bot.best_tool_in_hotbar_for_block(state);
    if selected(bot) != best.index as u8 {
        select(bot, best.index as u8);
    }
}

/// надеть броню лучше текущей (shift-клик кладёт броню в свободный слот брони)
pub async fn equip_armor(bot: &Client) -> bool {
    let mut did = false;
    for slot in 5..=8usize {
        let v = View::of(bot);
        let cur = v.armor_tier(slot);
        let score = |n: &str| armor(n).filter(|a| a.0 == slot).map_or(0, |a| a.1);
        let Some((_, _, t)) = v.find_best(score) else { continue };
        if t <= cur {
            continue;
        }
        if cur > 0 {
            click(bot, 0, QuickMoveClick::Left { slot: slot as u16 });
            wait_ticks(bot, 2).await;
        }
        if let Some((idx, name, _)) = View::of(bot).find_best(score) {
            click(bot, 0, QuickMoveClick::Left { slot: idx as u16 });
            wait_ticks(bot, 2).await;
            tracing::info!("{} надел {name}", bot.username());
            did = true;
        }
    }
    did
}

/// съесть лучшую еду (или золотое яблоко). Сервер сам доедает за 32 тика
pub async fn eat(bot: &Client, golden: bool) -> Option<String> {
    let v = View::of(bot);
    let (idx, name, _) = if golden {
        v.find_best(|n| if n == "enchanted_golden_apple" { 2 } else { is_golden_apple(n) as u32 })?
    } else {
        v.find_best(food_value)?
    };
    to_hotbar(bot, idx, HB_FOOD);
    wait_ticks(bot, 2).await;
    select(bot, HB_FOOD);
    wait_ticks(bot, 1).await;
    let look = bot.component::<LookDirection>();
    let _ = bot.write_packet(
        ServerboundUseItemPacket { hand: InteractionHand::MainHand, sequence: 0, yaw: look.y_rot, pitch: look.x_rot }.get(),
    );
    wait_ticks(bot, 36).await;
    Some(name)
}

fn result_present(bot: &Client, window: u8) -> bool {
    if window == 0 {
        raw_slots(bot).first().is_some_and(|s| !s.is_empty())
    } else {
        bot.menu().slots().first().is_some_and(|s| !s.is_empty())
    }
}

type Pred = Box<dyn Fn(&str) -> bool + Send + Sync>;

fn material(item: &str) -> Option<Pred> {
    let m: Pred = if item.starts_with("wooden_") {
        Box::new(is_planks)
    } else if item.starts_with("stone_") {
        Box::new(is_stone)
    } else if item.starts_with("iron_") {
        Box::new(|n: &str| n == "iron_ingot")
    } else if item.starts_with("diamond_") {
        Box::new(|n: &str| n == "diamond")
    } else {
        return None;
    };
    Some(m)
}

/// известные шаблоны: группы ячеек сетки с одним ингредиентом.
/// сетка 2x2: 1 2 / 3 4, верстак: 1 2 3 / 4 5 6 / 7 8 9
fn pattern(item: &str) -> Option<Vec<(Vec<u16>, Pred)>> {
    let stick = || -> Pred { Box::new(|n: &str| n == "stick") };
    Some(match item {
        "stick" => vec![(vec![1, 3], Box::new(is_planks) as Pred)],
        "crafting_table" => vec![(vec![1, 2, 3, 4], Box::new(is_planks) as Pred)],
        "furnace" => vec![(vec![1, 2, 3, 4, 6, 7, 8, 9], Box::new(is_stone) as Pred)],
        "bread" => vec![(vec![4, 5, 6], Box::new(|n: &str| n == "wheat") as Pred)],
        p if p.ends_with("_planks") => {
            let want = format!("minecraft:{p}");
            vec![(vec![1], Box::new(move |n: &str| is_log(n) && planks_recipe(n) == want) as Pred)]
        }
        t if t.ends_with("_pickaxe") => vec![(vec![1, 2, 3], material(t)?), (vec![5, 8], stick())],
        t if t.ends_with("_sword") => vec![(vec![2, 5], material(t)?), (vec![8], stick())],
        t if t.ends_with("_chestplate") => vec![(vec![1, 3, 4, 5, 6, 7, 8, 9], material(t)?)],
        t if t.ends_with("_leggings") => vec![(vec![1, 2, 3, 4, 6, 7, 9], material(t)?)],
        t if t.ends_with("_helmet") => vec![(vec![1, 2, 3, 4, 6], material(t)?)],
        t if t.ends_with("_boots") => vec![(vec![4, 6, 7, 9], material(t)?)],
        _ => return None,
    })
}

fn clk(bot: &Client, h: Option<&ContainerHandle>, window: u8, op: impl Into<ClickOperation>) {
    match h {
        Some(h) => click(bot, h.id(), op),
        None => click(bot, window, op),
    }
}

/// разложить шаблон руками: взять стак, правым кликом по одному в ячейки, остаток вернуть
async fn place_pattern(bot: &Client, h: Option<&ContainerHandle>, window: u8, offset: i32, groups: &[(Vec<u16>, Pred)]) -> bool {
    for (cells, pred) in groups {
        let v = if h.is_some() { View::of_menu(bot, offset) } else { View::of(bot) };
        let sources: Vec<(usize, i32)> = v.slots.iter().filter(|s| (9..=44).contains(&s.0) && pred(&s.1)).map(|s| (s.0, s.2)).collect();
        if sources.iter().map(|s| s.1).sum::<i32>() < cells.len() as i32 {
            return false;
        }
        let mut next = sources.into_iter();
        let mut left = 0;
        let mut src = 0usize;
        for &cell in cells {
            if left == 0 {
                let Some((idx, cnt)) = next.next() else { return false };
                clk(bot, h, window, PickupClick::Left { slot: Some((idx as i32 + offset) as u16) });
                wait_ticks(bot, 1).await;
                left = cnt;
                src = idx;
            }
            clk(bot, h, window, PickupClick::Right { slot: Some(cell) });
            left -= 1;
        }
        wait_ticks(bot, 1).await;
        if left > 0 {
            clk(bot, h, window, PickupClick::Left { slot: Some((src as i32 + offset) as u16) });
            wait_ticks(bot, 1).await;
        }
    }
    wait_ticks(bot, 3).await;
    true
}

/// скрафтить один раз: сначала через книгу рецептов, если не вышло, руками по шаблону.
/// Успех проверяем по росту количества результата в инвентаре
pub async fn craft(bot: &Client, item: &str, at_table: bool) -> bool {
    let before = View::of(bot).count(|n| n == item);
    let station = if at_table {
        match ensure_station(bot, "crafting_table").await {
            Some(s) => Some(s),
            None => return false,
        }
    } else {
        None
    };
    let mut b = bot.clone();
    let handle = match station {
        Some((pos, placed)) => match open_at(&mut b, pos).await {
            Some(h) => Some(h),
            None => {
                tracing::debug!("{} крафт {item}: верстак {pos:?} не открылся", bot.username());
                if placed {
                    take_back(bot, pos).await;
                }
                return false;
            }
        },
        None => None,
    };
    let window = handle.as_ref().map_or(0, |h| h.id());
    let (offset, grid) = if handle.is_some() { (1, 9) } else { (0, 4) };
    let _ = bot.write_packet(
        ServerboundPlaceRecipePacket { container_id: window, recipe: ResourceLocation::new(&format!("minecraft:{item}")), shift_down: false }.get(),
    );
    wait_ticks(bot, 4).await;
    let mut took = false;
    tracing::debug!("{} крафт {item}: окно {window}, книга рецептов дала результат: {}", bot.username(), result_present(bot, window));
    if result_present(bot, window) {
        clk(bot, handle.as_ref(), window, QuickMoveClick::Left { slot: 0 });
        wait_ticks(bot, 3).await;
        took = true;
    }
    if !took {
        if let Some(groups) = pattern(item) {
            // вернуть из сетки всё, что туда успела положить книга рецептов
            for cell in 1..=grid {
                clk(bot, handle.as_ref(), window, QuickMoveClick::Left { slot: cell });
            }
            wait_ticks(bot, 2).await;
            let laid = place_pattern(bot, handle.as_ref(), window, offset, &groups).await;
            tracing::debug!("{} крафт {item}: шаблон разложен: {laid}, результат: {}", bot.username(), result_present(bot, window));
            if laid && result_present(bot, window) {
                clk(bot, handle.as_ref(), window, QuickMoveClick::Left { slot: 0 });
                wait_ticks(bot, 3).await;
            }
        }
    }
    match handle {
        Some(h) => {
            wait_ticks(bot, 2).await;
            sync_back(bot);
            close(bot, h);
        }
        None => {
            // закрыть инвентарь: сервер вернёт остатки из сетки 2x2
            let _ = bot.write_packet(ServerboundContainerClosePacket { container_id: 0 }.get());
        }
    }
    wait_ticks(bot, 2).await;
    resync(bot);
    wait_ticks(bot, 3).await;
    if let Some((pos, true)) = station {
        take_back(bot, pos).await;
    }
    View::of(bot).count(|n| n == item) > before
}

fn station_block(name: &str) -> Option<Block> {
    match name {
        "crafting_table" => Some(Block::CraftingTable),
        "furnace" => Some(Block::Furnace),
        _ => None,
    }
}

pub fn station_near(bot: &Client, name: &str) -> Option<BlockPos> {
    let states = BlockStates::from(station_block(name)?);
    // bot.position() берёт lock ECS: под чтением мира это взаимная блокировка с тиком azalea
    let (pos, eye) = (bot.position(), bot.eye_position());
    let world = bot.world();
    let w = world.read();
    let p = w.find_block(pos, &states)?;
    (p.center().distance_to(&eye) <= 4.0).then_some(p)
}

fn solid(s: BlockState) -> bool {
    !s.is_air() && !matches!(Block::from(s), Block::Water | Block::Lava | Block::ShortGrass | Block::TallGrass | Block::Fern | Block::Snow)
}

/// поставить блок из инвентаря на землю рядом; возвращает позицию поставленного блока
pub async fn place_block(bot: &Client, item: &str) -> Option<BlockPos> {
    let me = bot.username();
    let Some((idx, ..)) = View::of(bot).find_best(|n| (n == item) as u32) else {
        tracing::debug!("{me}: {item} нет в рюкзаке");
        return None;
    };
    // пасфайндер на ходу сам переключает слот на инструмент: останавливаемся
    bot.stop_pathfinding();
    wait_ticks(bot, 6).await;
    to_hotbar(bot, idx, HB_BLOCK);
    wait_ticks(bot, 2).await;
    select(bot, HB_BLOCK);
    let p = bot.position();
    let feet = BlockPos::new(p.x.floor() as i32, p.y.floor() as i32, p.z.floor() as i32);
    let eye = bot.eye_position();
    let spot = {
        let world = bot.world();
        let w = world.read();
        let air = |b: BlockPos| w.get_block_state(&b).is_some_and(|s| s.is_air());
        let mut cands = Vec::new();
        // хитбокс бота 0.6x1.8: блок, который его пересекает, сервер не поставит
        let hits_me = |b: BlockPos| {
            let ox = (b.x as f64) < p.x + 0.35 && (b.x as f64) + 1.0 > p.x - 0.35;
            let oz = (b.z as f64) < p.z + 0.35 && (b.z as f64) + 1.0 > p.z - 0.35;
            let oy = (b.y as f64) < p.y + 1.85 && (b.y as f64) + 1.0 > p.y;
            ox && oz && oy
        };
        for dx in -3i32..=3 {
            for dz in -3i32..=3 {
                for dy in [0, -1, 1, -2] {
                    let place = BlockPos::new(feet.x + dx, feet.y + dy, feet.z + dz);
                    if hits_me(place) || place.center().distance_to(&eye) > 4.3 {
                        continue;
                    }
                    let ground = BlockPos::new(place.x, place.y - 1, place.z);
                    let up = BlockPos::new(place.x, place.y + 1, place.z);
                    if w.get_block_state(&ground).is_some_and(solid) && air(place) && air(up) {
                        cands.push((dx.abs() + dz.abs() + dy.abs(), place));
                    }
                }
            }
        }
        cands.sort_by_key(|c| c.0);
        if cands.is_empty() {
            tracing::debug!("{me}: некуда поставить {item}, стою на {feet:?}");
        }
        cands.first().map(|c| c.1)
    }?;
    let ground = BlockPos::new(spot.x, spot.y - 1, spot.z);
    let mut b = bot.clone();
    b.look_at(Vec3::new(ground.x as f64 + 0.5, ground.y as f64 + 1.0, ground.z as f64 + 0.5));
    wait_ticks(bot, 2).await;
    select(bot, HB_BLOCK);
    b.block_interact(ground);
    wait_ticks(bot, 4).await;
    let want = station_block(item);
    let now = bot.world().read().get_block_state(&spot);
    let placed = now.is_some_and(|s| Some(Block::from(s)) == want);
    if !placed {
        let held = raw_slots(bot).get(HOTBAR0 + HB_BLOCK as usize).map(|s| name(s.kind()));
        tracing::debug!("{me}: {item} не встал в {spot:?}: там {:?}, в руке {held:?}, слот {}", now.map(Block::from), selected(bot));
    }
    placed.then_some(spot)
}

/// станция рядом или поставить свою. (позиция, поставили ли сами)
pub async fn ensure_station(bot: &Client, name: &str) -> Option<(BlockPos, bool)> {
    if let Some(p) = station_near(bot, name) {
        return Some((p, false));
    }
    let r = place_block(bot, name).await.map(|p| (p, true));
    if r.is_none() {
        tracing::debug!("{}: не смог поставить {name}", bot.username());
    }
    r
}

/// open_container_at ждёт окно бесконечно, если сервер его не открыл
async fn open_at(b: &mut Client, pos: BlockPos) -> Option<ContainerHandle> {
    if !alive(b) {
        return None;
    }
    let mut look = b.clone();
    look.look_at(pos.center());
    tokio::time::timeout(Duration::from_secs(3), b.open_container_at(pos)).await.ok().flatten()
}

/// сломать свою станцию и подобрать
pub async fn take_back(bot: &Client, pos: BlockPos) {
    let state = bot.world().read().get_block_state(&pos);
    if let Some(s) = state {
        select_tool_for(bot, s);
    }
    if !alive(bot) {
        return;
    }
    let mut b = bot.clone();
    b.look_at(pos.center());
    wait_ticks(bot, 1).await;
    if !alive(bot) {
        return;
    }
    let _ = tokio::time::timeout(Duration::from_secs(10), b.mine(pos)).await;
    wait_ticks(bot, 4).await;
    bot.goto(BlockPosGoal(pos));
    wait_ticks(bot, 30).await;
}

/// положить в слот печи `count` штук по одной (правый клик), остаток вернуть
async fn put_some(bot: &Client, h: &ContainerHandle, from: u16, to: u16, count: u32) {
    click(bot, h.id(), PickupClick::Left { slot: Some(from) });
    wait_ticks(bot, 1).await;
    for _ in 0..count {
        click(bot, h.id(), PickupClick::Right { slot: Some(to) });
    }
    wait_ticks(bot, 1).await;
    click(bot, h.id(), PickupClick::Left { slot: Some(from) });
    wait_ticks(bot, 2).await;
}

/// переплавить до 8 штук: еду, если её мало, иначе железо. Возвращает сколько закинули
pub async fn smelt(bot: &Client, hungry: bool) -> u32 {
    let v = View::of(bot);
    let pick_input = |n: &str| -> u32 {
        match (n == "raw_iron", is_raw_food(n)) {
            (true, _) => if hungry { 1 } else { 3 },
            (_, true) => if hungry { 3 } else { 2 },
            _ => 0,
        }
    };
    let Some((in_idx, in_name, _)) = v.find_best(pick_input) else { return 0 };
    let Some((fuel_idx, fuel_name, _)) = v.find_best(|n| (fuel_value(n) * 10.0) as u32) else { return 0 };
    let have_in = v.slots.iter().find(|s| s.0 == in_idx).map_or(0, |s| s.2) as u32;
    let have_fuel = v.slots.iter().find(|s| s.0 == fuel_idx).map_or(0, |s| s.2) as u32;
    let per = fuel_value(&fuel_name);
    let n = have_in.min(8).min((have_fuel as f64 * per) as u32);
    if n == 0 {
        return 0;
    }
    let fuel_n = ((n as f64 / per).ceil() as u32).min(have_fuel);
    let Some((pos, placed)) = ensure_station(bot, "furnace").await else { return 0 };
    let mut b = bot.clone();
    let Some(h) = open_at(&mut b, pos).await else {
        if placed {
            take_back(bot, pos).await;
        }
        return 0;
    };
    // в окне печи: 0 сырьё, 1 топливо, 2 результат, дальше инвентарь игрока со сдвигом -6
    put_some(bot, &h, (in_idx - 6) as u16, 0, n).await;
    put_some(bot, &h, (fuel_idx - 6) as u16, 1, fuel_n).await;
    // ждём плавку, но не ценой жизни: уходим при уроне, враге рядом или закрытом окне
    let deadline = n * 200 + 80;
    let start_hp = bot.health();
    let mut waited = 0;
    while waited < deadline {
        wait_ticks(bot, 20).await;
        waited += 20;
        let open = bot.ecs.lock().get::<Inventory>(bot.entity).map_or(0, |i| i.id);
        if open != h.id() || bot.menu().slots().first().map_or(true, |s| s.is_empty()) {
            break;
        }
        if bot.health() < start_hp - 1.0 || threatened(bot) {
            tracing::info!("{} бросил плавку: опасность", bot.username());
            break;
        }
    }
    let out_before = View::of(bot).count(|x| x == "iron_ingot" || x.starts_with("cooked_"));
    let mut b = bot.clone();
    let h = if bot.ecs.lock().get::<Inventory>(bot.entity).map_or(0, |i| i.id) == h.id() {
        Some(h)
    } else {
        close(bot, h);
        open_at(&mut b, pos).await
    };
    if let Some(h) = h {
        // результат, остаток сырья и топлива: в печи при разборе ничего не должно остаться
        for s in [2, 0, 1] {
            click(bot, h.id(), QuickMoveClick::Left { slot: s });
        }
        wait_ticks(bot, 3).await;
        sync_back(bot);
        close(bot, h);
    }
    wait_ticks(bot, 2).await;
    resync(bot);
    wait_ticks(bot, 3).await;
    if placed {
        take_back(bot, pos).await;
    }
    let got = View::of(bot).count(|x| x == "iron_ingot" || x.starts_with("cooked_")) - out_before;
    tracing::info!("{} переплавил {in_name}: +{got}, сжёг {fuel_n}x {fuel_name}", bot.username());
    // ничего не вышло: вернуть 0, чтобы upkeep отложил плавку, а не крутил печь каждую секунду
    if got == 0 {
        return 0;
    }
    n
}

/// враг рядом по общей карте
fn threatened(bot: &Client) -> bool {
    let sh = crate::shared::shared();
    let pos = bot.position();
    let w = sh.world.read();
    w.players
        .iter()
        .any(|(n, s)| !sh.is_ours(n) && !s.invulnerable && s.at.elapsed() < Duration::from_secs(3) && s.pos.distance_to(&pos) < 24.0)
}
