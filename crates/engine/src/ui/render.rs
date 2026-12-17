//! Turns a laid-out `Ui` into quads. Rebuilt only when the tree is dirty; the GPU copy is reused
//! across frames otherwise.

use crate::gpu_layout::ui_mode;
use rustc_hash::FxHashMap;
use weft_render::*;

use std::sync::Arc;

use super::font::Font;
use super::look::Look;
use super::text::Placed;
use super::{Kind, Rect, Style, Ui};
use crate::assets::{Assets, decode_png};
use crate::client::textures::GameTextures;
use crate::content::Content;
pub use crate::gpu_layout::Quad;
use crate::model::{Animation, Prop};
use crate::shaders::{Hook, Slots};

#[derive(Clone, Copy)]
pub struct ModelView {
    pub yaw: f32,
    pub pitch: f32,
    pub zoom: f32,
}

impl ModelView {
    pub fn bounds(boxes: &[crate::content::ModelBox]) -> (glam::Vec3, glam::Vec3) {
        let (mut min, mut max) = (glam::Vec3::ZERO, glam::Vec3::ONE);
        for bx in boxes {
            for face in 0..6 {
                if let Some((corners, _)) = crate::client::mesher::box_face(bx, face) {
                    for p in corners {
                        min = min.min(glam::Vec3::from(p));
                        max = max.max(glam::Vec3::from(p));
                    }
                }
            }
        }
        (min, max)
    }

    pub fn projection(self, size: [f32; 2], boxes: &[crate::content::ModelBox]) -> glam::Mat4 {
        let (min, max) = Self::bounds(boxes);
        let center = (min + max) * 0.5;
        let right = glam::Vec3::new(self.yaw.cos(), 0.0, -self.yaw.sin());
        let toward = glam::Vec3::new(self.yaw.sin() * self.pitch.cos(), self.pitch.sin(), self.yaw.cos() * self.pitch.cos());
        let up = toward.cross(right);
        // Pixels per block are independent of camera angle and model dimensions.
        let scale = size[0].min(size[1]) * 0.52 * self.zoom;
        let x = right * (2.0 * scale / size[0]);
        let y = up * (2.0 * scale / size[1]);
        let z = toward * (0.45 / (max - min).length().max(1.0));
        glam::Mat4::from_cols(
            glam::Vec4::new(x.x, y.x, z.x, 0.0),
            glam::Vec4::new(x.y, y.y, z.y, 0.0),
            glam::Vec4::new(x.z, y.z, z.z, 0.0),
            glam::Vec4::new(-x.dot(center), -y.dot(center), 0.5 - z.dot(center), 1.0),
        )
    }
}

impl Default for ModelView {
    fn default() -> Self {
        Self { yaw: std::f32::consts::FRAC_PI_4, pitch: std::f32::consts::FRAC_PI_6, zoom: 1.0 }
    }
}

/// Quads of a node and its children moved by keyframes every frame: `animation = ns:name` in the
/// `.gui` of a class's texture names `animations/<name>.animation.json`, whose `open` animation
/// plays once when the screen opens and `idle` loops after. Any bone: position in GUI pixels (y up),
/// rotation z in degrees clockwise and scale, about the node's center.
#[derive(Clone)]
pub struct Animated {
    pub quads: std::ops::Range<usize>,
    open: Option<Arc<Animation>>,
    idle: Option<Arc<Animation>>,
    since: f32,
    center: [f32; 2],
    scale: f32,
}

/// Moves the animated ranges of `quads` (all quads of the frame) to this moment.
pub fn animate(quads: &mut [Quad], list: &[Animated]) {
    let now = crate::shaders::clock();
    for a in list {
        // Automated runs skip opening so screenshots do not depend on timing.
        let (anim, t) = match (&a.open, &a.idle) {
            (Some(o), _) if !crate::shaders::pinned() && now - a.since < o.length => (o, now - a.since),
            (_, Some(i)) => (i, crate::shaders::time().rem_euclid(i.length)),
            _ => continue,
        };
        let get = |prop: Prop, default: [f32; 3]| {
            anim.channels
                .iter()
                .find(|c| c.prop == prop)
                .map_or(default, |c| c.sample(t))
        };
        let (pos, rot, sc) = (get(Prop::Position, [0.0; 3]), get(Prop::Rotation, [0.0; 3]), get(Prop::Scale, [1.0; 3]));
        let (s, c) = rot[2].to_radians().sin_cos();
        let turn = |p: [f32; 2]| {
            let (x, y) = (p[0] * sc[0], p[1] * sc[1]);
            [x * c - y * s, x * s + y * c]
        };
        let to = [a.center[0] + pos[0] * a.scale, a.center[1] - pos[1] * a.scale];
        for q in quads.get_mut(a.quads.clone()).into_iter().flatten() {
            let r = turn([q.p0[0] - a.center[0], q.p0[1] - a.center[1]]);
            (q.p0, q.u, q.v) = ([to[0] + r[0], to[1] + r[1]], turn(q.u), turn(q.v));
        }
    }
}

/// How a GUI texture fills a rectangle of another size. Set by the texture itself: a `.gui` file
/// next to it (`scaling = nine_slice | tile | stretch`, `border = 3` or `border = l t r b`,
/// `size = w h` when the image is a higher resolution than the GUI pixels it stands for). A bare
/// image is stretched.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Slicing {
    /// Corners keep their size, edges and center stretch; borders left, top, right, bottom in GUI
    /// pixels of an image `size` GUI pixels big.
    Nine {
        size: [f32; 2],
        border: [f32; 4],
    },
    /// `turn = random`: each tile of a square texture turned and mirrored its own way, so the
    /// repeat does not show.
    Tile {
        size: [f32; 2],
        turn: bool,
    },
    Stretch,
}

/// GUI texture names starting with this are a skin file's face (`screens::face_texture`).
pub const FACE: &str = "skin_face:";

/// GUI texture names starting with this are a picture on disk, `file:<path>|<anything>`: what
/// follows the `|` (its time of change) makes a new picture a new name.
pub const FILE: &str = "file:";

/// The GUI texture name of picture `path` as it is now, `None` if there is none.
pub fn file_texture(path: &std::path::Path) -> Option<String> {
    let changed = std::fs::metadata(path).ok()?.modified().ok()?;
    let stamp = changed
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_millis());
    Some(format!("{FILE}{}|{stamp}", path.display()))
}

/// The 8x8 face of a skin (64x64 or 64x32), its hat layer drawn over it.
fn face_of(skin: &crate::assets::Image) -> Option<Vec<u8>> {
    if skin.width < 64 || skin.height < 16 {
        return None;
    }
    let mut out = vec![0u8; 8 * 8 * 4];
    for y in 0..8 {
        for x in 0..8 {
            let at = |sx: u32, sy: u32| {
                let i = ((sy * skin.width + sx) * 4) as usize;
                [skin.rgba[i], skin.rgba[i + 1], skin.rgba[i + 2], skin.rgba[i + 3]]
            };
            let (base, hat) = (at(8 + x, 8 + y), at(40 + x, 8 + y));
            let px = if hat[3] > 0 { hat } else { [base[0], base[1], base[2], 255] };
            out[((y * 8 + x) * 4) as usize..][..4].copy_from_slice(&px);
        }
    }
    Some(out)
}

fn parse_gui(src: &str, pixels: [f32; 2]) -> Slicing {
    let mut kind = "nine_slice";
    let mut border = [0.0f32; 4];
    let mut size = pixels;
    let mut turn = false;
    for (_, k, v) in crate::kv::pairs(src) {
        let nums: Vec<f32> = v
            .split_whitespace()
            .filter_map(|n| n.parse().ok())
            .collect();
        match k {
            "scaling" => {
                kind = if v.trim() == "tile" {
                    "tile"
                } else if v.trim() == "stretch" {
                    "stretch"
                } else {
                    "nine_slice"
                }
            }
            "border" if nums.len() == 1 => border = [nums[0]; 4],
            "border" if nums.len() == 4 => border = [nums[0], nums[1], nums[2], nums[3]],
            "size" if nums.len() == 2 => size = [nums[0], nums[1]],
            "turn" => turn = v.trim() == "random",
            _ => {}
        }
    }
    match kind {
        "tile" => Slicing::Tile { size, turn: turn && size[0] == size[1] },
        "stretch" => Slicing::Stretch,
        _ => Slicing::Nine { size, border },
    }
}

pub struct UiRenderer {
    pipeline: PipelineId,
    pub font: Font,
    font_tex: TextureId,
    font_idx: u32,
    textures: FxHashMap<String, Option<(u32, u32, u32)>>,
    /// Animated GUI textures by bindless index.
    strips: FxHashMap<u32, crate::assets::Anim>,
    /// Slicing a texture declares for itself, and how far it reaches outside the box it is
    /// drawn for (`outset` in its `.gui`: shadows, frames drawn around the content).
    slicing: FxHashMap<String, Option<Slicing>>,
    outset: FxHashMap<String, f32>,
    owned: Vec<TextureId>,
    buffers: Vec<(BufferId, u32)>,
    screen: Vec<BufferId>,
    pub quads: Vec<Quad>,
    /// Clip of each deferred item icon, in the order they were queued.
    icon_clips: Vec<[f32; 4]>,
    /// Stack counts drawn over queued item icons: (icon number, count, text pixel size).
    /// Item nodes of the tree being built: where, what, and their clip.
    stacks: Vec<(Rect, weft_abi::ItemStack, [f32; 4])>,
    overlays: Vec<Quad>,
    /// Text effects and GUI fills the shader has, and the effect slot by `text::fx_id`.
    fx: Slots,
    gui: Slots,
    fx_slots: Vec<u32>,
    /// UI animation files by name, and the nodes the last `build` animated.
    anims: FxHashMap<String, Vec<Arc<Animation>>>,
    pub animated: Vec<Animated>,
    /// The biome under the player: what block items here take their tint kinds' colors from.
    pub biome: Option<u16>,
}

