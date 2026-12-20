use std::{cell::UnsafeCell, ops::RangeInclusive};

use azalea_block::{BlockState, BlockStates};
use azalea_inventory::Menu;
use nohash_hasher::IntMap;

use crate::auto_tool::best_tool_in_hotbar_for_block;

use super::costs::{place_block_value, tool_wear_cost, tool_wear_scale, BLOCK_BREAK_ADDITIONAL_PENALTY, PLACE_BLOCK_TICKS};

/// блоки, которые не жалко ставить под ноги: предмет -> блок
pub fn scaffold_block(item: azalea_registry::Item) -> Option<azalea_registry::Block> {
    use azalea_registry::{Block as B, Item as I};
    Some(match item {
        I::Cobblestone => B::Cobblestone,
        I::CobbledDeepslate => B::CobbledDeepslate,
        I::Dirt => B::Dirt,
        I::CoarseDirt => B::CoarseDirt,
        I::Netherrack => B::Netherrack,
        I::Andesite => B::Andesite,
        I::Diorite => B::Diorite,
        I::Granite => B::Granite,
        I::Tuff => B::Tuff,
        I::Blackstone => B::Blackstone,
        I::Stone => B::Stone,
        _ => return None,
    })
}

/// (индекс в хотбаре, блок) первого строительного блока
pub fn scaffold_in_hotbar(menu: &Menu) -> Option<(usize, azalea_registry::Block)> {
    menu.slots()[menu.hotbar_slots_range()]
        .iter()
        .enumerate()
        .find_map(|(i, s)| scaffold_block(s.kind()).map(|b| (i, b)))
}

pub struct MiningCache {
    /// цена поставить один блок в тиках; INFINITY, если в хотбаре нечего ставить
    pub place_cost: f32,
    block_state_id_costs: UnsafeCell<IntMap<u32, f32>>,
    inventory_menu: Option<Menu>,

    water_block_state_range: RangeInclusive<u32>,
    lava_block_state_range: RangeInclusive<u32>,

    falling_blocks: Vec<BlockState>,
}

impl MiningCache {
    pub fn new(inventory_menu: Option<Menu>) -> Self {
        let water_block_states = BlockStates::from(azalea_registry::Block::Water);
        let lava_block_states = BlockStates::from(azalea_registry::Block::Lava);

        let mut water_block_state_range_min = u32::MAX;
        let mut water_block_state_range_max = u32::MIN;
        for state in water_block_states {
            water_block_state_range_min = water_block_state_range_min.min(state.id);
            water_block_state_range_max = water_block_state_range_max.max(state.id);
        }
        let water_block_state_range = water_block_state_range_min..=water_block_state_range_max;

        let mut lava_block_state_range_min = u32::MAX;
        let mut lava_block_state_range_max = u32::MIN;
        for state in lava_block_states {
            lava_block_state_range_min = lava_block_state_range_min.min(state.id);
            lava_block_state_range_max = lava_block_state_range_max.max(state.id);
        }
        let lava_block_state_range = lava_block_state_range_min..=lava_block_state_range_max;

        let mut falling_blocks: Vec<BlockState> = vec![
            azalea_registry::Block::Sand.into(),
            azalea_registry::Block::RedSand.into(),
            azalea_registry::Block::Gravel.into(),
            azalea_registry::Block::Anvil.into(),
            azalea_registry::Block::ChippedAnvil.into(),
            azalea_registry::Block::DamagedAnvil.into(),
            // concrete powders
            azalea_registry::Block::WhiteConcretePowder.into(),
            azalea_registry::Block::OrangeConcretePowder.into(),
            azalea_registry::Block::MagentaConcretePowder.into(),
            azalea_registry::Block::LightBlueConcretePowder.into(),
            azalea_registry::Block::YellowConcretePowder.into(),
            azalea_registry::Block::LimeConcretePowder.into(),
            azalea_registry::Block::PinkConcretePowder.into(),
            azalea_registry::Block::GrayConcretePowder.into(),
            azalea_registry::Block::LightGrayConcretePowder.into(),
            azalea_registry::Block::CyanConcretePowder.into(),
            azalea_registry::Block::PurpleConcretePowder.into(),
            azalea_registry::Block::BlueConcretePowder.into(),
            azalea_registry::Block::BrownConcretePowder.into(),
            azalea_registry::Block::GreenConcretePowder.into(),
            azalea_registry::Block::RedConcretePowder.into(),
            azalea_registry::Block::BlackConcretePowder.into(),
        ];
        falling_blocks.sort_unstable_by_key(|block| block.id);

        // меньше блоков в руке: каждый дороже, чтобы не строить то, на что их не хватит
        let place_cost = inventory_menu.as_ref().map_or(f32::INFINITY, |menu| {
            let n: i32 = menu.slots()[menu.hotbar_slots_range()]
                .iter()
                .filter(|s| scaffold_block(s.kind()).is_some())
                .map(|s| s.count())
                .sum();
            if n <= 0 {
                f32::INFINITY
            } else {
                (PLACE_BLOCK_TICKS + place_block_value()) * (1. + 4. / n as f32)
            }
        });

        Self {
            place_cost,
            block_state_id_costs: UnsafeCell::new(IntMap::default()),
            inventory_menu,
            water_block_state_range,
            lava_block_state_range,
            falling_blocks,
        }
    }

    pub fn cost_for(&self, block: BlockState) -> f32 {
        let Some(inventory_menu) = &self.inventory_menu else {
            return f32::INFINITY;
        };

        // SAFETY: mining is single-threaded, so this is safe
        let block_state_id_costs = unsafe { &mut *self.block_state_id_costs.get() };

        if let Some(cost) = block_state_id_costs.get(&block.id) {
            *cost
        } else {
            let best_tool_result = best_tool_in_hotbar_for_block(block, inventory_menu);
            let mut cost = 1. / best_tool_result.percentage_per_tick;
            // износ: удар дорогим инструментом стоит ещё и времени на новый
            if let Some(tool) = inventory_menu.slots()[inventory_menu.hotbar_slots_range()].get(best_tool_result.index) {
                cost += tool_wear_cost(tool.kind()) * tool_wear_scale();
            }

            cost += BLOCK_BREAK_ADDITIONAL_PENALTY;

            block_state_id_costs.insert(block.id, cost);
            cost
        }
    }

    pub fn is_liquid(&self, block: BlockState) -> bool {
        self.water_block_state_range.contains(&block.id)
            || self.lava_block_state_range.contains(&block.id)
    }

    pub fn is_falling_block(&self, block: BlockState) -> bool {
        self.falling_blocks
            .binary_search_by_key(&block.id, |block| block.id)
            .is_ok()
    }
}
