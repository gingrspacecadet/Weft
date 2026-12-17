//! World saves.
//!
//! Only cubes that changed after generation are written: the generator is deterministic, so an
//! untouched cube is cheaper to regenerate than to read back. Cubes go into region files of 8^3
//! cubes: a 512-entry (offset, length) header followed by LZ4 blobs appended at the end.
//!
//! Block states are stored as world ids. `ids.txt` maps them to names, so adding or removing mods
//! never shifts what is stored on disk; runtime ids are remapped through the palette on load.

use std::fs::{File, OpenOptions};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::rc::Rc;

use glam::IVec3;
use rustc_hash::{FxHashMap, FxHashSet};

use crate::app::{Ctx, Request};
use crate::content::{AIR, Content};
use crate::screens::{BuildCx, Screen, back_button, bound_button, button, frame, label, on_off};
use crate::ui::text::{self, Arg};
use crate::ui::{Kind, Style, Ui};
use crate::world::Cube;

mod region_index;
use region_index::RegionIndex;

pub(crate) const REGION: i32 = 8;
const ENTRIES: usize = (REGION * REGION * REGION) as usize;

/// Save layout version: worlds of another one are not opened (no conversions before release).
pub const SAVE_FORMAT: u32 = 3;

#[derive(Clone, Debug)]
pub struct WorldMeta {
    pub dir: PathBuf,
    /// `SAVE_FORMAT` of the build that wrote it.
    pub format: u32,
    pub name: String,
    pub seed: u64,
    pub last_played: u64,
    pub times: Vec<(String, u64)>,
    /// What `/time` moved each dimension's time of day by.
    pub day_offsets: Vec<(String, i64)>,
    /// Each dimension's weather by name, and the tick it changes.
    pub weather: Vec<(String, String, u64)>,
    /// Timers on each dimension (`Host::timer`): when, the event, its value.
    pub timers: Vec<(String, u64, String, Vec<u8>)>,
    /// Players given a permission level: their key and the level.
    pub ops: Vec<(String, u32)>,
    /// Area edits per dimension (`server::area::AreaFill::spec`), in order.
    pub edits: Vec<(String, String)>,
    /// Cubes kept loaded per dimension (`server::forced`).
    pub forced: Vec<(String, String)>,
    pub world_spawn: Option<[i32; 3]>,
    pub spawn_radius: u32,
    pub next_entity: u64,
    /// The world's settings (`config_scope::WORLD`: game rules, `/rule`).
    pub configs: Vec<(String, f64)>,
    /// Mods (id, version) the world was last played with.
    pub mods: Vec<(String, String)>,
    /// What a player new to the world starts in.
    pub game_mode: crate::world::GameMode,
    /// Its owner may use commands (the player on this machine; a server's operators are `ops`).
    pub cheats: bool,
}

pub fn now_secs() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

impl WorldMeta {
    pub fn load(dir: &Path) -> Option<WorldMeta> {
        let src = std::fs::read_to_string(dir.join("world.txt")).ok()?;
        let mut m = WorldMeta {
            dir: dir.to_path_buf(),
            format: 1,
            name: String::new(),
            seed: 0,
            last_played: 0,
            times: Vec::new(),
            world_spawn: None,
            spawn_radius: 0,
            day_offsets: Vec::new(),
            ops: Vec::new(),
            weather: Vec::new(),
            timers: Vec::new(),
            edits: Vec::new(),
            forced: Vec::new(),
            next_entity: 1,
            configs: Vec::new(),
            mods: Vec::new(),
            game_mode: crate::world::GameMode::SURVIVAL,
            cheats: true,
        };
        for (_, k, v) in crate::kv::pairs(&src) {
            match k {
                "name" => m.name = v.to_string(),
                "format" => m.format = v.parse().unwrap_or(1),
                "seed" => m.seed = v.parse().unwrap_or(0),
                "last_played" => m.last_played = v.parse().unwrap_or(0),
                "world_spawn" => {
                    m.world_spawn = v
                        .split_whitespace()
                        .map(str::parse)
                        .collect::<Result<Vec<i32>, _>>()
                        .ok()
                        .and_then(|a| a.try_into().ok())
                }
                "spawn_radius" => m.spawn_radius = v.parse::<u32>().unwrap_or(0).min(32767),
                "next_entity" => m.next_entity = v.parse().unwrap_or(1),
                "game_mode" => m.game_mode = crate::world::GameMode::parse(v).unwrap_or_default(),
                "cheats" => m.cheats = v != "false",
                _ => {
                    if let Some(d) = k.strip_prefix("weather.") {
                        let w: Vec<&str> = v.split_whitespace().collect();
                        if let [name, until] = w[..] {
                            m.weather
                                .push((d.to_string(), name.to_string(), until.parse().unwrap_or(0)));
                        }
                    } else if let Some(d) = k.strip_prefix("timer.") {
                        let d = d.rsplit_once('.').map_or(d, |(d, _)| d);
                        let w: Vec<&str> = v.split_whitespace().collect();
                        if let [at, event, ref data @ ..] = w[..] {
                            let data = data.first().unwrap_or(&"");
                            let bytes = (0..data.len() / 2)
                                .filter_map(|i| u8::from_str_radix(&data[i * 2..i * 2 + 2], 16).ok())
                                .collect();
                            m.timers
                                .push((d.to_string(), at.parse().unwrap_or(0), event.to_string(), bytes));
                        }
                    } else if let Some(key) = k.strip_prefix("op.") {
                        m.ops.push((key.to_string(), v.parse().unwrap_or(0)));
                    } else if let Some(d) = k.strip_prefix("day_offset.") {
                        m.day_offsets.push((d.to_string(), v.parse().unwrap_or(0)));
                    } else if let Some(d) = k.strip_prefix("time.") {
                        m.times.push((d.to_string(), v.parse().unwrap_or(0)));
                    } else if let Some(d) = k.strip_prefix("edit.") {
                        // `edit.<dimension>.<n>`: the dimension's name has a colon, not a dot.
                        let d = d.rsplit_once('.').map_or(d, |(d, _)| d);
                        m.edits.push((d.to_string(), v.to_string()));
                    } else if let Some(d) = k.strip_prefix("forced.") {
                        let d = d.rsplit_once('.').map_or(d, |(d, _)| d);
                        m.forced.push((d.to_string(), v.to_string()));
                    } else if let Some(r) = k.strip_prefix("config.") {
                        m.configs.push((r.to_string(), v.parse().unwrap_or(0.0)));
                    } else if let Some(id) = k.strip_prefix("mod.") {
                        m.mods.push((id.to_string(), v.to_string()));
                    }
                }
            }
        }
        Some(m)
    }