pub const FX: Hook =
    Hook { kind: "fx", entry: "effect", dispatch: "apply_fx", params: "g: Glyph", args: "g", ret: "Glyph", fallback: "return g;" };

pub const GUI: Hook = Hook {
    kind: "gui",
    entry: "fill",
    dispatch: "gui_fill",
    params: "p: GuiPixel",
    args: "p",
    ret: "vec4<f32>",
    fallback: "return p.color;",
};

fn load_shader(assets: &Assets) -> Result<(Shader, Slots, Slots), ShaderError> {
    let (fx, gui) = (crate::shaders::snippets(assets, &FX), crate::shaders::snippets(assets, &GUI));
    let (shader, mut slots) = crate::packs::compose(assets, "ui.wgsl", &[(&FX, &fx), (&GUI, &gui)])?;
    let gui = slots.pop().unwrap_or_default();
    let fx = slots.pop().unwrap_or_default();
    Ok((shader, fx, gui))
}

/// The part (u0, v0, u1, v1) of a rectangle.
fn cropped(r: Rect, c: [f32; 4]) -> Rect {
    Rect { x: r.x + r.w * c[0], y: r.y + r.h * c[1], w: r.w * (c[2] - c[0]), h: r.h * (c[3] - c[1]) }
}

impl UiRenderer {
    pub fn new(gpu: &mut dyn Backend, assets: &Assets) -> Result<UiRenderer, String> {
        let (pipeline, fx, gui) = Self::pipeline(gpu, assets)?;
        let (font, font_tex, font_idx) = Self::load_font(gpu, assets).ok_or("font missing")?;
        let frames = gpu.frames_in_flight();
        let screen = (0..frames)
            .map(|_| gpu.create_buffer(16, usage::STORAGE | usage::HOST, "ui screen"))
            .collect();
        Ok(UiRenderer {
            pipeline,
            font,
            font_tex,
            font_idx,
            textures: FxHashMap::default(),
            strips: FxHashMap::default(),
            slicing: FxHashMap::default(),
            outset: FxHashMap::default(),
            owned: Vec::new(),
            buffers: Vec::new(),
            screen,
            quads: Vec::new(),
            icon_clips: Vec::new(),
            stacks: Vec::new(),
            overlays: Vec::new(),
            fx,
            gui,
            fx_slots: Vec::new(),
            anims: FxHashMap::default(),
            animated: Vec::new(),
            biome: None,
        })
    }

    /// `core:fonts/default` (atlas and its `.font`) over `core:fonts/unifont`; packs can replace either.
    fn load_font(gpu: &mut dyn Backend, assets: &Assets) -> Option<(Font, TextureId, u32)> {
        // Built in too: text must show even without the engine's asset folder.
        let hex = assets
            .read("core:fonts/unifont", "", "hex")
            .unwrap_or_else(|| include_bytes!("../../assets/fonts/unifont.hex").to_vec());
        let desc = assets
            .read("core:fonts/default", "", "font")
            .unwrap_or_else(|| include_bytes!("../../assets/fonts/default.font").to_vec());
        let img = assets
            .read("core:fonts/default", "", "png")
            .unwrap_or_else(|| include_bytes!("../../assets/fonts/default.png").to_vec());
        let (desc, img) = (Some(desc), crate::assets::decode_png(&img));
        let desc = desc.map(|d| String::from_utf8_lossy(&d).into_owned());
        let font = Font::new(&String::from_utf8_lossy(&hex), desc.as_deref().zip(img.as_ref()));
        let tex = gpu.create_texture(
            &TextureDesc {
                samples: 1,
                width: font.atlas_width,
                height: font.atlas_height,
                mips: 1,
                format: Format::R8Unorm,
                render_target: false,
            },
            "font",
        );
        gpu.write_texture(tex, 0, &font.atlas);
        let idx = gpu.texture_index(tex);
        Some((font, tex, idx))
    }

    fn pipeline(gpu: &mut dyn Backend, assets: &Assets) -> Result<(PipelineId, Slots, Slots), String> {
        let (shader, fx, gui) = load_shader(assets).map_err(|e| e.0)?;
        let p = gpu
            .create_pipeline(&PipelineDesc {
                label: "ui",
                shader: &shader,
                vertex: "vs",
                fragment: Some("fs"),
                color: Some(Format::Surface),
                depth: None,
                blend: Blend::Alpha,
                cull_back: false,
                topology: Topology::Triangles,
            })
            .map_err(|e| e.0)?;
        Ok((p, fx, gui))
    }

    /// Shader slot of a text effect (`text::fx_id`), 0 when no snippet of that name exists.
    fn fx_slot(&mut self, id: u16) -> u32 {
        if id == 0 {
            return 0;
        }
        while self.fx_slots.len() < id as usize {
            let name = super::text::fx_name(self.fx_slots.len() as u16 + 1).unwrap_or_default();
            let slot = self.fx.slot(&name);
            if slot == 0 {
                log::warn!("text effect {name}: no shaders/fx/<name>.wgsl for it in any mod or pack");
            }
            self.fx_slots.push(slot);
        }
        self.fx_slots[id as usize - 1]
    }

    /// A rectangle filled by GUI shader `name` (`shaders/gui/<name>.wgsl`); false if there is none.
    pub fn shader_fill(&mut self, r: Rect, name: &str, color: u32) -> bool {
        let slot = self.gui.slot(name);
        if slot == 0 {
            return false;
        }
        self.quads.push(Quad {
            p0: [r.x, r.y],
            u: [r.w, 0.0],
            v: [0.0, r.h],
            uv: [0.0, 0.0, 1.0, 1.0],
            color,
            mode: ui_mode::GUI,
            fx: slot,
            ..Default::default()
        });
        true
    }

    pub fn reload(&mut self, gpu: &mut dyn Backend, assets: &Assets) {
        if let Some((font, tex, idx)) = Self::load_font(gpu, assets) {
            gpu.destroy_texture(self.font_tex);
            (self.font, self.font_tex, self.font_idx) = (font, tex, idx);
        }
        match Self::pipeline(gpu, assets) {
            Ok((p, fx, gui)) => {
                gpu.destroy_pipeline(self.pipeline);
                (self.pipeline, self.fx, self.gui) = (p, fx, gui);
                self.fx_slots.clear();
            }
            Err(e) => log::error!("ui shader: {e}"),
        }
        for t in self.owned.drain(..) {
            gpu.destroy_texture(t);
        }
        self.textures.clear();
        self.strips.clear();
        // How textures slice comes with them: a pack's `.gui` must not outlive the pack.
        self.slicing.clear();
        self.outset.clear();
        self.anims.clear();
    }

    /// Bindless index and size of a GUI texture, loaded the first time it is used.
    pub fn texture(&mut self, gpu: &mut dyn Backend, assets: &Assets, name: &str) -> Option<(u32, u32, u32)> {
        if let Some(t) = self.textures.get(name) {
            return *t;
        }
        if let Some(path) = name.strip_prefix(FACE) {
            let kind = crate::content::try_content()
                .map(|c| c.game.entities[c.game.player_kind as usize].texture.clone())
                .unwrap_or_default();
            let skin = std::fs::read(path)
                .ok()
                .or_else(|| assets.read(&kind, "textures", "png"));
            let loaded = skin
                .as_deref()
                .and_then(decode_png)
                .and_then(|img| face_of(&img))
                .map(|rgba| {
                    let t = gpu.create_texture(
                        &TextureDesc { samples: 1, width: 8, height: 8, mips: 1, format: Format::Rgba8Srgb, render_target: false },
                        "face",
                    );
                    gpu.write_texture(t, 0, &rgba);
                    self.owned.push(t);
                    (gpu.texture_index(t), 8, 8)
                });
            self.textures.insert(name.to_string(), loaded);
            return loaded;
        }
        if let Some(file) = name.strip_prefix(FILE) {
            let path = file.rsplit_once('|').map_or(file, |(p, _)| p);
            let loaded = crate::assets::decode_png_file(std::path::Path::new(path)).map(|(w, h, rgba)| {
                let t = gpu.create_texture(
                    &TextureDesc { samples: 1, width: w, height: h, mips: 1, format: Format::Rgba8Srgb, render_target: false },
                    "file",
                );
                gpu.write_texture(t, 0, &rgba);
                self.owned.push(t);
                (gpu.texture_index(t), w, h)
            });
            self.textures.insert(name.to_string(), loaded);
            return loaded;
        }
        let anim = assets
            .read(name, "textures", "anim")
            .map(|b| String::from_utf8_lossy(&b).into_owned());
        let loaded = assets
            .read(name, "textures", "png")
            .and_then(|b| decode_png(&b))
            .map(|img| {
                let t = gpu.create_texture(
                    &TextureDesc {
                        samples: 1,
                        width: img.width,
                        height: img.height,
                        mips: 1,
                        format: Format::Rgba8Srgb,
                        render_target: false,
                    },
                    name,
                );
                gpu.write_texture(t, 0, &img.rgba);
                self.owned.push(t);
                let idx = gpu.texture_index(t);
                // Animated like a block texture, with frames stacked down that needn't be square.
                match anim.map(|src| crate::assets::parse_anim(&src, [img.width, img.height], 0)) {
                    Some(a) if img.height > a.frame_height && img.height % a.frame_height == 0 => {
                        let fh = a.frame_height;
                        self.strips.insert(idx, a);
                        (idx, img.width, fh)
                    }
                    _ => (idx, img.width, img.height),
                }
            });
        if loaded.is_none() {
            log::warn!("missing gui texture {name}");
        }
        self.textures.insert(name.to_string(), loaded);
        loaded
    }

