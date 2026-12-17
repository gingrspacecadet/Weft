//! Terrain made on the GPU (`shaders/terrain.wgsl`, its layout in `gpu_layout::terrain`): the dimension's terrain description and a
//! batch of cube positions go up, blocks, biomes and columns come back a couple of frames later,
//! and the rest of generation (the dimension's generator, trees, ores, structures, light) is
//! finished on the CPU workers. Integer math only on both sides, so a cube is the same bits
//! whoever made it (`core:terrain_check` compares every one).

use std::collections::VecDeque;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use weft_abi::entry_kind as entries;

use crossbeam_channel::{Receiver, Sender};
use glam::IVec3;
use weft_abi::{TerrainColumn, expr as ek};
use weft_noise::fixed::{salt, seed32};
use weft_render::{Backend, BufferId, Cmd, CommandList, ComputeDesc, PipelineId, usage};

use crate::content::{Content, content};
use crate::server::area::{self, AreaFill};
use crate::server::terrain::Expr;
use crate::world::Cube;

use crate::gpu_layout::terrain::{self as layout, binding, d, strata, words};

const OUT_WORDS: usize = words::OUT as usize;
/// Words per job: the cube's position and one unused.
const JOB_WORDS: usize = 4;
/// Cubes per frame at most.
const BATCH: usize = 4096;
/// Distant terrain tiles per frame at most (`lod`).
const LOD_BATCH: usize = 64;

pub static GPU_CUBES: AtomicU64 = AtomicU64::new(0);
pub static GPU_MISMATCHES: AtomicU64 = AtomicU64::new(0);

/// A cube for the GPU to make.
pub struct Job {
    pub epoch: u64,
    pub dim: u32,
    pub seed: u64,
    pub pos: IVec3,
    pub edits: Arc<Vec<AreaFill>>,
    pub done: Sender<super::terrain::Made>,
}

/// What `terrain.wgsl` reads for dimension `dim`; `None` when the GPU cannot make it.
pub fn describe(c: &Content, dim: u32, seed: u64) -> Option<Vec<i32>> {
    let def = &c.dims[dim as usize];
    let t = def.terrain.as_ref().filter(|_| def.builtin.is_none())?;
    if c.states.len() > 65536 {
        return None;
    }
    let mut w = vec![0i32; d::LEN as usize];
    let mut put = |at: u32, v: i32| w[at as usize] = v;
    put(d::STONE, t.stone as i32);
    put(d::BASE, t.base);
    if let Some((level, water)) = t.sea {
        put(d::HAS_SEA, 1);
        put(d::SEA, level);
        put(d::WATER, water as i32);
    }
    if let Some(caves) = &t.caves {
        put(d::HAS_CAVES, 1);
        put(d::LAVA, caves.lava as i32);
        put(d::LAVA_FROM, caves.lava_from);
        put(d::LAVA_TO, caves.lava_to);
    }
    put(d::FIELDS, t.fields.len() as i32);
    put(d::FEATURES, t.features.len() as i32);
    put(d::RULES, t.rules.len() as i32);
    put(d::CAVE_BIOMES, t.cave_biomes.len() as i32);
    put(d::STRATA, -1);
    for (i, (_, salt)) in layout::SEEDS.iter().enumerate() {
        put(d::SEEDS + i as u32, seed32(seed, *salt) as i32);
    }
    // The records of fields, features and rules; their steps and conditions go after them.
    w[d::FIELD_OFF as usize] = w.len() as i32;
    let at = w.len();
    let fw = words::FIELD as usize;
    w.resize(at + t.fields.len() * fw, 0);
    for (i, f) in t.fields.iter().enumerate() {
        let (start, len) = steps(&mut w, &f.expr, seed);
        w[at + i * fw..at + (i + 1) * fw].copy_from_slice(&[start, len]);
    }
    w[d::FEAT_OFF as usize] = w.len() as i32;
    let at = w.len();
    let fw = words::FEATURE as usize;
    w.resize(at + t.features.len() * fw, 0);
    for (i, f) in t.features.iter().enumerate() {
        let (height, mask) = (steps(&mut w, &f.height, seed), f.mask.as_ref().map_or((0, 0), |m| steps(&mut w, m, seed)));
        w[at + i * fw..at + (i + 1) * fw].copy_from_slice(&[height.0, height.1, mask.0, mask.1]);
    }
    w[d::RULE_OFF as usize] = w.len() as i32;
    let at = w.len();
    let rw = words::RULE as usize;
    w.resize(at + t.rules.len() * rw, 0);
    let opt = |v: Option<u32>| v.map_or(-1, |v| v as i32);
    for (i, r) in t.rules.iter().enumerate() {
        let conditions = w.len() as i32;
        for &(field, from, to) in &r.ranges {
            w.extend_from_slice(&[field as i32, from, to]);
        }
        let under = r.under.map_or((-1, 0), |(b, n)| (b as i32, n));
        let deep = r.deep_top.map_or((-1, 0), |(b, y)| (b as i32, y));
        let bare = r.bare_above.map_or((0, 0), |y| (1, y));
        let rule: [i32; words::RULE as usize] = [
            r.biome as i32,
            r.height.0,
            r.height.1,
            conditions,
            r.ranges.len() as i32,
            opt(r.top),
            opt(r.filler),
            r.depth,
            under.0,
            under.1,
            deep.0,
            deep.1,
            opt(r.ice),
            bare.0,
            bare.1,
        ];
        w[at + i * rw..at + (i + 1) * rw].copy_from_slice(&rule);
    }
    w[d::CAVE_OFF as usize] = w.len() as i32;
    for (k, b) in t.cave_biomes.iter().enumerate() {
        let cave: [i32; words::CAVE as usize] =
            [b.biome as i32, b.depth, b.size, b.threshold, seed32(seed, weft_noise::fixed::salt::CAVE_BIOME ^ k as u64) as i32];
        w.extend_from_slice(&cave);
    }
    if let Some(strata) = strata_record(c, seed, t.stone) {
        let at = w.len() as i32;
        w[d::STRATA as usize] = at;
        w.extend(strata);
    }
    Some(w)
}