    pub fn save(&self) {
        let mut s = format!(
            "format = {}\nname = {}\nseed = {}\nlast_played = {}\nnext_entity = {}\n",
            self.format, self.name, self.seed, self.last_played, self.next_entity
        );
        for (d, weather, until) in &self.weather {
            s.push_str(&format!("weather.{d} = {weather} {until}\n"));
        }
        for (i, (d, at, event, data)) in self.timers.iter().enumerate() {
            let hex: String = data.iter().map(|b| format!("{b:02x}")).collect();
            s.push_str(&format!(
                "timer.{d}.{i} = {at} {event} {hex}
"
            ));
        }
        for (key, level) in &self.ops {
            s.push_str(&format!("op.{key} = {level}\n"));
        }
        if let Some([x, y, z]) = self.world_spawn {
            s.push_str(&format!("world_spawn = {x} {y} {z}\n"));
        }
        if self.spawn_radius != 0 {
            s.push_str(&format!("spawn_radius = {}\n", self.spawn_radius));
        }
        for (d, t) in &self.day_offsets {
            s.push_str(&format!("day_offset.{d} = {t}\n"));
        }
        for (d, t) in &self.times {
            s.push_str(&format!("time.{d} = {t}\n"));
        }
        for (i, (d, e)) in self.edits.iter().enumerate() {
            s.push_str(&format!("edit.{d}.{i} = {e}\n"));
        }
        for (i, (d, f)) in self.forced.iter().enumerate() {
            s.push_str(&format!("forced.{d}.{i} = {f}\n"));
        }
        for (r, v) in &self.configs {
            s.push_str(&format!("config.{r} = {v}\n"));
        }
        for (id, v) in &self.mods {
            s.push_str(&format!("mod.{id} = {v}\n"));
        }
        s.push_str(&format!("game_mode = {}\ncheats = {}\n", self.game_mode.name(), self.cheats));
        let _ = std::fs::create_dir_all(&self.dir);
        // Whole or not at all: a crash in the middle must not leave half of it.
        let tmp = self.dir.join("world.new");
        if let Err(e) = std::fs::write(&tmp, s).and_then(|_| std::fs::rename(&tmp, self.dir.join("world.txt"))) {
            log::error!("saving world info: {e}");
        }
    }

    /// Mods the world was played with that are not loaded now, as "id version".
    pub fn missing_mods(&self, c: &Content) -> Vec<String> {
        self.mods
            .iter()
            .filter(|(id, _)| !c.mods.iter().any(|m| &m.id == id))
            .map(|(id, v)| format!("{id} {v}"))
            .collect()
    }
}

pub fn list(saves: &Path) -> Vec<WorldMeta> {
    let mut v: Vec<WorldMeta> = std::fs::read_dir(saves)
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|e| WorldMeta::load(&e.path()))
        .collect();
    v.sort_by(|a, b| b.last_played.cmp(&a.last_played));
    v
}

pub fn create(saves: &Path, name: &str, seed: u64) -> WorldMeta {
    let base = folder_name(name);
    let mut dir = saves.join(&base);
    let mut n = 1;
    while dir.exists() {
        n += 1;
        dir = saves.join(format!("{base}_{n}"));
    }
    let m = WorldMeta {
        dir,
        format: SAVE_FORMAT,
        name: name.to_string(),
        seed,
        last_played: now_secs(),
        times: Vec::new(),
        world_spawn: None,
        spawn_radius: 0,
        day_offsets: Vec::new(),
        ops: Vec::new(),
        weather: Vec::new(),
        timers: Vec::new(),
        edits: Vec::new(),
        forced: Vec::new(),
        next_entity: 1,
        configs: Vec::new(),
        mods: Vec::new(),
        game_mode: crate::world::GameMode::SURVIVAL,
        cheats: true,
    };
    m.save();
    m
}

/// The folder `create` gives a world called `name`, if it is free.
fn folder_name(name: &str) -> String {
    let base: String = name
        .chars()
        .map(|c| if c.is_alphanumeric() || c == '-' || c == '_' { c } else { '_' })
        .collect();
    if base.is_empty() { "world".to_string() } else { base }
}