    fn declared_slicing(&mut self, assets: &Assets, name: &str, pixels: [f32; 2]) -> Option<Slicing> {
        if let Some(s) = self.slicing.get(name) {
            return *s;
        }
        let read = |ext: &str| {
            assets
                .read(name, "textures", ext)
                .map(|b| String::from_utf8_lossy(&b).into_owned())
        };
        let gui = read("gui");
        let outset = gui.as_deref().and_then(|src| {
            crate::kv::pairs(src)
                .find(|p| p.1 == "outset")
                .and_then(|(line, k, v)| crate::kv::number(name, line, k, v))
        });
        self.outset.insert(name.to_string(), outset.unwrap_or(0.0));
        let s = gui.map(|src| parse_gui(&src, pixels));
        self.slicing.insert(name.to_string(), s);
        s
    }

    /// Loads the textures of a text's inline images, so `glyph_run` can draw them.
    pub fn load_images(&mut self, gpu: &mut dyn Backend, assets: &Assets, layout: &super::text::TextLayout) {
        for id in super::text::images(layout) {
            if let Some(name) = super::text::image_name(id) {
                self.texture(gpu, assets, &name);
            }
        }
    }

    /// Draws GUI texture `name` over `r` the way the texture asks for (its `.gui`), or with
    /// `fallback` when it says nothing. False if the texture is missing.
    pub fn draw_gui(
        &mut self,
        gpu: &mut dyn Backend,
        assets: &Assets,
        name: &str,
        r: Rect,
        scale: f32,
        color: u32,
        fallback: Slicing,
    ) -> bool {
        let Some(tex) = self.texture(gpu, assets, name) else { return false };
        let pixels = [tex.1 as f32, tex.2 as f32];
        let declared = self.declared_slicing(assets, name, pixels);
        let o = self.outset.get(name).copied().unwrap_or(0.0) * scale;
        let r = Rect { x: r.x - o, y: r.y - o, w: r.w + 2.0 * o, h: r.h + 2.0 * o };
        let slicing = declared.unwrap_or(match fallback {
            Slicing::Nine { border, .. } => Slicing::Nine { size: pixels, border },
            f => f,
        });
        match slicing {
            Slicing::Nine { size, border } => self.nine_sliced(r, tex.0, size, border, scale, color),
            Slicing::Tile { size, turn } => self.tile(r, tex, size[0] * scale, turn, color),
            Slicing::Stretch => self.image(r, tex.0, [0.0, 0.0, 1.0, 1.0], color),
        }
        true
    }

    /// A class's look in a state (`ui::look`): the shader its `.gui` names, else its texture,
    /// else the missing-texture checkerboard.
    #[allow(clippy::too_many_arguments)]
    pub fn class_background(&mut self, gpu: &mut dyn Backend, assets: &Assets, look: &Look, class: &str, state: &str, r: Rect, scale: f32) {
        if let Some(shader) = look.sidecar(class, "shader") {
            if self.shader_fill(r, &shader, 0xFFFFFFFF) {
                return;
            }
        }
        let drawn = look
            .texture_or_plain(class, state)
            .is_some_and(|n| self.draw_gui(gpu, assets, &n, r, scale, 0xFFFFFFFF, Slicing::Stretch));
        if !drawn {
            self.checker(r, scale);
        }
    }

    /// Share `v` of a picture in `r`, tinted `color`: its nearest state, or cut off toward `dir`
    /// (`ui::meter`).
    #[allow(clippy::too_many_arguments)]
    fn meter_picture(&mut self, gpu: &mut dyn Backend, assets: &Assets, name: &str, v: f32, dir: u32, r: Rect, scale: f32, color: u32) {
        let Some((picture, crop)) = super::meter::part(name, v, dir) else { return };
        match self.texture(gpu, assets, &picture) {
            Some((idx, _, _)) => self.image(cropped(r, crop), idx, crop, color),
            None => self.checker(cropped(r, crop), scale),
        }
    }

    /// Magenta and black squares (4 GUI pixels), where a class has no texture.
    pub fn checker(&mut self, r: Rect, scale: f32) {
        let cell = 4.0 * scale;
        let (nx, ny) = ((r.w / cell).ceil() as i32, (r.h / cell).ceil() as i32);
        self.rect(r, 0x000000FF);
        for j in 0..ny.min(64) {
            for i in (j % 2..nx.min(64)).step_by(2) {
                let (x, y) = (r.x + i as f32 * cell, r.y + j as f32 * cell);
                self.rect(Rect { x, y, w: cell.min(r.x + r.w - x), h: cell.min(r.y + r.h - y) }, 0xF800F8FF);
            }
        }
    }

    /// `draw_gui` for a texture already loaded (by an earlier `texture` call); false otherwise.
    pub fn draw_loaded(&mut self, name: &str, r: Rect, scale: f32, color: u32) -> bool {
        let Some(Some(tex)) = self.textures.get(name).copied() else { return false };
        let pixels = [tex.1 as f32, tex.2 as f32];
        let slicing = self
            .slicing
            .get(name)
            .copied()
            .flatten()
            .unwrap_or(Slicing::Stretch);
        let o = self.outset.get(name).copied().unwrap_or(0.0) * scale;
        let r = Rect { x: r.x - o, y: r.y - o, w: r.w + 2.0 * o, h: r.h + 2.0 * o };
        match slicing {
            Slicing::Nine { size, border } => {
                self.nine_sliced(r, tex.0, if size == [0.0; 2] { pixels } else { size }, border, scale, color)
            }
            Slicing::Tile { size, turn } => self.tile(r, tex, size[0] * scale, turn, color),
            Slicing::Stretch => self.image(r, tex.0, [0.0, 0.0, 1.0, 1.0], color),
        }
        true
    }

    pub fn rect(&mut self, r: Rect, color: u32) {
        self.quads.push(Quad {
            p0: [r.x, r.y],
            u: [r.w, 0.0],
            v: [0.0, r.h],
            uv: [0.0; 4],
            color,
            mode: ui_mode::SOLID,
            ..Default::default()
        });
    }

    pub fn image(&mut self, r: Rect, tex: u32, uv: [f32; 4], color: u32) {
        self.texture_quad(r, tex, uv, color, ui_mode::TEXTURE, None);
    }

    pub fn premultiplied_image(&mut self, r: Rect, tex: u32, uv: [f32; 4], color: u32) {
        self.texture_quad(r, tex, uv, color, ui_mode::PREMULTIPLIED, None);
    }

    fn texture_quad(&mut self, r: Rect, tex: u32, uv: [f32; 4], color: u32, mode: u32, clip: Option<Rect>) {
        self.quads.push(Quad {
            p0: [r.x, r.y],
            u: [r.w, 0.0],
            v: [0.0, r.h],
            uv,
            color,
            tex,
            mode,
            clip: clip.map_or([0.0; 4], |r| [r.x, r.y, r.x + r.w, r.y + r.h]),
            ..Default::default()
        });
    }

    /// 9-slice with its own border per side, in GUI pixels of an image `size` GUI pixels big.
    pub fn nine_sliced(&mut self, r: Rect, idx: u32, size: [f32; 2], border: [f32; 4], scale: f32, color: u32) {
        let [l, t, rr, b] = border.map(|v| v * scale);
        let (l, rr) = (l.min(r.w / 2.0), rr.min(r.w / 2.0));
        let (t, b) = (t.min(r.h / 2.0), b.min(r.h / 2.0));
        let xs = [r.x, r.x + l, r.x + r.w - rr, r.x + r.w];
        let ys = [r.y, r.y + t, r.y + r.h - b, r.y + r.h];
        let us = [0.0, border[0] / size[0], 1.0 - border[2] / size[0], 1.0];
        let vs = [0.0, border[1] / size[1], 1.0 - border[3] / size[1], 1.0];
        for j in 0..3 {
            for i in 0..3 {
                let rr = Rect { x: xs[i], y: ys[j], w: xs[i + 1] - xs[i], h: ys[j + 1] - ys[j] };
                if rr.w > 0.0 && rr.h > 0.0 {
                    self.image(rr, idx, [us[i], vs[j], us[i + 1], vs[j + 1]], color);
                }
            }
        }
    }

