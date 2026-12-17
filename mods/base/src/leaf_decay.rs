use std::collections::{HashSet, VecDeque};

use weft_sdk::*;

static LEAVES: Tag = Tag::named("leaves");
static SUPPORT: Tag = Tag::named("leaf_support");
const DISTANCE: u8 = 7;

pub fn leaves(block: BlockBuilder<'_>) -> BlockBuilder<'_> {
    block
        .prop("persistent", ["false", "true"])
        .placement(|_, state| state.set("persistent", "true"))
        .on_neighbor(|e| {
            let w = e.world();
            if w.prop(e.pos(), "persistent") == Some("false") {
                schedule(&w, e.pos());
            }
        })
        .on_scheduled(decay)
}

pub fn support(block: BlockBuilder<'_>) -> BlockBuilder<'_> {
    block.tag(SUPPORT.name()).on_break(|w, change| {
        fell(w, change);
        walk(w, change.pos, |pos, _| {
            if w.prop(pos, "persistent") == Some("false") {
                schedule(w, pos);
            }
            false
        });
    })
}

static AXE: Tag = Tag::named("tools/axe");

fn fell(w: &World, cut: &BlockChange) {
    if cut.player == 0
        || (cut.item != 0 && !AXE.on_item(cut.item))
        || w.frame().is_some()
        || state_prop(cut.state, "placed") != Some("false")
        || state_prop(cut.state, "axis") != Some("y")
        || w.key(cut.player, &keys::SNEAK).held != 0
    {
        return;
    }
    let Some(player) = w.entity(cut.player) else { return };
    let mut top = cut.pos.above();
    while w.block_loaded(top) == Some(cut.state) {
        if top.y - cut.pos.y > 32 || w.parts(top).len() != 1 {
            return;
        }
        top = top.above();
    }
    if top == cut.pos.above()
        || !w
            .block_loaded(top)
            .is_some_and(|s| LEAVES.on_block(s) && state_prop(s, "persistent") == Some("false"))
    {
        return;
    }
    let away = cut.pos.center() - player.pos;
    let (axis, dx, dz) = if away.x.abs() > away.z.abs() { ("x", away.x.signum() as i32, 0) } else { ("z", 0, away.z.signum() as i32) };
    let length = top.y - cut.pos.y - 1;
    // Keep the swing clear of builds and unloaded cells. Natural foliage can decay in place.
    for i in 1..=length {
        for j in 1..=length {
            let Some(s) = w.block_loaded(cut.pos.offset(i * dx, j, i * dz)) else { return };
            if s != 0 && !(LEAVES.on_block(s) && state_prop(s, "persistent") == Some("false") && j > 1) {
                return;
            }
        }
    }
    // Tip together, then let the falling blocks land independently on uneven ground.
    for height in 1..=length {
        let pos = cut.pos.offset(0, height, 0);
        let id = w.fall_block(pos);
        if id == 0 {
            break;
        }
        if let Some(body) = w.in_space(id) {
            body.prop_set(BlockPos::ZERO, "axis", axis);
        }
        let to = cut.pos.offset(height * dx, 1, height * dz);
        w.body_move_to(id, block_floor(to), 6 + length as u32);
        for dir in Dir::ALL {
            let at = pos + dir.offset();
            if w.prop(at, "persistent") == Some("false") {
                schedule(w, at);
            }
        }
    }
}

fn schedule(w: &World, p: BlockPos) {
    w.schedule_tick(p, 20 + (w.random() % 41) as u32);
}

fn decay(event: &mut BlockEvent) {
    let (w, pos) = (event.world(), event.pos());
    if w.prop(pos, "persistent") != Some("false") {
        return;
    }
    let mut unloaded = false;
    let held = walk(&w, pos, |_, state| {
        unloaded |= state.is_none();
        state.is_some_and(|s| SUPPORT.on_block(s))
    });
    if !held && unloaded {
        schedule(&w, pos);
    } else if !held {
        w.part_remove(pos, event.state());
    }
}

fn walk(w: &World, start: BlockPos, mut visit: impl FnMut(BlockPos, Option<u32>) -> bool) -> bool {
    let mut pending = VecDeque::from([(start, 0u8)]);
    let mut seen = HashSet::from([start]);
    while let Some((pos, distance)) = pending.pop_front() {
        for dir in Dir::ALL {
            let at = pos + dir.offset();
            if seen.insert(at) {
                let state = w.block_loaded(at);
                if visit(at, state) {
                    return true;
                }
                if distance + 1 < DISTANCE && state.is_some_and(|s| LEAVES.on_block(s)) {
                    pending.push_back((at, distance + 1));
                }
            }
        }
    }
    false
}