/// Whether this is the world a new one called the same would overwrite: one in the folder of its
/// own name. A folder somebody renamed or copied a world into still has the name inside, and
/// isn't to go because of it.
pub fn in_own_folder(w: &WorldMeta) -> bool {
    w.dir
        .file_name()
        .is_some_and(|f| f.to_string_lossy() == folder_name(&w.name))
}

/// Seed from user text: numbers are used as is, anything else is hashed.
/// A seed the way `parse_seed` takes it back.
pub fn shown_seed(seed: u64) -> String {
    (seed as i64).to_string()
}

pub fn parse_seed(s: &str) -> u64 {
    let s = s.trim();
    if s.is_empty() {
        return weft_noise::mix(now_secs() ^ (std::process::id() as u64) << 32);
    }
    s.parse::<i64>().map(|v| v as u64).unwrap_or_else(|_| {
        crate::world::mix(
            s.bytes()
                .fold(0u64, |h, b| h.wrapping_mul(31).wrapping_add(b as u64)),
        )
    })
}

// ---------------------------------------------------------------- id table

pub struct IdTable {
    names: Vec<String>,
    to_runtime: Vec<u32>,
    to_world: FxHashMap<u32, u32>,
    dirty: bool,
}

impl IdTable {
    pub fn load(dir: &Path, c: &Content) -> IdTable {
        let names: Vec<String> = std::fs::read_to_string(dir.join("ids.txt"))
            .map(|s| s.lines().map(str::to_string).collect())
            .unwrap_or_default();
        let mut missing = Vec::new();
        let to_runtime: Vec<u32> = names
            .iter()
            .map(|n| {
                // Earlier saves filled a large block's other cells with directional placeholders.
                // The owner's shape reconstructs those entries when its cube loads.
                if n == "core:covered" || n.starts_with("core:covered[") {
                    return AIR;
                }
                c.state_by_name(n).unwrap_or_else(|| {
                    missing.push(n.clone());
                    AIR
                })
            })
            .collect();
        if !missing.is_empty() {
            log::warn!("world contains {} block states from missing mods (shown as air): {}", missing.len(), missing.join(", "));
        }
        let to_world = to_runtime
            .iter()
            .enumerate()
            .filter(|(i, r)| **r != AIR || names[*i] == "core:air")
            .map(|(i, &r)| (r, i as u32))
            .collect();
        IdTable { names, to_runtime, to_world, dirty: false }
    }

    pub fn world_id(&mut self, c: &Content, runtime: u32) -> u32 {
        if let Some(&w) = self.to_world.get(&runtime) {
            return w;
        }
        let w = self.names.len() as u32;
        self.names.push(c.state_name(runtime));
        self.to_runtime.push(runtime);
        self.to_world.insert(runtime, w);
        self.dirty = true;
        w
    }

    pub fn runtime_id(&self, world: u32) -> u32 {
        self.to_runtime.get(world as usize).copied().unwrap_or(AIR)
    }

    pub fn save(&mut self, dir: &Path) {
        if self.dirty {
            let _ = std::fs::write(dir.join("ids.txt"), self.names.join("\n"));
            self.dirty = false;
        }
    }
}

// ---------------------------------------------------------------- region files

struct Region {
    file: File,
    header: Vec<(u32, u32)>,
}

impl Region {
    fn open(path: &Path) -> std::io::Result<Region> {
        if let Some(d) = path.parent() {
            std::fs::create_dir_all(d)?;
        }
        let mut file = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(path)?;
        let len = file.metadata()?.len();
        let mut header = vec![(0u32, 0u32); ENTRIES];
        if len >= (ENTRIES * 8) as u64 {
            let mut raw = vec![0u8; ENTRIES * 8];
            file.read_exact(&mut raw)?;
            for (i, h) in header.iter_mut().enumerate() {
                let o = u32::from_le_bytes(raw[i * 8..i * 8 + 4].try_into().unwrap());
                let l = u32::from_le_bytes(raw[i * 8 + 4..i * 8 + 8].try_into().unwrap());
                *h = (o, l);
            }
        } else {
            file.write_all(&vec![0u8; ENTRIES * 8])?;
        }
        let mut region = Region { file, header };
        region.compact(path, len)?;
        Ok(region)
    }

    /// New versions of a cube go at the end, so old ones pile up: once more than half of a file
    /// is that, it is written again with what is in use. Whole or not at all.
    fn compact(&mut self, path: &Path, len: u64) -> std::io::Result<()> {
        let head = (ENTRIES * 8) as u64;
        let used: u64 = self.header.iter().map(|h| h.1 as u64).sum();
        if len <= (used + head) * 2 + (1 << 20) {
            return Ok(());
        }
        let tmp = path.with_extension("compact");
        let mut out = File::create(&tmp)?;
        out.write_all(&vec![0u8; ENTRIES * 8])?;
        let mut header = vec![(0u32, 0u32); ENTRIES];
        let mut at = head as u32;
        for i in 0..ENTRIES {
            if let Some(data) = self.read(i) {
                out.write_all(&data)?;
                header[i] = (at, data.len() as u32);
                at += data.len() as u32;
            }
        }
        out.seek(SeekFrom::Start(0))?;
        for (o, l) in &header {
            out.write_all(&o.to_le_bytes())?;
            out.write_all(&l.to_le_bytes())?;
        }
        drop(out);
        // Windows won't replace an open file: this one is reopened for it.
        let placeholder = File::open(&tmp)?;
        self.file = placeholder;
        std::fs::rename(&tmp, path)?;
        self.file = OpenOptions::new().read(true).write(true).open(path)?;
        self.header = header;
        log::info!("{}: {} KB of old versions dropped", path.display(), (len - at as u64) / 1024);
        Ok(())
    }

