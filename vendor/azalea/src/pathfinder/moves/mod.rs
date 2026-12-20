pub mod basic;
pub mod parkour;
pub mod place;

use std::{fmt::Debug, sync::Arc};

use crate::{auto_tool::best_tool_in_hotbar_for_block, JumpEvent, LookAtEvent};

use super::{
    astar,
    mining::{scaffold_in_hotbar, MiningCache},
    world::{is_block_state_passable, is_block_state_solid, CachedWorld},
};
use azalea_core::direction::Direction;
use azalea_client::{
    inventory::SetSelectedHotbarSlotEvent, mining::StartMiningBlockEvent, SprintDirection,
    StartSprintEvent, StartWalkEvent, WalkDirection,
};
use azalea_core::position::{BlockPos, Vec3};
use azalea_inventory::Menu;
use azalea_world::Instance;
use bevy_ecs::{
    entity::Entity,
    event::{Event, EventWriter},
};
use parking_lot::RwLock;

type Edge = astar::Edge<BlockPos, MoveData>;

pub type SuccessorsFn = fn(&mut PathfinderCtx, BlockPos);

pub fn default_move(ctx: &mut PathfinderCtx, node: BlockPos) {
    basic::basic_move(ctx, node);
    parkour::parkour_move(ctx, node);
    place::place_move(ctx, node);
}

/// поставить блок из руки, кликнув по грани опоры
#[derive(Event, Debug, Clone)]
pub struct PlaceBlockEvent {
    pub entity: Entity,
    /// опорный блок, по грани которого кликаем
    pub against: BlockPos,
    pub face: Direction,
    /// клетка, куда встанет блок: клиент ставит его у себя сразу, как ванильный
    pub target: BlockPos,
    pub block: azalea_registry::Block,
}

#[derive(Clone)]
pub struct MoveData {
    /// Use the context to determine what events should be sent to complete this
    /// movement.
    pub execute: &'static (dyn Fn(ExecuteCtx) + Send + Sync),
    /// Whether we've reached the target.
    pub is_reached: &'static (dyn Fn(IsReachedCtx) -> bool + Send + Sync),
}
impl Debug for MoveData {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("MoveData")
            // .field("move_kind", &self.move_kind)
            .finish()
    }
}

pub struct ExecuteCtx<'w1, 'w2, 'w3, 'w4, 'w5, 'w6, 'w7, 'a> {
    pub entity: Entity,
    /// The node that we're trying to reach.
    pub target: BlockPos,
    /// The last node that we reached.
    pub start: BlockPos,
    pub position: Vec3,
    pub physics: &'a azalea_entity::Physics,
    pub is_currently_mining: bool,
    pub instance: Arc<RwLock<Instance>>,
    pub menu: Menu,
    /// выбранный слот хотбара: блок ставится только из руки
    pub selected_slot: u8,

    pub look_at_events: &'a mut EventWriter<'w1, LookAtEvent>,
    pub sprint_events: &'a mut EventWriter<'w2, StartSprintEvent>,
    pub walk_events: &'a mut EventWriter<'w3, StartWalkEvent>,
    pub jump_events: &'a mut EventWriter<'w4, JumpEvent>,
    pub start_mining_events: &'a mut EventWriter<'w5, StartMiningBlockEvent>,
    pub set_selected_hotbar_slot_events: &'a mut EventWriter<'w6, SetSelectedHotbarSlotEvent>,
    pub place_block_events: &'a mut EventWriter<'w7, PlaceBlockEvent>,
}

impl ExecuteCtx<'_, '_, '_, '_, '_, '_, '_, '_> {
    /// поставить строительный блок в клетку cell. true, пока этим заняты (блока там ещё нет)
    pub fn place_at(&mut self, cell: BlockPos) -> bool {
        let eye = self.position.up(1.62);
        let hit = {
            let w = self.instance.read();
            let solid = |p: &BlockPos| w.get_block_state(p).is_some_and(is_block_state_solid);
            if solid(&cell) {
                return false;
            }
            // клик по грани F опоры ставит блок в опора + F: опора = cell - F. снизу удобнее всего
            [
                (Direction::Up, cell.down(1), 0.),
                (Direction::North, cell.south(1), 0.5),
                (Direction::South, cell.north(1), 0.5),
                (Direction::West, cell.east(1), 0.5),
                (Direction::East, cell.west(1), 0.5),
                (Direction::Down, cell.up(1), 1.),
            ]
            .into_iter()
            .filter(|(_, against, _)| solid(against))
            .map(|(face, against, bias)| {
                let n = face.normal();
                let c = against.center();
                let at = Vec3::new(c.x + n.x * 0.5, c.y + n.y * 0.5, c.z + n.z * 0.5);
                (face, against, at, at.distance_to(&eye) + bias)
            })
            .filter(|h| h.3 <= 4.5)
            .min_by(|a, b| a.3.total_cmp(&b.3))
        };
        let Some((face, against, at, _)) = hit else {
            // опереться не на что: ход невыполним, его снимет таймаут пасфайндера
            return true;
        };
        let Some((slot, block)) = scaffold_in_hotbar(&self.menu) else {
            return true;
        };
        if self.selected_slot != slot as u8 {
            // сначала слот, кликать в следующем тике: иначе сервер поставит то, что было в руке
            self.set_selected_hotbar_slot_events.send(SetSelectedHotbarSlotEvent {
                entity: self.entity,
                slot: slot as u8,
            });
            return true;
        }
        self.look_at_exact(at);
        self.place_block_events.send(PlaceBlockEvent {
            entity: self.entity,
            against,
            face,
            target: cell,
            block,
        });
        true
    }