    /// Repeats the texture every `size` physical pixels from the rect's corner; `turn`: each tile
    /// in one of the eight turns and mirrors, picked by its place (the same every frame).
    pub fn tile(&mut self, r: Rect, tex: (u32, u32, u32), size: f32, turn: bool, color: u32) {
        let mut y = r.y;
        let mut j = 0;
        while y < r.y + r.h {
            let h = size.min(r.y + r.h - y);
            let mut x = r.x;
            let mut i = 0;
            while x < r.x + r.w {
                let w = size.min(r.x + r.w - x);
                let (fw, fh) = (w / size, h / size);
                if turn {
                    let k = weft_noise::hash(0x7117, i, j, 0) as u32 & 7;
                    // Where a texture point lands in the tile (0..1 each way), and back.
                    let to_tile = |t: [f32; 2]| {
                        let t = if k & 4 != 0 { [1.0 - t[0], t[1]] } else { t };
                        match k & 3 {
                            0 => t,
                            1 => [1.0 - t[1], t[0]],
                            2 => [1.0 - t[0], 1.0 - t[1]],
                            _ => [t[1], 1.0 - t[0]],
                        }
                    };
                    let to_tex = |s: [f32; 2]| {
                        let t = match k & 3 {
                            0 => s,
                            1 => [s[1], 1.0 - s[0]],
                            2 => [1.0 - s[0], 1.0 - s[1]],
                            _ => [1.0 - s[1], s[0]],
                        };
                        if k & 4 != 0 { [1.0 - t[0], t[1]] } else { t }
                    };
                    // The texture rectangle the visible part shows, drawn along turned edges.
                    let corners = [to_tex([0.0, 0.0]), to_tex([fw, 0.0]), to_tex([0.0, fh]), to_tex([fw, fh])];
                    let (u0, v0) =
                        (corners.iter().map(|c| c[0]).fold(1.0f32, f32::min), corners.iter().map(|c| c[1]).fold(1.0f32, f32::min));
                    let (u1, v1) =
                        (corners.iter().map(|c| c[0]).fold(0.0f32, f32::max), corners.iter().map(|c| c[1]).fold(0.0f32, f32::max));
                    let at = |t: [f32; 2]| {
                        let s = to_tile(t);
                        [x + s[0] * size, y + s[1] * size]
                    };
                    let p0 = at([u0, v0]);
                    let (pu, pv) = (at([u1, v0]), at([u0, v1]));
                    self.quads.push(Quad {
                        p0,
                        u: [pu[0] - p0[0], pu[1] - p0[1]],
                        v: [pv[0] - p0[0], pv[1] - p0[1]],
                        uv: [u0, v0, u1, v1],
                        color,
                        tex: tex.0,
                        mode: ui_mode::TEXTURE,
                        ..Default::default()
                    });
                } else {
                    self.image(Rect { x, y, w, h }, tex.0, [0.0, 0.0, fw, fh], color);
                }
                x += size;
                i += 1;
            }
            y += size;
            j += 1;
        }
    }

    pub fn glyph_run(
        &mut self,
        items: &[Placed],
        x: f32,
        y: f32,
        px: f32,
        default_color: u32,
        shadow: Option<u32>,
        icons: &mut Vec<(f32, f32, f32, u32)>,
    ) {
        for pass in [true, false] {
            if pass && shadow.is_none() {
                continue;
            }
            let off = if pass { px * self.font.pixel } else { 0.0 };
            for (index, it) in items.iter().enumerate() {
                match *it {
                    Placed::Glyph { x: gx, y: gy, ch, color, fx } => {
                        if ch == ' ' {
                            continue;
                        }
                        let fx = self.fx_slot(fx) | if pass && fx != 0 { 1 << 31 } else { 0 };
                        let g = self.font.glyph(ch);
                        let uv = self.font.uv(g);
                        let w = (g.advance as f32 - 1.0) * px;
                        let c = if pass { shadow.unwrap() } else { color.map_or(default_color, |c| c << 8 | (default_color & 0xFF)) };
                        // Whole physical pixels: centered text starts mid-pixel, and nearest sampling
                        // at texel borders would drop or double glyph columns.
                        self.quads.push(Quad {
                            p0: [(x + gx * px + off).round(), (y + (gy - super::font::ABOVE as f32) * px + off).round()],
                            u: [w, 0.0],
                            v: [0.0, (super::font::CELL + super::font::ABOVE) as f32 * px],
                            uv,
                            color: c,
                            tex: self.font_idx,
                            mode: ui_mode::FONT,
                            fx,
                            index: index as f32,
                            ..Default::default()
                        });
                    }
                    Placed::Icon { x: ix, y: iy, item } if !pass => icons.push((x + ix * px, y + iy * px, 16.0 * px, item)),
                    Placed::Block { x: ix, y: iy, state } if !pass => {
                        icons.push((x + ix * px, y + iy * px, 16.0 * px, state | super::text::STATE_ICON))
                    }
                    // Loaded by `load_images` before.
                    Placed::Image { x: ix, y: iy, w, h, image, crop } if !pass => {
                        if let Some(Some(t)) = super::text::image_name(image).and_then(|n| self.textures.get(&n).copied()) {
                            self.image(cropped(Rect { x: x + ix * px, y: y + iy * px, w: w * px, h: h * px }, crop), t.0, crop, 0xFFFFFFFF);
                        }
                    }
                    _ => {}
                }
            }
        }
    }

    /// Item icon: flat sprite, or an isometric cube for block items.
    pub fn item_icon(&mut self, c: &Content, tex: &GameTextures, x: f32, y: f32, size: f32, item: u32) {
        let stack = weft_abi::ItemStack { item, count: 1, data: 0 };
        if !self.model_icon(x, y, size, stack) {
            self.plain_icon(c, tex, x, y, size, &stack);
        }
    }

    /// An item's own picture, what it shows until its model has one or without a model.
    fn plain_icon(&mut self, c: &Content, tex: &GameTextures, x: f32, y: f32, size: f32, stack: &weft_abi::ItemStack) {
        let looks = crate::client::looks::current();
        self.draw_icon(c, tex, x, y, size, looks.item_draw(c, stack, self.biome, "south"));
    }

    /// The picture of what `stack` shows as if that is a model, drawn by now.
    fn model_icon(&mut self, x: f32, y: f32, size: f32, stack: weft_abi::ItemStack) -> bool {
        match crate::client::models::icon_of(stack) {
            Some((t, uv)) => {
                self.image(Rect { x, y, w: size, h: size }, t, uv, 0xFFFFFFFF);
                true
            }
            None => false,
        }
    }

    fn draw_icon(&mut self, c: &Content, tex: &GameTextures, x: f32, y: f32, size: f32, draw: crate::client::looks::ItemDraw<'_>) {
        match draw {
            crate::client::looks::ItemDraw::Model { boxes, state } => {
                self.boxes_icon(c, tex, x, y, size, &boxes, &c.states[state as usize])
            }
            draw => {
                for sprite in draw.sprites() {
                    self.sprite_quad(tex, Rect { x, y, w: size, h: size }, sprite.texture(tex), sprite.color << 8 | 0xFF, None);
                }
            }
        }
    }

    /// A block state the way block items show: a sprite for flat blocks, else an isometric model.
    pub fn state_icon(&mut self, c: &Content, tex: &GameTextures, x: f32, y: f32, size: f32, state: u32) {
        let looks = crate::client::looks::current();
        self.draw_icon(c, tex, x, y, size, looks.block_draw(c, state, self.biome));
    }

    /// Texture `texture` (`Content::textures`) flat over `r`, as an item's picture shows.
    pub fn picture_icon(&mut self, tex: &GameTextures, r: crate::ui::Rect, texture: u32) {
        self.sprite_quad(tex, r, texture, 0xFFFFFFFF, None);
    }

    pub fn picture_layers(&mut self, c: &Content, tex: &GameTextures, r: Rect, clip: Rect, texture: u32) {
        for layer in crate::client::mesher::face_layers(c, &c.states[0], texture, 0).iter() {
            self.sprite_quad(tex, r, layer.tex, c.kind_color(layer.tint, self.biome) << 8 | 0xff, Some(clip));
        }
    }

    fn sprite_quad(&mut self, tex: &GameTextures, r: Rect, texture: u32, color: u32, clip: Option<Rect>) {
        self.texture_quad(r, tex.texture(texture), [0.0, 0.0, 1.0, 1.0], color, ui_mode::ICON, clip);
    }

    /// Model boxes as a slot shows a block: for what isn't registered yet, drawn the same way as
    /// what is.
    pub fn block_icon(&mut self, c: &Content, tex: &GameTextures, r: crate::ui::Rect, boxes: &[crate::content::ModelBox]) {
        self.boxes_icon(c, tex, r.x, r.y, r.w.min(r.h), boxes, &c.states[0]);
    }

    /// The char index in text field `node` nearest to `p` (GUI units), where a click puts the caret.
    pub fn preview_grid(&mut self, r: Rect, boxes: &[crate::content::ModelBox], view: ModelView, fine: u32, major: u32) {
        let start = self.quads.len();
        let (min, max) = ModelView::bounds(boxes);
        let matrix = view.projection([r.w, r.h], boxes);
        let at = |p: [f32; 3]| {
            let p = matrix.project_point3(glam::Vec3::from(p));
            [r.x + (p.x + 1.0) * r.w * 0.5, r.y + (1.0 - p.y) * r.h * 0.5]
        };
        let (x0, x1) = ((min.x.floor() - 0.5).max(-8.0), (max.x.ceil() + 0.5).min(8.0));
        let (z0, z1) = ((min.z.floor() - 0.5).max(-8.0), (max.z.ceil() + 0.5).min(8.0));
        for x in (x0 * 16.0) as i32..=(x1 * 16.0) as i32 {
            self.preview_line(
                at([x as f32 / 16.0, 0.0, z0]),
                at([x as f32 / 16.0, 0.0, z1]),
                if x % 16 == 0 { major } else { fine },
                if x % 16 == 0 { 1.0 } else { 0.5 },
            );
        }
        for z in (z0 * 16.0) as i32..=(z1 * 16.0) as i32 {
            self.preview_line(
                at([x0, 0.0, z as f32 / 16.0]),
                at([x1, 0.0, z as f32 / 16.0]),
                if z % 16 == 0 { major } else { fine },
                if z % 16 == 0 { 1.0 } else { 0.5 },
            );
        }
        for quad in &mut self.quads[start..] {
            quad.clip = [r.x, r.y, r.x + r.w, r.y + r.h];
        }
    }