    fn read(&mut self, i: usize) -> Option<Vec<u8>> {
        let (o, l) = self.header[i];
        if l == 0 {
            return None;
        }
        let mut buf = vec![0u8; l as usize];
        self.file.seek(SeekFrom::Start(o as u64)).ok()?;
        self.file.read_exact(&mut buf).ok()?;
        Some(buf)
    }

    fn write(&mut self, i: usize, data: &[u8]) -> std::io::Result<()> {
        let end = self.file.seek(SeekFrom::End(0))?;
        if end + data.len() as u64 > u32::MAX as u64 {
            return Err(std::io::Error::other("region file over 4 GB until it is reopened and compacted"));
        }
        self.file.write_all(data)?;
        self.file.seek(SeekFrom::Start((i * 8) as u64))?;
        self.file.write_all(&(end as u32).to_le_bytes())?;
        self.file.write_all(&(data.len() as u32).to_le_bytes())?;
        self.header[i] = (end as u32, data.len() as u32);
        Ok(())
    }
}

pub struct Storage {
    pub meta: WorldMeta,
    pub ids: IdTable,
    regions: FxHashMap<(u32, IVec3), Region>,
    dim_dirs: Vec<PathBuf>,
    /// Region files on disk, listed once: most cubes were never saved, and asking the file
    /// system about each of them costs far more than generating it.
    on_disk: FxHashSet<(u32, IVec3)>,
    /// Per dimension, the cubes saved: what differs from generation (clients generate the
    /// rest themselves).
    saved: Vec<FxHashSet<IVec3>>,
    region_indices: Vec<RegionIndex>,
    /// What was last written for a cube this session: an unchanged one is not appended again.
    last_written: FxHashMap<(u32, IVec3), u64>,
    /// Per dimension, what distant terrain needs of the saved cubes (`lod_tops`).
    pub lod: Vec<crate::server::lod_tops::DimTops>,
}

fn region_of(cube: IVec3) -> (IVec3, usize) {
    let r = IVec3::new(cube.x.div_euclid(REGION), cube.y.div_euclid(REGION), cube.z.div_euclid(REGION));
    let l = cube - r * REGION;
    (r, ((l.y * REGION + l.z) * REGION + l.x) as usize)
}

impl Storage {
    pub fn open(mut meta: WorldMeta, c: &Content) -> Storage {
        meta.mods = c
            .mods
            .iter()
            .map(|m| (m.id.clone(), m.version.clone()))
            .collect();
        let ids = IdTable::load(&meta.dir, c);
        let dim_dirs: Vec<PathBuf> = c
            .dims
            .iter()
            .map(|d| meta.dir.join("dims").join(d.name.replace(':', "_")))
            .collect();
        let mut on_disk = FxHashSet::default();
        let mut saved = vec![FxHashSet::default(); dim_dirs.len()];
        let region_indices = dim_dirs
            .iter()
            .zip(&mut saved)
            .enumerate()
            .map(|(dim, (dir, saved))| {
                RegionIndex::open(
                    dir,
                    |r| {
                        on_disk.insert((dim as u32, r));
                    },
                    |pos| {
                        saved.insert(pos);
                    },
                )
            })
            .collect();
        let lod = dim_dirs
            .iter()
            .map(|dir| crate::server::lod_tops::DimTops::read(&dir.join("lod.bin"), &mut |w| ids.runtime_id(w)))
            .collect();
        Storage {
            meta,
            ids,
            regions: FxHashMap::default(),
            dim_dirs,
            on_disk,
            saved,
            region_indices,
            last_written: FxHashMap::default(),
            lod,
        }
    }

    fn region(&mut self, dim: u32, r: IVec3) -> Option<&mut Region> {
        if !self.regions.contains_key(&(dim, r)) {
            let path = self.dim_dirs[dim as usize].join(format!("r.{}.{}.{}.bin", r.x, r.y, r.z));
            match Region::open(&path) {
                Ok(reg) => {
                    if self.regions.len() > 64 {
                        self.regions.clear();
                    }
                    self.regions.insert((dim, r), reg);
                    self.on_disk.insert((dim, r));
                }
                Err(e) => {
                    log::error!("opening {}: {e}", path.display());
                    return None;
                }
            }
        }
        self.regions.get_mut(&(dim, r))
    }

    fn region_exists(&self, dim: u32, r: IVec3) -> bool {
        self.on_disk.contains(&(dim, r))
    }

    /// Cubes of dimension `dim` that were saved.
    pub fn saved(&self, dim: u32) -> &FxHashSet<IVec3> {
        &self.saved[dim as usize]
    }

    pub fn lod_columns(&mut self, dim: u32) -> Vec<crate::server::lod_tops::LodColumn> {
        let lod = &mut self.lod[dim as usize];
        if lod.request(crate::content::content(), dim, self.meta.seed) { lod.columns.values().cloned().collect() } else { Vec::new() }
    }