fn strata_record(c: &Content, seed: u64, stone: u32) -> Option<[i32; strata::LEN as usize]> {
    let block = |name: &str| c.state_by_name(name).map(|s| s as i32).unwrap_or(-1);
    let granite = block("base:granite");
    if granite < 0 || block("base:limestone") != stone as i32 {
        return None;
    }
    let biome = |name: &str| {
        c.biomes
            .iter()
            .position(|b| b.name == name || b.name.ends_with(&format!(":{name}")))
            .map(|i| i as i32)
            .unwrap_or(-1)
    };
    let seed = |salt: u64| seed32(seed, salt) as i32;
    let mut record = [0; strata::LEN as usize];
    for (word, value) in [
        (strata::GRANITE, granite),
        (strata::MARBLE, block("base:marble")),
        (strata::SANDSTONE, block("base:sandstone")),
        (strata::SNOW, block("base:snow")),
        (strata::DIRT, block("base:dirt")),
        (strata::COARSE_DIRT, block("base:coarse_dirt")),
        (strata::SNOWY_GRASS, block("base:snowy_grass")),
        (strata::GRASS, block("base:grass")),
        (strata::SAND, block("base:sand")),
        (strata::GRAVEL, block("base:gravel")),
        (strata::CLIMB_SEED, seed(salt::CLIMB)),
        (strata::WORN_SEED, seed(salt::WORN)),
        (strata::BEACH, biome("beach")),
        (strata::MOUNTAINS, biome("mountains")),
        (strata::HIGHLANDS, biome("highlands")),
        (strata::PEAKS, biome("peaks")),
        (strata::SNOWY_PEAKS, biome("snowy_peaks")),
        (strata::DESERT, biome("desert")),
        (strata::SNOWY_PLAINS, biome("snowy_plains")),
        (strata::RIDGES_SEED, seed(salt::RIDGES)),
        (strata::BASALT, block("base:basalt")),
        (strata::OCEAN, biome("ocean")),
        (strata::EDGE_SEED, seed(salt::STRATA_EDGE)),
        (strata::MARBLE_SEED, seed(salt::STRATA_MARBLE)),
        (strata::SAND_SEED, seed(salt::STRATA_SAND)),
    ] {
        record[word as usize] = value;
    }
    Some(record)
}