    fn preview_line(&mut self, a: [f32; 2], b: [f32; 2], color: u32, width: f32) {
        let delta = glam::Vec2::from(b) - glam::Vec2::from(a);
        let normal = glam::Vec2::new(-delta.y, delta.x).normalize_or_zero() * width;
        self.quads.push(Quad {
            p0: [a[0] - normal.x * 0.5, a[1] - normal.y * 0.5],
            u: delta.to_array(),
            v: normal.to_array(),
            color,
            mode: ui_mode::SOLID,
            ..Default::default()
        });
    }

    pub fn caret_at(&self, ui: &crate::ui::Ui, node: usize, p: glam::Vec2) -> Option<usize> {
        let n = ui.nodes.get(node)?;
        let Kind::Input { value, caret, area, .. } = &n.kind else { return None };
        let px = ui.text_unit;
        if let Some(a) = area {
            // Rows as drawn, the nearest boundary in the row under the click.
            let [sx, sy] = a.scroll.get();
            let lh = self.font.line_height * px;
            let rows = a.rows(value, &self.font, Some(a.room(n.rect.w).max(px) / px));
            let ri = (((p.y - n.rect.y - 4.0 + sy) / lh).floor().max(0.0) as usize).min(rows.len() - 1);
            let row = &rows[ri];
            let x = p.x - n.rect.x - 4.0 + sx;
            let col = (0..=row.widths.len()).min_by(|&i, &j| {
                (row.x(i) * px - x)
                    .abs()
                    .total_cmp(&(row.x(j) * px - x).abs())
            });
            return Some(row.at + col.unwrap_or(0));
        }
        let width = |s: &str| super::text::layout(&super::text::plain(s), &self.font, None).width * px;
        // As drawn: slid left so the caret is in sight.
        let before: String = value.chars().take(*caret).collect();
        let x = p.x - n.rect.x - 4.0 + (width(&before) - (n.rect.w - 8.0) + px).max(0.0);
        let chars: Vec<char> = value.chars().collect();
        // The boundary between two chars the click is nearest to.
        (0..=chars.len()).min_by(|&i, &j| {
            let d = |k: usize| (width(&chars[..k].iter().collect::<String>()) - x).abs();
            d(i).total_cmp(&d(j))
        })
    }

    /// Model boxes drawn isometric, each face's layers one over the other as in the world (`s` is
    /// air for an item's own model).
    #[allow(clippy::too_many_arguments)]
    fn boxes_icon(
        &mut self,
        c: &Content,
        tex: &GameTextures,
        x: f32,
        y: f32,
        size: f32,
        boxes: &[crate::content::ModelBox],
        s: &crate::content::StateInfo,
    ) {
        let shade = |c: u32, k: f32| {
            let ch = |s: u32| (((c >> s) & 255) as f32 * k) as u32;
            ch(24) << 24 | ch(16) << 16 | ch(8) << 8 | 0xFF
        };
        // As block.json shows it in a slot: rotation 30 225 0, scale 0.625, the block's middle in
        // the middle. Along x or z a block goes cos 45 across and sin 30 sin 45 down, up it goes
        // cos 30, all times 0.625.
        let (h, q, up) = (size * 0.625 * 0.707_106_8, size * 0.625 * 0.353_553_4, size * 0.625 * 0.866_025_4);
        let o = [x + size / 2.0, y + size / 2.0];
        let at = |p: [f32; 3]| [o[0] + (p[0] - p[2]) * h, o[1] + (p[0] + p[2] - 1.0) * q - (p[1] - 0.5) * up];
        // Toward the one looking, from that same turn.
        let toward = glam::Vec3::new(0.612_372_4, 0.5, 0.612_372_4);
        let mut shape = boxes.to_vec();
        // Back to front.
        shape.sort_by(|a, b| (a.min[0] + a.min[1] + a.min[2]).total_cmp(&(b.min[0] + b.min[1] + b.min[2])));
        for b in &shape {
            for face in 0..6 {
                let Some((corners, uv)) = crate::client::mesher::box_face(b, face) else { continue };
                let (n, k) = crate::client::mesher::face_look(&corners);
                let k = if b.flat { 1.0 } else { k };
                if n.dot(toward) <= 0.0 {
                    continue;
                }
                // A quad starts at the top left of its picture: the fourth corner of a face.
                let [bottom_left, _, top_right, top_left] = corners.map(at);
                let p0 = top_left;
                let u = [top_right[0] - p0[0], top_right[1] - p0[1]];
                let v = [bottom_left[0] - p0[0], bottom_left[1] - p0[1]];
                let uv = uv.map(|t| t / 16.0);
                for l in crate::client::mesher::face_layers(c, s, b.textures[face], face).iter() {
                    let color = shade(c.kind_color(l.tint, self.biome) << 8 | 0xFF, k);
                    self.quads
                        .push(Quad { p0, u, v, uv, color, tex: tex.texture(l.tex), mode: ui_mode::ICON, ..Default::default() });
                }
            }
        }
    }

    /// Regenerates quads for the whole tree. `custom` draws engine-specific nodes (slots).
    pub fn build(
        &mut self,
        gpu: &mut dyn Backend,
        assets: &Assets,
        ui: &Ui,
        look: &Look,
        scale: f32,
        game: Option<(&Content, &GameTextures)>,
        custom: &mut dyn FnMut(&mut UiRenderer, u32, u64, Rect, bool, Option<u32>),
    ) {
        self.quads.clear();
        self.animated.clear();
        self.append(gpu, assets, ui, look, scale, game, custom);
    }

    /// `build` on top of what is there: overlays drawn every frame (labels, the tooltip).
    #[allow(clippy::too_many_arguments)]
    pub fn append(
        &mut self,
        gpu: &mut dyn Backend,
        assets: &Assets,
        ui: &Ui,
        look: &Look,
        scale: f32,
        game: Option<(&Content, &GameTextures)>,
        custom: &mut dyn FnMut(&mut UiRenderer, u32, u64, Rect, bool, Option<u32>),
    ) {
        self.icon_clips.clear();
        self.stacks.clear();
        self.overlays.clear();
        let mut icons = Vec::new();
        self.node(gpu, assets, ui, look, 0, scale, &mut icons, custom, None);
        if let Some((c, t)) = game {
            let clips = std::mem::take(&mut self.icon_clips);
            for (i, (x, y, s, item)) in icons.into_iter().enumerate() {
                let start = self.quads.len();
                self.text_icon(c, t, x, y, s, item);
                let clip = clips.get(i).copied().unwrap_or_default();
                for q in &mut self.quads[start..] {
                    q.clip = clip;
                }
            }
            for (r, stack, clip) in std::mem::take(&mut self.stacks) {
                let start = self.quads.len();
                self.stack_icon(c, t, r, stack, scale, ui.text_unit);
                for q in &mut self.quads[start..] {
                    q.clip = clip;
                }
            }
        }
        self.quads.append(&mut self.overlays);
    }

    /// A node's stack, drawn after the screen's backgrounds and with that node's clip.
    pub fn defer_stack(&mut self, r: Rect, stack: weft_abi::ItemStack) {
        self.stacks.push((r, stack, [0.0; 4]));
    }

    /// Draw above node backgrounds and item icons.
    pub fn defer_overlay(&mut self, draw: impl FnOnce(&mut Self)) {
        let start = self.quads.len();
        draw(self);
        self.overlays.extend(self.quads.drain(start..));
    }

    /// A stack the one way slots, the hotbar, item nodes and the held cursor stack show it: the
    /// icon centered in `r`, the durability bar, the count at the bottom right.
    pub fn stack_icon(&mut self, c: &Content, textures: &GameTextures, r: Rect, stack: weft_abi::ItemStack, scale: f32, text_unit: f32) {
        if stack.is_empty() {
            return;
        }
        let s = 16.0 * scale;
        let (x, y) = (r.x + (r.w - s) / 2.0, r.y + (r.h - s) / 2.0);
        if !self.model_icon(x, y, s, stack) {
            self.plain_icon(c, textures, x, y, s, &stack);
        }
        let (most, damage) = (c.durability(&stack), crate::stack::damage(&stack));
        if most > 0 && damage > 0 {
            let f = 1.0 - damage as f32 / most as f32;
            let bar = Rect { x: x + scale, y: y + s - 2.0 * scale, w: 14.0 * scale, h: 2.0 * scale };
            self.rect(bar, 0x000000FF);
            let g = (f * 255.0) as u32;
            self.rect(Rect { w: 13.0 * scale * f, h: scale, ..bar }, ((255 - g) << 24) | (g << 16) | 0xFF);
        }
        let liquid = c.item_fluid.contains_key(&stack.item);
        if stack.count > 1 || liquid {
            let px = scale * text_unit;
            let shown = if !liquid {
                stack.count.to_string()
            } else if stack.count % 1000 == 0 {
                format!("{}B", stack.count / 1000)
            } else if stack.count >= 1000 {
                format!("{:.1}B", stack.count as f32 / 1000.0)
            } else {
                format!("{}mB", stack.count)
            };
            let layout = super::text::layout(&super::text::plain(&shown), &self.font, None);
            let mut none = Vec::new();
            self.glyph_run(
                &layout.items,
                x + s - layout.width * px + scale,
                y + s - 16.0 * px + scale,
                px,
                0xFFFFFFFF,
                Some(0x3F3F3FFF),
                &mut none,
            );
        }
    }

