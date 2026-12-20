//! ходы со стройкой: мост вперёд, столб вверх, ступенька из блока.
//! установка стоит mining_cache.place_cost (время + ценность блока), копание: время лучшим инструментом
//! плюс его износ. что дешевле, выбирает A*

use azalea_client::WalkDirection;
use azalea_core::{direction::CardinalDirection, position::BlockPos};

use super::{
    basic::{ascend_is_reached, execute_ascend_move},
    default_is_reached, Edge, ExecuteCtx, IsReachedCtx, MoveData, PathfinderCtx,
};
use crate::pathfinder::{astar, costs::*, world::is_block_state_solid};

pub fn place_move(ctx: &mut PathfinderCtx, node: BlockPos) {
    let place = ctx.mining_cache.place_cost;
    if !place.is_finite() {
        return;
    }
    bridge_move(ctx, node, place);
    pillar_move(ctx, node, place);
    step_move(ctx, node, place);
}

fn solid_now(ctx: &ExecuteCtx, pos: BlockPos) -> bool {
    ctx.instance.read().get_block_state(&pos).is_some_and(is_block_state_solid)
}

/// вперёд над пустотой: ставим пол перед собой
fn bridge_move(ctx: &mut PathfinderCtx, pos: BlockPos, place: f32) {
    for dir in CardinalDirection::iter() {
        let target = pos + BlockPos::new(dir.x(), 0, dir.z());
        let floor = target.down(1);
        // пол есть (это обычный шаг) или там вода/лава: строить некуда
        if ctx.world.is_block_solid(floor) || !ctx.world.is_block_passable(floor) {
            continue;
        }
        let pass = ctx.world.cost_for_passing(target, ctx.mining_cache);
        if pass == f32::INFINITY {
            continue;
        }
        ctx.edges.push(Edge {
            movement: astar::Movement {
                target,
                data: MoveData {
                    execute: &execute_bridge_move,
                    is_reached: &default_is_reached,
                },
            },
            cost: WALK_ONE_BLOCK_COST + place + pass,
        });
    }
}
fn execute_bridge_move(mut ctx: ExecuteCtx) {
    let target = ctx.target;
    if ctx.mine_while_at_start(target.up(1)) || ctx.mine_while_at_start(target) {
        return;
    }
    if !solid_now(&ctx, target.down(1)) {
        if !ctx.centered_at_start(0.25) {
            ctx.look_at(ctx.start.center());
            ctx.walk(WalkDirection::Forward);
            return;
        }
        ctx.walk(WalkDirection::None);
        ctx.place_at(target.down(1));
        return;
    }
    ctx.look_at(target.center());
    ctx.walk(WalkDirection::Forward);
}

/// вверх на месте: прыжок и блок под себя
fn pillar_move(ctx: &mut PathfinderCtx, pos: BlockPos, place: f32) {
    let head = ctx.world.cost_for_breaking_block(pos.up(2), ctx.mining_cache);
    if head == f32::INFINITY {
        return;
    }
    ctx.edges.push(Edge {
        movement: astar::Movement {
            target: pos.up(1),
            data: MoveData {
                execute: &execute_pillar_move,
                is_reached: &pillar_is_reached,
            },
        },
        cost: JUMP_PENALTY + *JUMP_ONE_BLOCK_COST + place + head,
    });
}
fn execute_pillar_move(mut ctx: ExecuteCtx) {
    let start = ctx.start;
    if ctx.mine_while_at_start(start.up(2)) {
        return;
    }
    if solid_now(&ctx, start) {
        // блок уже под ногами: ждём приземления
        ctx.walk(WalkDirection::None);
        return;
    }
    if !ctx.centered_at_start(0.2) && ctx.physics.on_ground {
        ctx.look_at(start.center());
        ctx.walk(WalkDirection::Forward);
        return;
    }
    ctx.walk(WalkDirection::None);
    let y = ctx.position.y - start.y as f64;
    if y >= 1.0 {
        // ноги выше клетки: блок не заденет хитбокс
        ctx.place_at(start);
    } else {
        // заранее смотрим под ноги, чтобы в верхней точке прыжка сразу кликнуть
        ctx.look_at_exact(start.center().down(0.5));
        if ctx.physics.on_ground {
            ctx.jump();
        }
    }
}
fn pillar_is_reached(ctx: IsReachedCtx) -> bool {
    BlockPos::from(ctx.position) == ctx.target && ctx.physics.on_ground
}

/// подъём на 1, когда ступеньки нет: ставим её и запрыгиваем
fn step_move(ctx: &mut PathfinderCtx, pos: BlockPos, place: f32) {
    for dir in CardinalDirection::iter() {
        let d = BlockPos::new(dir.x(), 0, dir.z());
        let step = pos + d;
        let target = step.up(1);
        // ступенька уже есть (обычный подъём) или там вода/лава
        if ctx.world.is_block_solid(step) || !ctx.world.is_block_passable(step) {
            continue;
        }
        let right = BlockPos::new(dir.right().x(), 0, dir.right().z());
        let has_support = [step.down(1), step + d, step + right, step - right]
            .iter()
            .any(|&b| ctx.world.is_block_solid(b));
        if !has_support {
            // в воздухе ступеньку не прилепить: это мост и столб
            continue;
        }
        let head = ctx.world.cost_for_breaking_block(pos.up(2), ctx.mining_cache);
        let pass = ctx.world.cost_for_passing(target, ctx.mining_cache);
        if head == f32::INFINITY || pass == f32::INFINITY {
            continue;
        }
        ctx.edges.push(Edge {
            movement: astar::Movement {
                target,
                data: MoveData {
                    execute: &execute_step_move,
                    is_reached: &ascend_is_reached,
                },
            },
            cost: SPRINT_ONE_BLOCK_COST + JUMP_PENALTY + *JUMP_ONE_BLOCK_COST + place + head + pass,
        });
    }
}
fn execute_step_move(mut ctx: ExecuteCtx) {
    let step = ctx.target.down(1);
    if !solid_now(&ctx, step) {
        if ctx.mine_while_at_start(ctx.start.up(2)) {
            return;
        }
        if !ctx.centered_at_start(0.3) {
            ctx.look_at(ctx.start.center());
            ctx.walk(WalkDirection::Forward);
            return;
        }
        ctx.walk(WalkDirection::None);
        ctx.place_at(step);
        return;
    }
    execute_ascend_move(ctx);
}