/// Appends the steps of `e` (the noise seeds made from `seed`); returns where they start and how many.
fn steps(w: &mut Vec<i32>, e: &Expr, seed: u64) -> (i32, i32) {
    let start = w.len() as i32;
    for s in &e.0 {
        let noisy = matches!(s.kind, ek::NOISE | ek::SITE | ek::ERODE);
        w.extend_from_slice(&[s.kind as i32, if noisy { seed32(seed, s.salt) as i32 } else { 0 }, s.a, s.b, s.c]);
    }
    (start, e.0.len() as i32)
}

#[derive(Default)]
struct Slot {
    desc: Option<(BufferId, usize)>,
    desc_key: Option<(u32, u64)>,
    jobs: Option<(BufferId, usize)>,
    /// Two, so the next batch goes into one while what came back in the other is read.
    out: [Option<(BufferId, usize)>; 2],
    /// Which `out` the batch in flight writes.
    flight_out: usize,
    flight: Vec<Job>,
    /// What came back, while workers still read it.
    reading: [Option<Arc<Readback>>; 2],
    /// The same for distant terrain tiles (`lod`), read back right away (a few kilobytes each).
    lod_desc: Option<(BufferId, usize)>,
    lod_desc_key: Option<u64>,
    lod_jobs: Option<(BufferId, usize)>,
    lod_out: Option<(BufferId, usize)>,
    lod_flight: Vec<super::lod::LodJob>,
}

/// A frame slot's output buffer as workers read it, straight from where the GPU wrote it.
struct Readback(*const u32, usize);

// The buffer is neither written nor freed while anyone holds this (`Slot::reading`).
unsafe impl Send for Readback {}
unsafe impl Sync for Readback {}

impl Readback {
    fn cube(&self, i: usize) -> &[u32] {
        assert!((i + 1) * OUT_WORDS <= self.1);
        unsafe { std::slice::from_raw_parts(self.0.add(i * OUT_WORDS), OUT_WORDS) }
    }
}

/// The main thread's end: dispatches batches into the frame and hands what came back to the
/// workers.
pub struct GpuTerrain {
    pipeline: Option<PipelineId>,
    lod_pipeline: Option<PipelineId>,
    lod_openings: Option<PipelineId>,
    pub far_lod_pipeline: Option<PipelineId>,
    rx: Receiver<Job>,
    queue: VecDeque<Job>,
    /// Distant terrain tiles asked for (`lod::Lod`).
    pub lod_tx: Sender<super::lod::LodJob>,
    pub lod_shader: Option<u64>,
    lod_rx: Receiver<super::lod::LodJob>,
    lod_queue: VecDeque<super::lod::LodJob>,
    slots: Vec<Slot>,
    /// (dim, seed) and its description, for cubes and for tiles.
    desc: Option<((u32, u64), Vec<i32>)>,
    /// Set once the pipeline works: the terrain thread sends jobs here instead of to the CPU.
    pub on: Arc<AtomicBool>,
}

/// The terrain's pipelines: label and entry point.
const PIPELINES: [(&str, &str); 2] = [("terrain", "generate"), ("terrain lod", "lod")];
const LOD_OPENINGS: (&str, &str) = ("terrain lod openings", "lod_openings");
const FAR_LOD_PIPELINE: (&str, &str) = ("far terrain lod", "lod_far");

fn split_lod(shader: &weft_render::Shader) -> bool {
    shader
        .module
        .entry_points
        .iter()
        .any(|e| e.name == LOD_OPENINGS.1)
}

fn far_lod_enabled() -> bool {
    !crate::app::api::launch_options().contains_key("legacy-lod")
}

impl GpuTerrain {
    /// Its pipelines compiled ahead on another thread (`Backend::precompile`), from the title
    /// screen on: a phone's driver needs most of a minute for them the first time.
    pub fn precompile(gpu: &mut dyn Backend, assets: &crate::assets::Assets) {
        if !enabled() {
            return;
        }
        match Self::shader(assets) {
            Ok(s) => {
                for (label, entry) in PIPELINES
                    .into_iter()
                    .chain(split_lod(&s).then_some(LOD_OPENINGS))
                    .chain(far_lod_enabled().then_some(FAR_LOD_PIPELINE))
                {
                    gpu.precompile(&ComputeDesc { label, shader: &s, entry });
                }
            }
            Err(e) => log::error!("terrain shader: {e}"),
        }
    }