    /// The cube and the serialized entities that were in it.
    pub fn load(&mut self, dim: u32, pos: IVec3) -> Option<(Cube, Vec<u8>)> {
        let (r, i) = region_of(pos);
        if !self.region_exists(dim, r) {
            return None;
        }
        let raw = self.region(dim, r)?.read(i)?;
        let data = lz4_flex::decompress_size_prepended(&raw).ok()?;
        let len = u32::from_le_bytes(data.get(..4)?.try_into().ok()?) as usize;
        let ids = &self.ids;
        let cube = Cube::read(&mut data.get(4..4 + len)?, |w| ids.runtime_id(w));
        if cube.is_none() {
            log::error!("corrupt cube {pos} in dimension {dim}, regenerating it");
        }
        Some((cube?, data[4 + len..].to_vec()))
    }

    pub fn save(&mut self, c: &Content, dim: u32, pos: IVec3, cube: &Cube, around: &crate::server::lod_tops::Around, entities: &[u8]) {
        if !c.dims[dim as usize].saved {
            return;
        }
        let mut buf = Vec::new();
        let mut cube = cube.clone();
        cube.compact();
        let mut map: FxHashMap<u32, u32> = FxHashMap::default();
        for &s in cube
            .palette()
            .iter()
            .chain(cube.all_extras().flat_map(|(_, parts)| parts))
            .chain(
                cube.layouts()
                    .flat_map(|(_, layout)| layout.covers.iter().map(|p| &p.state)),
            )
        {
            map.insert(s, self.ids.world_id(c, s));
        }
        buf.extend_from_slice(&[0; 4]);
        cube.write(&mut buf, |s| map[&s]);
        let len = (buf.len() - 4) as u32;
        buf[..4].copy_from_slice(&len.to_le_bytes());
        buf.extend_from_slice(entities);
        let hash = {
            use std::hash::{Hash, Hasher};
            let mut h = rustc_hash::FxHasher::default();
            buf.hash(&mut h);
            h.finish()
        };
        if self.last_written.get(&(dim, pos)) == Some(&hash) {
            return;
        }
        let packed = lz4_flex::compress_prepend_size(&buf);
        let (r, i) = region_of(pos);
        let Some(reg) = self.region(dim, r) else { return };
        if let Err(e) = reg.write(i, &packed) {
            log::error!("saving cube {pos}: {e}");
            self.regions.remove(&(dim, r));
            self.region_indices[dim as usize].changed(r);
            return;
        }
        self.last_written.insert((dim, pos), hash);
        self.region_indices[dim as usize].changed(r);
        self.saved[dim as usize].insert(pos);
        let seed = self.meta.seed;
        self.lod[dim as usize].saved(c, dim, seed, pos, &cube, around);
    }

    pub fn flush(&mut self) {
        let c = crate::content::content();
        for (dim, tops) in self.lod.iter_mut().enumerate() {
            let ids = &mut self.ids;
            tops.write(&self.dim_dirs[dim].join("lod.bin"), &mut |s| ids.world_id(c, s));
        }
        self.ids.save(&self.meta.dir);
        self.meta.last_played = now_secs();
        self.meta.save();
        for r in self.regions.values_mut() {
            let _ = r.file.flush();
        }
        for (dim, index) in self.region_indices.iter_mut().enumerate() {
            index.flush(&self.dim_dirs[dim], |pos| self.regions.get(&(dim as u32, pos)));
        }
    }

    pub fn player_path(&self, name: &str) -> PathBuf {
        let safe: String = name
            .chars()
            .map(|c| if c.is_alphanumeric() { c } else { '_' })
            .collect();
        self.meta.dir.join("players").join(format!("{safe}.txt"))
    }
}

// ---------------------------------------------------------------- screens

/// Asks before a world is deleted; deleting moves it to `saves/.trash` so a misclick is recoverable.
pub struct ConfirmDelete {
    world: WorldMeta,
}

impl Screen for ConfirmDelete {
    fn name(&self) -> &str {
        "core:confirm_delete"
    }

    fn build(&mut self, ui: &mut Ui, cx: &BuildCx) {
        let name = self.world.name.clone();
        frame(ui, cx, "world.delete.title", |ui| {
            label(ui, cx, "world.delete.question", &[Arg::Text(name)], "default");
            label(ui, cx, "world.delete.note", &[], "dim");
            ui.container(Style::row().gap(6.0), |ui| {
                let dir = self.world.dir.clone();
                button(ui, cx, "world.delete", &[], 145.0, move |c| {
                    if let (Some(parent), Some(leaf)) = (dir.parent(), dir.file_name()) {
                        let trash = parent.join(".trash");
                        let _ = std::fs::create_dir_all(&trash);
                        let target = trash.join(format!("{}-{}", leaf.to_string_lossy(), now_secs()));
                        // The screen promised it can be got back, so failing means keeping it.
                        if let Err(e) = std::fs::rename(&dir, &target) {
                            log::error!("could not move {} to the trash, it stays where it is: {e}", dir.display());
                        } else {
                            c.requests.push(Request::Close);
                        }
                    }
                    c.requests.push(Request::Close);
                });
                back_button(ui, cx, "menu.cancel", &[], 145.0, |c| c.requests.push(Request::Close));
            });
        });
    }
}

struct WorldEdit {
    world: WorldMeta,
    cheats: Rc<std::cell::Cell<bool>>,
}

impl WorldEdit {
    fn new(world: WorldMeta) -> Self {
        crate::config::load_world(&world.configs);
        Self { cheats: Rc::new(std::cell::Cell::new(world.cheats)), world }
    }
}