    /// The hovered node's tooltip next to the mouse (physical pixels), drawn every frame on top:
    /// a `tooltip` panel with the text in it, like any other part of the UI.
    #[allow(clippy::too_many_arguments)]
    pub fn tooltip(
        &mut self,
        gpu: &mut dyn Backend,
        assets: &Assets,
        ui: &Ui,
        hovered: Option<super::NodeId>,
        look: &Look,
        scale: f32,
        at: glam::Vec2,
        game: Option<(&Content, &GameTextures)>,
    ) {
        let Some(tip) = hovered
            .and_then(|h| ui.nodes.get(h))
            .and_then(|n| n.tooltip.as_ref())
        else {
            return;
        };
        let mut t = Ui::new();
        t.text_unit = ui.text_unit;
        let place = |t: &mut Ui, x: f32, y: f32| t.nodes[1].style.at = Some([x, y, 0.0, 0.0]);
        // Vanilla's spacing: lines 10 GUI pixels apart, padding inside the frame, at most 320 wide.
        t.panel("tooltip", Style::default().pad(4.0), |t| {
            let id = t.text(tip.clone(), "tooltip");
            if let Kind::Text(n) = &mut t.nodes[id].kind {
                n.line = Some(10.0 / ui.text_unit);
            }
            t.nodes[id].style.max_w = 320.0;
        });
        let cursor = at / scale;
        place(&mut t, cursor.x + 12.0, cursor.y - 12.0);
        t.layout(ui.size, &self.font);
        // Like vanilla: right of and slightly above the cursor, flipped to the left near the edge.
        let r = t.nodes[1].rect;
        let x = if r.x + r.w > ui.size.x { (cursor.x - r.w - 12.0).max(0.0) } else { r.x };
        let y = r.y.min(ui.size.y - r.h).max(0.0);
        if (x, y) != (r.x, r.y) {
            place(&mut t, x, y);
            t.layout(ui.size, &self.font);
        }
        self.append(gpu, assets, &t, look, scale, game, &mut |_, _, _, _, _, _| {});
    }