    // Not a shader packs may replace: it has to make the CPU's blocks exactly.
    fn shader(assets: &crate::assets::Assets) -> Result<weft_render::Shader, String> {
        crate::packs::engine_shader(assets, "terrain.wgsl", &layout::prelude()).map_err(|e| e.0)
    }

    pub fn new(gpu: &mut dyn Backend, assets: &crate::assets::Assets, rx: Receiver<Job>, on: Arc<AtomicBool>) -> GpuTerrain {
        let pipelines = Self::shader(assets).and_then(|s| {
            let mut create = |(label, entry)| {
                gpu.create_compute(&ComputeDesc { label, shader: &s, entry })
                    .map_err(|e| e.0)
            };
            let terrain = create(PIPELINES[0])?;
            let lod = match create(PIPELINES[1]) {
                Ok(lod) => lod,
                Err(e) => {
                    gpu.destroy_pipeline(terrain);
                    return Err(e);
                }
            };
            let openings = match split_lod(&s).then(|| create(LOD_OPENINGS)).transpose() {
                Ok(p) => p,
                Err(e) => {
                    gpu.destroy_pipeline(lod);
                    gpu.destroy_pipeline(terrain);
                    return Err(e);
                }
            };
            let far = far_lod_enabled()
                .then(|| {
                    create(FAR_LOD_PIPELINE)
                        .inspect_err(|e| log::warn!("far LOD compute: {e}"))
                        .ok()
                })
                .flatten();
            Ok((terrain, lod, openings, far, s.hash))
        });
        let (pipeline, lod_pipeline, lod_openings, far_lod_pipeline, lod_shader) = match pipelines {
            Ok((p, l, openings, far, hash)) => (Some(p), Some(l), openings, far, Some(hash)),
            Err(e) => {
                log::error!("terrain on the GPU unavailable, generating on the CPU: {e}");
                (None, None, None, None, None)
            }
        };
        on.store(pipeline.is_some() && enabled(), Ordering::Relaxed);
        let (lod_tx, lod_rx) = crossbeam_channel::unbounded();
        GpuTerrain {
            pipeline,
            lod_pipeline,
            lod_openings,
            far_lod_pipeline,
            rx,
            queue: VecDeque::new(),
            lod_tx,
            lod_shader,
            lod_rx,
            lod_queue: VecDeque::new(),
            slots: Vec::new(),
            desc: None,
            on,
        }
    }

    /// Frees its buffers, once the workers reading them are done.
    pub fn destroy(&mut self, gpu: &mut dyn Backend) {
        for s in self.slots.drain(..) {
            while s.reading.iter().flatten().any(|r| Arc::strong_count(r) > 1) {
                std::thread::yield_now();
            }
            for (b, _) in [s.desc, s.jobs, s.out[0], s.out[1], s.lod_desc, s.lod_jobs, s.lod_out]
                .into_iter()
                .flatten()
            {
                gpu.destroy_buffer(b);
            }
        }
        for p in [self.pipeline.take(), self.lod_pipeline.take(), self.lod_openings.take(), self.far_lod_pipeline.take()]
            .into_iter()
            .flatten()
        {
            gpu.destroy_pipeline(p);
        }
    }

    /// Takes in what the GPU finished in this slot's last frame and records the next batches.
    pub fn frame(&mut self, gpu: &mut dyn Backend, list: &mut CommandList, slot: usize) {
        let Some(pipeline) = self.pipeline else { return };
        self.on.store(enabled(), Ordering::Relaxed);
        while self.slots.len() < gpu.frames_in_flight() {
            self.slots.push(Slot::default());
        }
        self.cubes(gpu, list, slot, pipeline);
        self.tiles(gpu, list, slot);
    }