impl Screen for WorldEdit {
    fn name(&self) -> &str {
        "core:world_edit"
    }

    fn build(&mut self, ui: &mut Ui, cx: &BuildCx) {
        frame(ui, cx, "world.edit", |ui| {
            label(ui, cx, "world.name", &[], "default");
            let name = ui.add(Kind::input(&self.world.name, 32), Style::default().h(18.0).w(240.0));
            ui.set_id(name, "name");
            let hardcore = is_hardcore(&self.world);
            let (cheats, shown) = (self.cheats.clone(), self.cheats.clone());
            let toggle = bound_button(
                ui,
                240.0,
                move || ("world.cheats".into(), vec![on_off(shown.get() && !hardcore)]),
                move |_| {
                    if !hardcore {
                        cheats.set(!cheats.get());
                    }
                },
            );
            if let Kind::Button { enabled, .. } = &mut ui.nodes[toggle].kind {
                *enabled = !hardcore;
            }
            let rules = button(ui, cx, "world.rules", &[], 240.0, |c| c.requests.push(Request::Screen("core:world_rules".into())));
            if let Kind::Button { enabled, .. } = &mut ui.nodes[rules].kind {
                *enabled = !hardcore;
            }
            let world = self.world.clone();
            button(ui, cx, "world.delete", &[], 240.0, move |c| {
                c.requests
                    .push(Request::Open(Box::new(ConfirmDelete { world: world.clone() })));
            });
            ui.container(Style::row().gap(6.0), |ui| {
                let (world, cheats) = (self.world.clone(), self.cheats.clone());
                button(ui, cx, "menu.done", &[], 117.0, move |c| {
                    if let Some(mut latest) = WorldMeta::load(&world.dir) {
                        if let Some(name) = c.input_text("name").filter(|s| !s.trim().is_empty()) {
                            latest.name = name.trim().replace(['\r', '\n'], " ");
                        }
                        if !hardcore {
                            latest.cheats = cheats.get();
                            let edited = crate::config::world_values();
                            latest
                                .configs
                                .retain(|(name, _)| crate::config::by_name(name).is_none());
                            latest.configs.extend(edited);
                        }
                        latest.save();
                    }
                    c.requests.push(Request::Close);
                });
                back_button(ui, cx, "menu.cancel", &[], 117.0, |c| c.requests.push(Request::Close));
            });
        });
    }
}

/// Opening a world played with mods that are not loaded now: their blocks and items are lost and
/// players in their dimensions start at the spawn, so the player decides.
pub struct MissingMods {
    pub world: WorldMeta,
    pub missing: Vec<String>,
}

impl Screen for MissingMods {
    fn name(&self) -> &str {
        "core:missing_mods"
    }

    fn build(&mut self, ui: &mut Ui, cx: &BuildCx) {
        frame(ui, cx, "world.missing_mods.title", |ui| {
            label(ui, cx, "world.missing_mods.question", &[Arg::Text(self.world.name.clone())], "default");
            for m in &self.missing {
                ui.text(text::plain(m), "button");
            }
            label(ui, cx, "world.missing_mods.note", &[], "dim");
            ui.container(Style::row().gap(6.0), |ui| {
                let world = self.world.clone();
                let go = button(ui, cx, "world.missing_mods.continue", &[], 145.0, move |c| {
                    c.requests.push(Request::StartWorldAnyway(world.clone()))
                });
                ui.set_id(go, "continue");
                back_button(ui, cx, "menu.cancel", &[], 145.0, |c| c.requests.push(Request::Close));
            });
        });
    }
}

#[derive(Default)]
pub struct WorldSelect {
    /// The world's folder: a deleted one is simply no longer there.
    selected: Option<PathBuf>,
}

impl Screen for WorldSelect {
    fn name(&self) -> &str {
        "core:worlds"
    }