    /// стоим ли в центре клетки start (с края при стройке можно сорваться)
    pub fn centered_at_start(&self, tolerance: f64) -> bool {
        let d = (self.start.center() - self.position).horizontal_distance_sqr().sqrt();
        BlockPos::from(self.position) == self.start && d < tolerance
    }

    pub fn look_at(&mut self, position: Vec3) {
        self.look_at_events.send(LookAtEvent {
            entity: self.entity,
            position: Vec3 {
                x: position.x,
                // look forward
                y: self.position.up(1.53).y,
                z: position.z,
            },
        });
    }

    pub fn look_at_exact(&mut self, position: Vec3) {
        self.look_at_events.send(LookAtEvent {
            entity: self.entity,
            position,
        });
    }

    pub fn sprint(&mut self, direction: SprintDirection) {
        self.sprint_events.send(StartSprintEvent {
            entity: self.entity,
            direction,
        });
    }

    pub fn walk(&mut self, direction: WalkDirection) {
        self.walk_events.send(StartWalkEvent {
            entity: self.entity,
            direction,
        });
    }

    pub fn jump(&mut self) {
        self.jump_events.send(JumpEvent {
            entity: self.entity,
        });
    }

    /// Returns whether this block could be mined.
    pub fn should_mine(&mut self, block: BlockPos) -> bool {
        let block_state = self
            .instance
            .read()
            .get_block_state(&block)
            .unwrap_or_default();
        if is_block_state_passable(block_state) {
            // block is already passable, no need to mine it
            return false;
        }

        true
    }

    /// Mine the block at the given position. Returns whether the block is being
    /// mined.
    pub fn mine(&mut self, block: BlockPos) -> bool {
        let block_state = self
            .instance
            .read()
            .get_block_state(&block)
            .unwrap_or_default();
        if is_block_state_passable(block_state) {
            // block is already passable, no need to mine it
            return false;
        }

        let best_tool_result = best_tool_in_hotbar_for_block(block_state, &self.menu);

        self.set_selected_hotbar_slot_events
            .send(SetSelectedHotbarSlotEvent {
                entity: self.entity,
                slot: best_tool_result.index as u8,
            });

        self.is_currently_mining = true;

        self.walk(WalkDirection::None);
        self.look_at_exact(block.center());
        self.start_mining_events.send(StartMiningBlockEvent {
            entity: self.entity,
            position: block,
        });

        true
    }

    /// Mine the given block, but make sure the player is standing at the start
    /// of the current node first.
    pub fn mine_while_at_start(&mut self, block: BlockPos) -> bool {
        let horizontal_distance_from_start = (self.start.center() - self.position)
            .horizontal_distance_sqr()
            .sqrt();
        let at_start_position =
            BlockPos::from(self.position) == self.start && horizontal_distance_from_start < 0.25;

        if self.should_mine(block) {
            if at_start_position {
                self.mine(block);
            } else {
                self.look_at(self.start.center());
                self.walk(WalkDirection::Forward);
            }
            true
        } else {
            false
        }
    }
}

pub struct IsReachedCtx<'a> {
    /// The node that we're trying to reach.
    pub target: BlockPos,
    /// The last node that we reached.
    pub start: BlockPos,
    pub position: Vec3,
    pub physics: &'a azalea_entity::Physics,
}

/// Returns whether the entity is at the node and should start going to the
/// next node.
#[must_use]
pub fn default_is_reached(
    IsReachedCtx {
        position, target, ..
    }: IsReachedCtx,
) -> bool {
    BlockPos::from(position) == target
}

pub struct PathfinderCtx<'a> {
    pub edges: &'a mut Vec<Edge>,
    pub world: &'a CachedWorld,
    pub mining_cache: &'a MiningCache,
}