    /// Distant terrain tiles: what came back goes to the workers to mesh, the next ones go up.
    fn tiles(&mut self, gpu: &mut dyn Backend, list: &mut CommandList, slot: usize) {
        use super::lod::LOD_WORDS_PER_TILE;
        use layout::lod;
        let Some(surface) = self.lod_pipeline else { return };
        let s = &mut self.slots[slot];
        if !s.lod_flight.is_empty() {
            let (out, _) = s.lod_out.unwrap();
            let words: &[u32] = bytemuck::cast_slice(&gpu.mapped(out)[..s.lod_flight.len() * LOD_WORDS_PER_TILE * 4]);
            for (i, job) in s.lod_flight.drain(..).enumerate() {
                super::lod::made(job, words[i * LOD_WORDS_PER_TILE..(i + 1) * LOD_WORDS_PER_TILE].to_vec());
            }
        }
        self.lod_queue.extend(self.lod_rx.try_iter());
        let Some(first) = self.lod_queue.front() else { return };
        let key = first.description().0;
        let mut batch = Vec::new();
        while batch.len() < LOD_BATCH
            && self
                .lod_queue
                .front()
                .is_some_and(|j| j.description().0 == key)
        {
            batch.push(self.lod_queue.pop_front().unwrap());
        }
        let mut jobs = vec![0i32; batch.len() * JOB_WORDS];
        log::debug!(target: "load", "lod dispatch {} tiles", batch.len());
        for (i, j) in batch.iter().enumerate() {
            let o = j.key.origin();
            jobs[i * JOB_WORDS..i * JOB_WORDS + 3].copy_from_slice(&[o.x, o.y, j.key.level as i32]);
        }
        let words = batch[0].description().1;
        let desc = sized(gpu, &mut s.lod_desc, words.len() * 4, usage::STORAGE | usage::HOST, "terrain lod desc");
        if s.lod_desc_key != Some(key) {
            gpu.mapped(desc)[..words.len() * 4].copy_from_slice(bytemuck::cast_slice(words));
            s.lod_desc_key = Some(key);
        }
        let jobs_buf = sized(gpu, &mut s.lod_jobs, LOD_BATCH * JOB_WORDS * 4, usage::STORAGE | usage::HOST, "terrain lod jobs");
        gpu.mapped(jobs_buf)[..jobs.len() * 4].copy_from_slice(bytemuck::cast_slice(&jobs));
        let openings = self
            .lod_openings
            .filter(|_| words[d::HAS_CAVES as usize] != 0 && batch.iter().any(|j| 1u32 << j.key.level <= lod::CAVE_REACH));
        let scratch = if openings.is_some() { (lod::SAMPLES * lod::SCRATCH_WORDS) as usize } else { 0 };
        let tile_words = LOD_WORDS_PER_TILE + scratch;
        let out = sized(gpu, &mut s.lod_out, LOD_BATCH * tile_words * 4, usage::STORAGE | usage::READBACK, "terrain lod out");
        let groups = lod::SIDE.div_ceil(lod::GROUP_SIDE);
        let tiles = batch.len() as u32;
        // Resource packs with the original single-pass kernel dispatch one workgroup per tile.
        let (x, y, z) = if self.lod_openings.is_some() { (groups, groups, tiles) } else { (tiles, 1, 1) };
        for pipeline in std::iter::once(surface).chain(openings) {
            list.push(Cmd::SetPipeline(pipeline));
            list.bind(binding::DESC, desc);
            list.bind(binding::JOBS, jobs_buf);
            list.bind(binding::OUT, out);
            list.push_constants(&tiles);
            list.push(Cmd::Dispatch { x, y, z });
            list.push(Cmd::Barrier);
        }
        s.lod_flight = batch;
    }