    /// An icon placed by rich text: an item, or a block state (`{block:..}`).
    pub(crate) fn text_icon(&mut self, c: &Content, t: &GameTextures, x: f32, y: f32, s: f32, icon: u32) {
        if icon & super::text::STATE_ICON != 0 {
            self.state_icon(c, t, x, y, s, icon & !super::text::STATE_ICON);
        } else {
            self.item_icon(c, t, x, y, s, icon);
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn node(
        &mut self,
        gpu: &mut dyn Backend,
        assets: &Assets,
        ui: &Ui,
        look: &Look,
        id: usize,
        scale: f32,
        icons: &mut Vec<(f32, f32, f32, u32)>,
        custom: &mut dyn FnMut(&mut UiRenderer, u32, u64, Rect, bool, Option<u32>),
        surface: Option<&str>,
    ) {
        let n = &ui.nodes[id];
        if n.hidden {
            return;
        }
        let r = Rect { x: n.rect.x * scale, y: n.rect.y * scale, w: n.rect.w * scale, h: n.rect.h * scale };
        let (quad_start, icon_start) = (self.quads.len(), icons.len());
        let stack_start = self.stacks.len();
        let overlay_start = self.overlays.len();
        let hovered = ui.hovered == Some(id);
        if let Some(color) = n.style.fill {
            self.rect(r, color);
        }
        let mut background = |me: &mut UiRenderer, class: &str, state: &str| me.class_background(gpu, assets, look, class, state, r, scale);
        match &n.kind {
            Kind::Container { class: Some(class) } => background(self, class, ""),
            Kind::Container { class: None } => {}
            Kind::Button { class, enabled, selected, .. } => {
                let state = if !enabled {
                    "disabled"
                } else if ui.pressed == Some(id) || *selected {
                    "pressed"
                } else if hovered {
                    "hover"
                } else {
                    ""
                };
                // No class: nothing of its own, only what it contains.
                if !class.is_empty() {
                    background(self, class, state);
                }
            }
            Kind::Text(t) => {
                let px = if t.fit { t.layout.fit(r.w, r.h) } else { scale * ui.text_unit * t.scale };
                let parent = ui.nodes.iter().position(|p| p.children.contains(&id));
                let parent_hover = parent.is_some_and(|p| ui.hovered == Some(p));
                let parent_disabled = parent.is_some_and(|p| matches!(ui.nodes[p].kind, Kind::Button { enabled: false, .. }));
                let state = if parent_disabled {
                    "disabled"
                } else if parent_hover {
                    "hover"
                } else {
                    ""
                };
                // Generic classes inherit from the surface: `default` its text color, `dim` its
                // dim color.
                let class = match (t.class.as_str(), surface) {
                    ("default", Some(s)) => s,
                    _ => t.class.as_str(),
                };
                let (class, state) = match surface {
                    Some(s) if t.class == "dim" && look.has_text(&format!("{s}_dim")) => (s, "dim"),
                    _ => (class, state),
                };
                let default = t.color.unwrap_or_else(|| look.text(class, state));
                // A shadow fades with its text (the held item's name).
                let shadow = if parent_disabled {
                    None
                } else {
                    look.shadow(class)
                        .map(|s| (s & !0xFF) | (s & 0xFF) * (default & 0xFF) / 255)
                };
                let x = if t.center { r.x + (r.w - t.layout.width * px) / 2.0 } else { r.x };
                self.load_images(gpu, assets, &t.layout);
                let y = if t.fit { r.y + (r.h - t.layout.height * px) * 0.5 } else { r.y };
                self.glyph_run(&t.layout.items, x, y, px, default, if t.fit { None } else { shadow }, icons);
            }
            Kind::Image { texture, color } => {
                if let Some((idx, _, _)) = self.texture(gpu, assets, texture) {
                    self.image(r, idx, [0.0, 0.0, 1.0, 1.0], *color);
                }
            }
            Kind::ImageRegion { texture, uv } => {
                if let Some((idx, _, _)) = self.texture(gpu, assets, texture) {
                    self.image(r, idx, *uv, 0xFFFFFFFF);
                }
            }
            Kind::Item { last, .. } => {
                if last.0 != 0 {
                    let clip = n
                        .clip
                        .map_or([0.0; 4], |c| [c.x * scale, c.y * scale, (c.x + c.w) * scale, (c.y + c.h) * scale]);
                    self.stacks
                        .push((r, weft_abi::ItemStack::new(last.0, last.1.max(1)), clip));
                }
            }
            Kind::Progress { value, .. } if *value < 0.0 => {}
            Kind::Progress { class, value, dir, .. } => {
                background(self, class, "");
                let v = value.clamp(0.0, 1.0);
                match look.texture(class, "fill") {
                    Some(fill) => self.meter_picture(gpu, assets, &fill, v, *dir, r, scale, !0),
                    None => self.checker(cropped(r, super::meter::crop(v, *dir)), scale),
                }
            }
            Kind::Icons { class, count, value, dir, shake, effects, change, .. } if *value >= 0.0 => {
                use weft_abi::{icon_effect as fx, ui_dir};
                let class = effects
                    .iter()
                    .find(|e| e.kind == fx::LOOK && e.value > 0.0 && !e.class.is_empty())
                    .map_or(class.as_str(), |e| e.class.as_str());
                let now = crate::shaders::clock();
                let tick = (now * crate::world::TPS as f32) as i64;
                let full = look.texture(class, "full");
                let empty = look
                    .texture(class, "empty")
                    .and_then(|n| self.texture(gpu, assets, &n));
                let overlay = look.texture(&format!("{class}_overlay"), "full");
                let lit = look
                    .texture(class, "flash")
                    .and_then(|n| self.texture(gpu, assets, &n));
                // A flash going on: what the row was, and whether this is a bright moment of it.
                let flash = effects
                    .iter()
                    .filter_map(|e| {
                        let (was, at, up) = (*change)?;
                        let wanted = if up { fx::FLASH_GAIN } else { fx::FLASH_LOSS };
                        (e.kind == wanted && e.value > 0.0 && now - at < e.amount).then_some(was)
                    })
                    .next();
                // Vanilla's blink: three ticks on, three off.
                let bright = flash.is_some() && (tick / 3) % 2 == 0;
                let shown = flash.map_or(*value, |was| if bright { value.max(was) } else { value.min(was) });
                let preview = effects
                    .iter()
                    .find(|e| e.kind == fx::PREVIEW && e.value > *value)
                    .map(|e| (e.value, 0.5 - 0.5 * (now / e.amount.max(0.1) * std::f32::consts::TAU).cos()));
                // Past `count` the rows go on above (or to the right of a column).
                let (icons, rows, step) = super::icon_rows(*count, effects);
                let wave = effects
                    .iter()
                    .find(|e| e.kind == fx::WAVE && e.value > 0.0)
                    .map(|e| ((tick % (icons as i64 + 5)) as u32, e.amount));
                let shaking = effects
                    .iter()
                    .filter(|e| e.kind == fx::SHAKE)
                    .map(|e| e.value.max(0.0) * if e.amount > 0.0 { e.amount } else { 1.0 })
                    .fold(if shake.is_some_and(|s| *value <= s) { 1.0f32 } else { 0.0 }, f32::max);
                for i in 0..icons {
                    // A value counts halves of an icon, as vanilla's bars do.
                    let v = shown / 2.0 - i as f32;
                    let (row, col) = (i / count.max(&1), i % count.max(&1));
                    let slot = if matches!(*dir, ui_dir::LEFT | ui_dir::UP) { count - 1 - col } else { col } as f32 * 8.0 * scale;
                    let across = if matches!(*dir, ui_dir::UP | ui_dir::DOWN) { row } else { rows - 1 - row } as f32 * step * scale;
                    let mut jump = if shaking > 0.0 {
                        let h = weft_noise::hash(0, tick, i as i64, 0);
                        ((h % 1000) as f32 / 1000.0 * (shaking + 1.0))
                            .floor()
                            .min(shaking)
                    } else {
                        0.0
                    };
                    if let Some((at, high)) = wave
                        && at == i
                    {
                        jump -= high.max(1.0);
                    }
                    let (dx, dy) = if matches!(*dir, ui_dir::UP | ui_dir::DOWN) { (across, slot) } else { (slot, across) };
                    let rr = Rect { x: r.x + dx, y: r.y + dy + jump * scale, w: 9.0 * scale, h: 9.0 * scale };
                    if let Some((idx, _, _)) = empty {
                        self.image(rr, idx, [0.0, 0.0, 1.0, 1.0], 0xFFFFFFFF);
                    }
                    if let Some((p, alpha)) = preview {
                        let pv = p / 2.0 - i as f32;
                        if pv > 0.0 && pv > v {
                            let a = (alpha * 255.0) as u32;
                            if let Some(full) = &full {
                                self.meter_picture(gpu, assets, full, pv.min(1.0), *dir, rr, scale, 0xFFFFFF00 | a);
                            }
                        }
                    }
                    if v > 0.0 {
                        match &full {
                            Some(full) => self.meter_picture(gpu, assets, full, v.min(1.0), *dir, rr, scale, !0),
                            None => self.checker(rr, scale),
                        }
                    }
                    if bright && let Some((idx, _, _)) = lit {
                        self.image(rr, idx, [0.0, 0.0, 1.0, 1.0], 0xFFFFFFFF);
                    }
                    for e in effects.iter().filter(|e| e.kind == fx::OVERLAY) {
                        let ov = e.value / 2.0 - i as f32;
                        if ov > 0.0
                            && let Some(o) = &overlay
                        {
                            self.meter_picture(gpu, assets, o, ov.min(1.0), *dir, rr, scale, !0);
                        }
                    }
                }
            }
            Kind::Icons { .. } => {}
            Kind::Slider(s) => {
                let width = (super::slider::Slider::KNOB_WIDTH * scale).min(r.w);
                let knob_x = |value| r.x + (r.w - width) * value;
                background(self, &s.track, "");
                if let Some([a, b]) = s.fill {
                    let a = knob_x(s.thumbs[a].value) + width / 2.0;
                    let b = knob_x(s.thumbs[b].value) + width / 2.0;
                    self.rect(
                        Rect { x: a.min(b), y: r.y + r.h / 2.0 - scale, w: (b - a).abs(), h: 2.0 * scale },
                        look.text("slider_fill", ""),
                    );
                }
                if s.enabled {
                    let custom_knob = (s.track != "slider").then(|| format!("{}_knob", s.track));
                    let knob = custom_knob
                        .as_deref()
                        .filter(|class| look.texture(class, "").is_some())
                        .unwrap_or("slider_knob");
                    let active = ui.focused == Some(id) || ui.pressed == Some(id);
                    let draw = |me: &mut UiRenderer, index, t: &super::slider::Thumb| {
                        let k = Rect { x: knob_x(t.value), y: r.y, w: width, h: r.h };
                        let highlight = if active && index == s.active || hovered && s.thumbs.len() == 1 { "hover" } else { "" };
                        me.class_background(gpu, assets, look, knob, highlight, k, scale);
                    };
                    let mut draw = draw;
                    for (i, thumb) in s.thumbs.iter().enumerate().filter(|(i, _)| *i != s.active) {
                        draw(self, i, thumb);
                    }
                    if let Some(thumb) = s.thumbs.get(s.active) {
                        draw(self, s.active, thumb);
                    }
                }
            }
            Kind::Input { value, caret, area: Some(area), .. } => {
                background(self, "input", if ui.focused == Some(id) { "focused" } else { "" });
                let px = scale * ui.text_unit;
                let lh = self.font.line_height * px;
                let (room_w, room_h) = (area.room(n.rect.w).max(ui.text_unit) * scale, r.h - 8.0 * scale);
                let rows = area.rows(value, &self.font, Some(room_w / px));
                let max_scroll = (rows.len() as f32 * lh - room_h).max(0.0);
                area.max_scroll.set(max_scroll / scale);
                let ri = super::row_of(&rows, *caret);
                let caret_x = rows[ri].x(*caret - rows[ri].at) * px;
                let caret_y = ri as f32 * lh;
                // Moved only as far as keeps the caret in sight, so the text stays put while it
                // moves about inside.
                let [mut sx, mut sy] = area.scroll.get().map(|v| v * scale);
                sy = sy.clamp(0.0, max_scroll);
                if ui.focused == Some(id) && area.follow_caret.replace(false) {
                    sx = if area.wrap { 0.0 } else { sx.min(caret_x).max(caret_x + px - room_w).max(0.0) };
                    sy = sy.min(caret_y).max(caret_y + lh - room_h).max(0.0);
                }
                area.scroll.set([sx / scale, sy / scale]);
                let (tx, ty) = (r.x + 4.0 * scale - sx, r.y + 4.0 * scale - sy);
                let start = self.quads.len();
                if let Some(a) = ui.anchor.filter(|&a| ui.focused == Some(id) && a != *caret) {
                    let (lo, hi) = (a.min(*caret), a.max(*caret));
                    for (i, row) in rows.iter().enumerate() {
                        let len = row.end - row.start;
                        if hi < row.at || lo > row.at + len {
                            continue;
                        }
                        let x0 = row.x(lo.saturating_sub(row.at)) * px;
                        // Past a line's end the selection takes the line break too.
                        let past = hi > row.at + len && rows.get(i + 1).is_none_or(|n| n.line != row.line);
                        let x1 = row.x(hi - row.at) * px + if past { px * 4.0 } else { 0.0 };
                        if x1 > x0 {
                            let rect = Rect { x: tx + x0, y: ty + i as f32 * lh, w: x1 - x0, h: lh };
                            self.class_background(gpu, assets, look, "input_selection", "", rect, scale);
                        }
                    }
                }
                for (i, row) in rows.iter().enumerate() {
                    let y = ty + i as f32 * lh;
                    if y + lh < r.y || y > r.y + r.h {
                        continue;
                    }
                    let layout = super::text::layout(&row.spans, &self.font, None);
                    self.glyph_run(&layout.items, tx + row.indent * px, y, px, look.text("input", ""), None, icons);
                }
                if ui.focused == Some(id) {
                    let rect = Rect { x: tx + caret_x, y: ty + caret_y, w: px.max(1.0), h: lh };
                    self.class_background(gpu, assets, look, "caret", "", rect, scale);
                }
                let field =
                    [r.x + 2.0 * scale, r.y + 2.0 * scale, r.x + r.w - (4.0 + super::Scrollbar::ROOM) * scale, r.y + r.h - 2.0 * scale];
                for q in &mut self.quads[start..] {
                    q.clip = field;
                }
            }
            Kind::Input { value, caret, .. } => {
                background(self, "input", if ui.focused == Some(id) { "focused" } else { "" });
                let px = scale * ui.text_unit;
                let spans = super::text::plain(value);
                let layout = super::text::layout(&spans, &self.font, None);
                let before: String = value.chars().take(*caret).collect();
                let caret_x = super::text::layout(&super::text::plain(&before), &self.font, None).width * px;
                // Text longer than the field slides left so the caret stays visible; the rest is
                // clipped to the field.
                let room = r.w - 8.0 * scale;
                let shift = (caret_x - room + px).max(0.0);
                let tx = r.x + 4.0 * scale - shift;
                let ty = r.y + (r.h - 16.0 * px) / 2.0;
                let start = self.quads.len();
                if let Some(a) = ui.anchor.filter(|&a| ui.focused == Some(id) && a != *caret) {
                    let x_at = |n: usize| {
                        super::text::layout(&super::text::plain(&value.chars().take(n).collect::<String>()), &self.font, None).width * px
                    };
                    let (x0, x1) = (x_at(a.min(*caret)), x_at(a.max(*caret)));
                    self.class_background(
                        gpu,
                        assets,
                        look,
                        "input_selection",
                        "",
                        Rect { x: tx + x0, y: ty, w: x1 - x0, h: 16.0 * px },
                        scale,
                    );
                }
                self.glyph_run(&layout.items, tx, ty, px, look.text("input", ""), None, icons);
                if ui.focused == Some(id) {
                    self.class_background(
                        gpu,
                        assets,
                        look,
                        "caret",
                        "",
                        Rect { x: tx + caret_x, y: ty, w: px.max(1.0), h: 16.0 * px },
                        scale,
                    );
                }
                let field = [r.x + 2.0 * scale, r.y, r.x + r.w - 2.0 * scale, r.y + r.h];
                for q in &mut self.quads[start..] {
                    q.clip = field;
                }
            }
            Kind::Custom { tag, data } => {
                // What engine-drawn nodes use, loaded for `draw_loaded`.
                for class in ["slot", "hotbar", "hotbar_selected", "slot_highlight", "well", "crosshair", "effect", "close"] {
                    if let Some(name) = look.texture(class, "") {
                        if let Some(t) = self.texture(gpu, assets, &name) {
                            self.declared_slicing(assets, &name, [t.1 as f32, t.2 as f32]);
                        }
                    }
                }
                let icon = n
                    .icon
                    .clone()
                    .and_then(|i| self.texture(gpu, assets, &i))
                    .map(|t| t.0);
                custom(self, *tag, *data, r, hovered, icon)
            }
        }
        // Children of a panel or button whose class has a text color read colors from it.
        let own = match &n.kind {
            Kind::Container { class: Some(c) } | Kind::Button { class: c, .. } if look.has_text(c) => Some(c.as_str()),
            _ => None,
        };
        let inner_surface = own.or(surface);
        let clip = n
            .clip
            .map_or([0.0; 4], |c| [c.x * scale, c.y * scale, (c.x + c.w) * scale, (c.y + c.h) * scale]);
        for (_, _, stack_clip) in &mut self.stacks[stack_start..] {
            *stack_clip = clip;
        }
        for q in &mut self.overlays[overlay_start..] {
            q.clip = clip;
        }
        if n.clip.is_some() {
            for q in &mut self.quads[quad_start..] {
                // Quads may carry their own clip (text fields): keep the overlap of both.
                q.clip = if q.clip[2] > q.clip[0] {
                    [q.clip[0].max(clip[0]), q.clip[1].max(clip[1]), q.clip[2].min(clip[2]), q.clip[3].min(clip[3])]
                } else {
                    clip
                };
            }
        }
        self.icon_clips.resize(icon_start, [0.0; 4]);
        self.icon_clips.resize(icons.len(), clip);
        for &c in &n.children {
            self.node(gpu, assets, ui, look, c, scale, icons, custom, inner_surface);
        }
        if let Some(mut bar) = n.scrollbar {
            if let Kind::Input { area: Some(area), .. } = &n.kind {
                bar.offset = area.scroll.get()[1];
            }
            let start = self.quads.len();
            let px = |r: super::Rect| Rect { x: r.x * scale, y: r.y * scale, w: r.w * scale, h: r.h * scale };
            let width = bar.track.w.min(6.0);
            let track = px(super::Rect { x: bar.track.x + (bar.track.w - width) / 2.0, w: width, ..bar.track });
            self.class_background(gpu, assets, look, "scrollbar", "", track, scale);
            let handle = bar.handle();
            let over = ui.dragging_bar() == Some(id);
            self.class_background(gpu, assets, look, "scrollbar_handle", if over { "hover" } else { "" }, px(handle), scale);
            if n.clip.is_some() {
                for q in &mut self.quads[start..] {
                    q.clip = clip;
                }
            }
        }
        let class = match &n.kind {
            Kind::Container { class: Some(c) }
            | Kind::Button { class: c, .. }
            | Kind::Progress { class: c, .. }
            | Kind::Icons { class: c, .. } => Some(c.as_str()),
            Kind::Text(t) => Some(t.class.as_str()),
            _ => None,
        };
        // Item icons are queued apart and do not follow these animations yet.
        if let Some(file) = class.and_then(|c| look.sidecar(c, "animation")) {
            let list = self.anims.entry(file.clone()).or_insert_with(|| {
                let src = assets
                    .read(&file, "animations", "animation.json")
                    .map(|b| String::from_utf8_lossy(&b).into_owned());
                match src.map(|s| crate::model::load_animations(&s)) {
                    Some(Ok(list)) => list.into_iter().map(Arc::new).collect(),
                    Some(Err(e)) => {
                        log::error!("ui animation {file}: {e}");
                        Vec::new()
                    }
                    None => {
                        log::error!("ui animation {file}: no such file");
                        Vec::new()
                    }
                }
            });
            let pick = |name: &str| list.iter().find(|a| a.name == name).cloned();
            let (open, idle) = (pick("open"), pick("idle"));
            if open.is_some() || idle.is_some() {
                let center = [r.x + r.w / 2.0, r.y + r.h / 2.0];
                self.animated
                    .push(Animated { quads: quad_start..self.quads.len(), open, idle, since: ui.shown, center, scale });
            }
        }
    }

    pub fn draw(&mut self, gpu: &mut dyn Backend, list: &mut CommandList, frame: &FrameInfo, gui_scale: f32) {
        if self.quads.is_empty() {
            return;
        }
        // Written every frame anyway, so which frame shows is decided here, by one reading of a
        // `.anim` for all textures.
        if !self.strips.is_empty() {
            let ticks = crate::shaders::time() * crate::world::TPS as f32;
            for q in &mut self.quads {
                if q.mode != ui_mode::FONT {
                    let strip = self
                        .strips
                        .get(&q.tex)
                        .map(|a| (a.frame_at(ticks), a.frame_count));
                    (q.layer, q.index) = strip
                        .map_or((0, 0.0), |((frame, next, blend), count)| (crate::gpu_layout::ui_strip_record(frame, next, count), blend));
                }
            }
        }
        let buf = crate::gpu_layout::frame_buffer(
            gpu,
            &mut self.buffers,
            frame.slot,
            self.quads.len() as u32,
            size_of::<Quad>() as u64,
            usage::STORAGE,
            "ui quads",
        );
        gpu.mapped(buf)[..self.quads.len() * size_of::<Quad>()].copy_from_slice(bytemuck::cast_slice(&self.quads));
        let sb = self.screen[frame.slot];
        let time = crate::shaders::time();
        gpu.mapped(sb)[..16].copy_from_slice(bytemuck::cast_slice(&[frame.width as f32, frame.height as f32, time, gui_scale]));
        list.pipeline(self.pipeline);
        list.bind(crate::gpu_layout::bind::ui::QUADS, buf);
        list.bind(crate::gpu_layout::bind::ui::SCREEN, sb);
        list.draw(self.quads.len() as u32 * 6, 1);
    }
}

#[cfg(test)]
mod slicing_tests {
    use super::*;

    #[test]
    fn gui_sidecar() {
        assert_eq!(parse_gui("border = 2 3 4 5\n", [16.0, 16.0]), Slicing::Nine { size: [16.0, 16.0], border: [2.0, 3.0, 4.0, 5.0] });
        assert_eq!(parse_gui("scaling = tile\nsize = 32 32", [64.0, 64.0]), Slicing::Tile { size: [32.0, 32.0], turn: false });
        assert_eq!(parse_gui("scaling = tile\nturn = random", [32.0, 32.0]), Slicing::Tile { size: [32.0, 32.0], turn: true });
    }
}

#[cfg(test)]
mod animation_tests {
    use super::*;

    #[test]
    fn keyframes_move_quads() {
        let src = r#"{"animations":{"animation.ui.idle":{"loop":true,"animation_length":2,"bones":{"node":{
            "position":{"0":[2,1,0]},"rotation":{"0":[0,0,90]}}}}}}"#;
        let idle = crate::model::load_animations(src)
            .unwrap()
            .pop()
            .map(Arc::new);
        let a = Animated { quads: 0..1, open: None, idle, since: 0.0, center: [10.0, 10.0], scale: 2.0 };
        let mut q = [Quad { p0: [12.0, 10.0], u: [4.0, 0.0], v: [0.0, 4.0], ..Default::default() }];
        crate::shaders::pin_time(true);
        animate(&mut q, &[a]);
        // A quarter turn clockwise about the center, then 2 and 1 GUI pixels right and up.
        let near = |a: [f32; 2], b: [f32; 2]| (a[0] - b[0]).abs() < 1e-4 && (a[1] - b[1]).abs() < 1e-4;
        assert!(
            near(q[0].p0, [14.0, 10.0]) && near(q[0].u, [0.0, 4.0]) && near(q[0].v, [-4.0, 0.0]),
            "{:?} {:?} {:?}",
            q[0].p0,
            q[0].u,
            q[0].v
        );
    }
}