    /// Like the title screen: the buttons down a bar on the left, the worlds as pictures filling
    /// the rest, each with its name and game mode; the rest of what is known of it in its tooltip.
    fn build(&mut self, ui: &mut Ui, cx: &BuildCx) {
        let worlds = list(&cx.settings.saves_dir());
        let selected = worlds
            .iter()
            .position(|w| self.selected.as_ref() == Some(&w.dir));
        ui.root_style(Style::default().stretch());
        ui.panel("background", Style::row().grow().stretch(), |ui| {
            ui.panel("sidebar", Style::default().w(180.0).pad(12.0).gap(4.0).stretch(), |ui| {
                // As wide as the bar, whatever the language says.
                let t = label(ui, cx, "world.select", &[], "title");
                if let Some(t) = ui.text_mut(t) {
                    t.wrap = false;
                    let chars = cx.lang.get("world.select").chars().count().max(1) as f32;
                    t.scale = (156.0 / (chars * 6.0)).clamp(1.0, 3.0);
                }
                ui.spacer();
                let sel = selected.and_then(|i| worlds.get(i)).cloned();
                ui.container(Style::row().gap(4.0), |ui| {
                    let world = sel.clone();
                    let play = button(ui, cx, "world.play", &[], 131.0, move |c| {
                        if let Some(w) = &world {
                            enter(c, w);
                        }
                    });
                    let edit = crate::mods_screen::icon_button(ui, cx, "button", "menu_editor", "world.edit", &[], move |c| {
                        if let Some(w) = &sel {
                            c.requests
                                .push(Request::Open(Box::new(WorldEdit::new(w.clone()))));
                        }
                    });
                    ui.set_id(play, "play");
                    ui.set_id(edit, "edit");
                    ui.nodes[edit].style = Style::default().size(21.0, 20.0).center();
                    for id in [play, edit] {
                        if let Kind::Button { enabled, .. } = &mut ui.nodes[id].kind {
                            *enabled = selected.is_some();
                        }
                    }
                });
                button(ui, cx, "world.create", &[], 156.0, |c| c.requests.push(Request::Screen("core:create_world".into())));
                let dir = cx.settings.run_dir.join("saves");
                let open = button(ui, cx, "world.folder", &[], 156.0, move |_| crate::packs::open_folder(&dir));
                ui.set_id(open, "saves_folder");
                ui.add(Kind::Container { class: None }, Style::default().h(6.0));
                back_button(ui, cx, "menu.back", &[], 156.0, |c| c.requests.push(Request::Close));
            });
            // As many pictures to a row as fit.
            let free = cx.size.x - 180.0 - 2.0 * 12.0;
            let columns = (((free + TILE_GAP) / (TILE_W + TILE_GAP)).floor() as usize).max(1);
            let list = ui.container(
                Style::default()
                    .grow()
                    .pad(12.0)
                    .gap(TILE_GAP)
                    .self_align(crate::ui::Align::Stretch)
                    .scroll(),
                |ui| {
                    if worlds.is_empty() {
                        label(ui, cx, "world.empty", &[], "dim");
                    }
                    for (row, line) in worlds.chunks(columns).enumerate() {
                        ui.container(Style::row().gap(TILE_GAP), |ui| {
                            for (k, w) in line.iter().enumerate() {
                                let i = row * columns + k;
                                tile(ui, cx, w, i, selected == Some(i));
                            }
                        });
                    }
                },
            );
            ui.set_id(list, "worlds");
        });
    }
}

/// A world's tile in the list, across.
const TILE_W: f32 = 136.0;
const TILE_GAP: f32 = 6.0;

/// A world's picture as last seen, whole, and made small for the list.
pub const PREVIEW: &str = "preview.png";
pub const PREVIEW_SMALL: &str = "preview_small.png";

/// The picture a world shows in the list (`small`) or going into it: the last frame it was seen
/// in, else a question mark.
fn picture(w: &WorldMeta, small: bool) -> String {
    let file = |name: &str| crate::ui::render::file_texture(&w.dir.join(name));
    small
        .then(|| file(PREVIEW_SMALL))
        .flatten()
        .or_else(|| file(PREVIEW))
        .unwrap_or_else(|| "core:gui/world_unknown".into())
}

/// Into the world, its picture growing from where it is in the list.
fn enter(c: &mut Ctx, w: &WorldMeta) {
    let i = list_index(c, w);
    let from = c
        .top
        .as_ref()
        .and_then(|t| {
            t.ui.find(&format!("picture:{i}"))
                .map(|n| t.ui.nodes[n].rect)
        })
        .unwrap_or_default();
    c.requests
        .push(Request::EnterWorld { world: w.clone(), picture: picture(w, false), from });
}

/// Where `w` is in the list as built (its picture's id).
fn list_index(c: &Ctx, w: &WorldMeta) -> usize {
    list(&c.settings.saves_dir())
        .iter()
        .position(|x| x.dir == w.dir)
        .unwrap_or(0)
}

/// World `w`, `i`-th in the list: its picture over its name and game mode, selected with a
/// click, played with two.
fn tile(ui: &mut Ui, cx: &BuildCx, w: &WorldMeta, i: usize, selected: bool) {
    let dir = w.dir.clone();
    let b = ui.button(
        "button",
        Style::default().w(TILE_W).pad(4.0).gap(2.0),
        Rc::new(move |c: &mut Ctx| {
            if let Some(s) = c.screen::<WorldSelect>() {
                s.selected = Some(dir.clone());
            }
            c.requests.push(Request::Rebuild);
        }),
        |ui| {
            let p = ui.add(
                Kind::Image { texture: picture(w, true), color: 0xFFFFFFFF },
                Style::default()
                    .w(TILE_W - 8.0)
                    .h((TILE_W - 8.0) * 9.0 / 16.0),
            );
            ui.set_id(p, &format!("picture:{i}"));
            let name = ui.text(text::plain(&w.name), "button");
            if let Some(t) = ui.text_mut(name) {
                t.wrap = false;
            }
            let key = if is_hardcore(w) { "gamemode.hardcore".to_string() } else { format!("gamemode.{}", w.game_mode.name()) };
            let mut chars = cx.lang.get(&key).chars();
            let mode: String = chars
                .next()
                .map(|f| f.to_uppercase().chain(chars).collect())
                .unwrap_or_default();
            ui.text(text::plain(&mode), "dim");
        },
    );
    if let Kind::Button { selected: s, .. } = &mut ui.nodes[b].kind {
        *s = selected;
    }
    let world = w.clone();
    ui.on_double_click(b, Rc::new(move |c: &mut Ctx| enter(c, &world)));
    ui.set_id(b, &format!("world:{i}"));
    let when = format_age(now_secs().saturating_sub(w.last_played));
    let folder: String = w
        .dir
        .file_name()
        .unwrap_or_default()
        .to_string_lossy()
        .into();
    let mut tip = cx.t("world.info", &[Arg::Text(folder), Arg::Text(when)]);
    tip.push(text::Span::text("\n", None));
    tip.extend(cx.t("world.cheats", &[on_off(w.cheats)]));
    ui.nodes[b].tooltip = Some(tip);
}