    /// Cubes: what came back goes to the workers to finish, the next batch goes up.
    fn cubes(&mut self, gpu: &mut dyn Backend, list: &mut CommandList, slot: usize, pipeline: PipelineId) {
        let s = &mut self.slots[slot];
        if !s.flight.is_empty() {
            let (out, _) = s.out[s.flight_out].unwrap();
            let words: &[u32] = bytemuck::cast_slice(&gpu.mapped(out)[..s.flight.len() * OUT_WORDS * 4]);
            let back = Arc::new(Readback(words.as_ptr(), words.len()));
            // A column's cubes come together: what they share is worked out first, once.
            let mut columns: rustc_hash::FxHashMap<(i32, i32), Vec<(usize, Job)>> = Default::default();
            for (i, job) in s.flight.drain(..).enumerate() {
                columns
                    .entry((job.pos.x, job.pos.z))
                    .or_default()
                    .push((i, job));
            }
            // Unpacked on threads of their own (the other pools are busy while loading): the
            // slot waits for it.
            for ((x, z), jobs) in columns {
                let back = back.clone();
                unpacking().spawn(move || {
                    // Surface columns are independent of cube height. Cave biomes aren't.
                    let cols = unpack_columns(back.cube(jobs[0].0));
                    let made: Vec<_> = jobs
                        .into_iter()
                        .map(|(i, job)| (job, unpack(back.cube(i))))
                        .collect();
                    drop(back);
                    crate::background().spawn(move || {
                        crate::features::warm(content(), made[0].0.dim, made[0].0.seed, x, z);
                        for (job, cube) in made {
                            finish(job, cube, cols.clone());
                        }
                    });
                });
            }
            s.reading[s.flight_out] = Some(back);
        }
        for r in &mut s.reading {
            if r.as_ref().is_some_and(|r| Arc::strong_count(r) == 1) {
                *r = None;
            }
        }
        let Some(next) = (0..2).find(|&k| s.reading[k].is_none()) else { return };
        self.queue.extend(self.rx.try_iter());
        let Some(first) = self.queue.front() else { return };
        let key = (first.dim, first.seed);
        if self.desc.as_ref().is_none_or(|d| d.0 != key) {
            let Some(words) = describe(content(), key.0, key.1) else {
                // The terrain thread asked for a dimension the GPU cannot make: done by the CPU.
                for job in self.queue.drain(..) {
                    crate::background().spawn(move || cpu(job));
                }
                return;
            };
            self.desc = Some((key, words));
        }
        let (_, words) = self.desc.as_ref().unwrap();
        let mut batch = Vec::new();
        while batch.len() < BATCH && self.queue.front().is_some_and(|j| (j.dim, j.seed) == key) {
            batch.push(self.queue.pop_front().unwrap());
        }
        let mut jobs = vec![0i32; batch.len() * JOB_WORDS];
        for (i, j) in batch.iter().enumerate() {
            jobs[i * JOB_WORDS..i * JOB_WORDS + 3].copy_from_slice(&j.pos.to_array());
        }
        let desc = sized(gpu, &mut s.desc, words.len() * 4, usage::STORAGE | usage::HOST, "terrain desc");
        if s.desc_key != Some(key) {
            gpu.mapped(desc)[..words.len() * 4].copy_from_slice(bytemuck::cast_slice(words));
            s.desc_key = Some(key);
        }
        let jobs_buf = sized(gpu, &mut s.jobs, BATCH * JOB_WORDS * 4, usage::STORAGE | usage::HOST, "terrain jobs");
        gpu.mapped(jobs_buf)[..jobs.len() * 4].copy_from_slice(bytemuck::cast_slice(&jobs));
        let out = sized(gpu, &mut s.out[next], BATCH * OUT_WORDS * 4, usage::STORAGE | usage::READBACK, "terrain out");
        s.flight_out = next;
        list.push(Cmd::SetPipeline(pipeline));
        list.bind(binding::DESC, desc);
        list.bind(binding::JOBS, jobs_buf);
        list.bind(binding::OUT, out);
        list.push_constants(&[batch.len() as u32]);
        list.push(Cmd::Dispatch { x: batch.len() as u32, y: 1, z: 1 });
        crate::diag::TERRAIN_GPU.add(batch.len() as u64);
        list.push(Cmd::Barrier);
        s.flight = batch;
    }
}

fn unpacking() -> &'static rayon::ThreadPool {
    static POOL: crate::Pool = crate::Pool::new();
    crate::pool(&POOL, "terrain unpack", 4, true)
}

fn enabled() -> bool {
    let c = content();
    c.game
        .catalog
        .ids(entries::CONFIG)
        .get("core:terrain_gpu")
        .is_none_or(|&id| crate::config::get(id) != 0.0)
}

fn checking() -> bool {
    let c = content();
    c.game
        .catalog
        .ids(entries::CONFIG)
        .get("core:terrain_check")
        .is_some_and(|&id| crate::config::get(id) != 0.0)
}