#[cfg(test)]
mod preview_tests {
    use super::*;

    #[test]
    fn orbit_preserves_user_scale() {
        let mut large = crate::content::ModelBox::whole([0; 6]);
        large.max = [4.0, 2.0, 1.0];
        let pixel_scale = |view: ModelView, size: [f32; 2], boxes: &[crate::content::ModelBox]| {
            let matrix = view.projection(size, boxes);
            let origin = matrix.project_point3(glam::Vec3::ZERO);
            let mut scale = glam::Vec2::ZERO;
            for axis in [glam::Vec3::X, glam::Vec3::Y, glam::Vec3::Z] {
                let d = matrix.project_point3(axis) - origin;
                let pixels = glam::Vec2::new(d.x * size[0] * 0.5, d.y * size[1] * 0.5);
                scale += pixels * pixels;
            }
            scale.sqrt()
        };
        for size in [[240.0, 160.0], [120.0, 220.0]] {
            let baseline = pixel_scale(ModelView::default(), size, &[]);
            for boxes in [&[][..], std::slice::from_ref(&large)] {
                for yaw in -8..=8 {
                    for pitch in [-1.3, -0.4, 0.0, 0.7, 1.3] {
                        for zoom in [0.3, 1.0, 3.0] {
                            let scale = pixel_scale(ModelView { yaw: yaw as f32 * 0.4, pitch, zoom }, size, boxes);
                            let error = (scale / (baseline * zoom) - glam::Vec2::ONE)
                                .abs()
                                .max_element();
                            assert!(error < 0.0001, "scale changed with orbit or model size: {scale:?}");
                        }
                    }
                }
            }
        }
    }
}