/// A world of one life: no cheats for it, ever.
fn is_hardcore(w: &WorldMeta) -> bool {
    w.configs
        .iter()
        .any(|(n, v)| n == "core:lives" && *v == 1.0)
}

/// The name shown for choice `i` of the world screen: a game mode, or past them hardcore.
fn mode_key(i: usize, modes: usize) -> String {
    if i >= modes { "gamemode.hardcore".into() } else { format!("gamemode.{}", game_mode(i).name()) }
}

/// The `i`-th game mode, the engine's first.
fn game_mode(i: usize) -> crate::world::GameMode {
    crate::world::GameMode::all().nth(i).unwrap_or_default()
}

fn format_age(s: u64) -> String {
    match s {
        0..=59 => format!("{s}s"),
        60..=3599 => format!("{}m", s / 60),
        3600..=86399 => format!("{}h", s / 3600),
        _ => format!("{}d", s / 86400),
    }
}

/// A new world: its name and seed, the mode new players start in, whether its owner has commands,
/// its rules (`ConfigScreen` over the world's settings, which start at their defaults here).
pub struct CreateWorld {
    mode: Rc<std::cell::Cell<usize>>,
    cheats: Rc<std::cell::Cell<bool>>,
}

impl CreateWorld {
    pub fn new() -> CreateWorld {
        crate::config::load_world(&[]);
        CreateWorld { mode: Rc::default(), cheats: Rc::new(std::cell::Cell::new(false)) }
    }
}

impl Screen for CreateWorld {
    fn name(&self) -> &str {
        "core:create_world"
    }

    fn build(&mut self, ui: &mut Ui, cx: &BuildCx) {
        frame(ui, cx, "world.create", |ui| {
            ui.panel("panel", Style::default().pad(8.0).gap(4.0).stretch().w(260.0), |ui| {
                label(ui, cx, "world.name", &[], "default");
                let name = ui.add(Kind::input("New World", 32), Style::default().h(18.0).stretch());
                ui.set_id(name, "name");
                label(ui, cx, "world.seed", &[], "default");
                let seed = ui.add(Kind::input("", 32), Style::default().h(18.0).stretch());
                ui.set_id(seed, "seed");
            });
            // Every game mode, then hardcore: survival with one life and no cheats.
            let modes = crate::world::GameMode::all().count();
            let (mode, shown, cheats) = (self.mode.clone(), self.mode.clone(), self.cheats.clone());
            bound_button(
                ui,
                260.0,
                move || ("world.game_mode".into(), vec![Arg::Key(mode_key(shown.get(), modes))]),
                move |_| {
                    let next = (mode.get() + 1) % (modes + 1);
                    mode.set(next);
                    // Creative and spectator come with cheats, as vanilla's.
                    let m = game_mode(next);
                    cheats.set(next < modes && (m == crate::world::GameMode::CREATIVE || m == crate::world::GameMode::SPECTATOR));
                },
            );
            let (cheats, shown) = (self.cheats.clone(), self.cheats.clone());
            bound_button(ui, 260.0, move || ("world.cheats".into(), vec![on_off(shown.get())]), move |_| cheats.set(!cheats.get()));
            button(ui, cx, "world.rules", &[], 260.0, |c| c.requests.push(Request::Screen("core:world_rules".into())));
            ui.container(Style::row().gap(6.0), |ui| {
                let (mode, cheats) = (self.mode.clone(), self.cheats.clone());
                button(ui, cx, "world.create", &[], 120.0, move |c| {
                    let name = c.input_text("name").unwrap_or_default();
                    let seed = parse_seed(&c.input_text("seed").unwrap_or_default());
                    let name = if name.trim().is_empty() { "World".to_string() } else { name.trim().to_string() };
                    let mut meta = create(&c.settings.saves_dir(), &name, seed);
                    let modes = crate::world::GameMode::all().count();
                    let hardcore = mode.get() >= modes;
                    if hardcore {
                        if let Some(lives) = crate::config::by_name("core:lives") {
                            crate::config::set(lives, 1.0);
                        }
                    }
                    let picked = if hardcore { crate::world::GameMode::SURVIVAL } else { game_mode(mode.get()) };
                    (meta.game_mode, meta.cheats, meta.configs) = (picked, cheats.get() && !hardcore, crate::config::world_values());
                    meta.save();
                    c.requests.push(Request::StartWorldAnyway(meta));
                });
                back_button(ui, cx, "menu.cancel", &[], 120.0, |c| c.requests.push(Request::Close));
            });
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_shown_seed_makes_the_same_world() {
        for seed in [0, 5, u64::MAX, 1 << 63, 0x9E37_79B9_7F4A_7C15] {
            assert_eq!(parse_seed(&shown_seed(seed)), seed);
        }
    }

    #[test]
    fn a_renamed_copy_is_not_its_own_folder() {
        let dir = std::env::temp_dir().join(format!("weft-saves-{}", std::process::id()));
        let w = create(&dir, "test-thing", 1);
        assert!(in_own_folder(&w));
        let copy = dir.join("my_build");
        std::fs::rename(&w.dir, &copy).unwrap();
        let moved = list(&dir).into_iter().next().unwrap();
        assert_eq!(moved.name, "test-thing");
        assert!(!in_own_folder(&moved));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