/// A buffer of at least `bytes`, made again when too small.
fn sized(gpu: &mut dyn Backend, slot: &mut Option<(BufferId, usize)>, bytes: usize, usage: u32, label: &str) -> BufferId {
    match *slot {
        Some((b, size)) if size >= bytes => b,
        old => {
            if let Some((b, _)) = old {
                gpu.destroy_buffer(b);
            }
            let b = gpu.create_buffer(bytes.max(4) as u64, usage, label);
            *slot = Some((b, bytes));
            b
        }
    }
}

/// The CPU's way, for jobs the GPU cannot take.
fn cpu(job: Job) {
    let c = content();
    let mut cube = crate::server::dim::generate(c, job.dim, job.seed, job.pos);
    done(c, job, &mut cube);
}

fn unpack_columns(w: &[u32]) -> Arc<[TerrainColumn; 256]> {
    use crate::gpu_layout::terrain::out;
    let biomes: &[u16] = bytemuck::cast_slice(&w[out::COLUMN_BIOMES as usize..]);
    Arc::new(std::array::from_fn(|i| TerrainColumn { height: w[out::HEIGHTS as usize + i] as i32, biome: u32::from(biomes[i]) }))
}

fn unpack(w: &[u32]) -> (Vec<u32>, [u16; 256]) {
    use crate::gpu_layout::terrain::out;
    let blocks = bytemuck::cast_slice::<u32, u16>(&w[..out::BIOMES as usize])
        .iter()
        .copied()
        .map(u32::from)
        .collect();
    let biomes = bytemuck::cast_slice(&w[out::BIOMES as usize..out::HEIGHTS as usize])
        .try_into()
        .unwrap();
    (blocks, biomes)
}

fn finish(job: Job, (blocks, biomes): (Vec<u32>, [u16; 256]), cols: Arc<[TerrainColumn; 256]>) {
    let t = std::time::Instant::now();
    let c = content();
    let mut cube = crate::server::dim::finish_generated(c, job.dim, job.seed, job.pos, blocks, biomes, Some(cols), false);
    GPU_CUBES.fetch_add(1, Ordering::Relaxed);
    if checking() {
        let want = crate::server::dim::generate(c, job.dim, job.seed, job.pos);
        let differs = (0..4096).find(|&i| cube.get(i) != want.get(i));
        let biome_differs = (0..256).find(|&i| cube.biome(i % 16, i / 16) != want.biome(i % 16, i / 16));
        // Light too, against the way it was done before (lit as it will be below).
        let mut lit = cube.clone();
        area::catch_up(&job.edits, job.pos, &mut lit);
        let mut old = lit.clone();
        crate::world::light::prelight(c, &mut lit, c.dims[job.dim as usize].sky_light);
        crate::world::light::prelight_reference(c, &mut old, c.dims[job.dim as usize].sky_light);
        let light_differs = (0..4096).find(|&i| lit.light(i) != old.light(i));
        if let Some(i) = light_differs {
            if GPU_MISMATCHES.fetch_add(1, Ordering::Relaxed) < 8 {
                log::warn!("prelight differs at cube {} block {i}: {:#x} instead of {:#x}", job.pos, lit.light(i), old.light(i));
            }
        }
        if differs.is_some() || biome_differs.is_some() {
            if GPU_MISMATCHES.fetch_add(1, Ordering::Relaxed) < 8 {
                match differs {
                    Some(i) => log::warn!("GPU terrain differs at cube {} block {i}: {} instead of {}", job.pos, cube.get(i), want.get(i)),
                    None => log::warn!("GPU terrain differs at cube {} in biomes", job.pos),
                }
            }
        }
    }
    done(c, job, &mut cube);
    crate::diag::TERRAIN_FINISHED.add(1);
    crate::diag::TERRAIN_FINISH_NS.add(t.elapsed().as_nanos() as u64);
}

fn done(c: &Content, job: Job, cube: &mut Cube) {
    crate::server::dim::prepare(c, job.dim, &job.edits, job.pos, cube);
    let _ = job
        .done
        .send((job.epoch, job.pos, std::mem::replace(cube, Cube::uniform(0, 0))));
}
