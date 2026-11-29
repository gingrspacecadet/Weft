//! WGSL compatibility variant for GPUs without sampled-image descriptor indexing.
//!
//! Texture handles remain ordinary `u32` indices. The variant rewrites samples of
//! `textures[index]` to helpers that look up an atlas page and sample a 2D-array
//! layer. No resource binding is selected dynamically.

use bytemuck::{Pod, Zeroable};

/// All compatibility atlases use this page extent. Keep this in sync with the
/// page size passed to `TextureAtlas::new` by a backend using this prelude.
pub const ATLAS_PAGE_SIZE: u32 = 2048;

/// Physical atlas pool selected by [`AtlasTextureInfo::pool`].
#[repr(u32)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AtlasPool {
    Rgba8Srgb = 0,
    Rgba8Unorm = 1,
    R8Unorm = 2,
    Rgba16Float = 3,
    Surface = 4,
}

/// One logical texture's location in a format-specific atlas array.
///
/// This is exactly 32 bytes and matches `WeftAtlasTextureInfo` in `PRELUDE`. `uv_rect`
/// is `(offset_u, offset_v, scale_u, scale_v)`; the allocator's padding is not
/// included. `max_lod` is the highest mip level uploaded for this texture.
#[repr(C, align(16))]
#[derive(Clone, Copy, Debug, Default, Pod, Zeroable)]
pub struct AtlasTextureInfo {
    pub uv_rect: [f32; 4],
    pub layer: u32,
    pub pool: u32,
    pub max_lod: f32,
    pub _padding: u32,
}

/// Alternative renderer prelude: one metadata SSBO, five statically-bound
/// texture arrays, and the four samplers. Texture pools have distinct formats,
/// but use the same page extent and array-layer convention.
pub(crate) const PRELUDE: &str = r#"
struct WeftAtlasTextureInfo {
    uv_rect: vec4<f32>,
    layer: u32,
    pool: u32,
    max_lod: f32,
    _padding: u32,
}

@group(0) @binding(0) var<storage, read> weft_atlas_texture_info: array<WeftAtlasTextureInfo>;
@group(0) @binding(1) var weft_atlas_srgb: texture_2d_array<f32>;
@group(0) @binding(2) var weft_atlas_unorm: texture_2d_array<f32>;
@group(0) @binding(3) var weft_atlas_r8: texture_2d_array<f32>;
@group(0) @binding(4) var weft_atlas_rgba16f: texture_2d_array<f32>;
@group(0) @binding(5) var weft_atlas_surface: texture_2d_array<f32>;
@group(0) @binding(6) var nearest_clamp: sampler;
@group(0) @binding(7) var linear_clamp: sampler;
@group(0) @binding(8) var nearest_mipped: sampler;
@group(0) @binding(9) var linear_mipped: sampler;

const WEFT_ATLAS_EXTENT: f32 = 2048.0;

fn weft_atlas_sample_level_pool(
    tex: texture_2d_array<f32>,
    samp: sampler,
    uv: vec2<f32>,
    layer: u32,
    level: f32,
    max_lod: f32,
) -> vec4<f32> {
    return textureSampleLevel(tex, samp, uv, layer, clamp(level, 0.0, max_lod));
}

fn weft_atlas_sample_grad_pool(
    tex: texture_2d_array<f32>,
    samp: sampler,
    uv: vec2<f32>,
    layer: u32,
    ddx: vec2<f32>,
    ddy: vec2<f32>,
    max_lod: f32,
) -> vec4<f32> {
    let rho = max(length(ddx * WEFT_ATLAS_EXTENT), length(ddy * WEFT_ATLAS_EXTENT));
    let lod = max(0.0, log2(max(rho, 1.0)));
    let factor = exp2(min(0.0, max_lod - lod));
    return textureSampleGrad(tex, samp, uv, layer, ddx * factor, ddy * factor);
}

fn weft_atlas_sample(index: u32, samp: sampler, uv: vec2<f32>) -> vec4<f32> {
    let info = weft_atlas_texture_info[index];
    let clamped_uv = clamp(uv, vec2<f32>(0.0), vec2<f32>(1.0));
    let at = clamped_uv * info.uv_rect.zw + info.uv_rect.xy;
    // Compute derivatives before the non-uniform pool switch. Sampling with
    // explicit gradients remains well-defined when neighbouring lanes select
    // different format pools.
    let ddx = dpdx(uv) * info.uv_rect.zw;
    let ddy = dpdy(uv) * info.uv_rect.zw;
    switch info.pool {
        case 0u: { return weft_atlas_sample_grad_pool(weft_atlas_srgb, samp, at, info.layer, ddx, ddy, info.max_lod); }
        case 1u: { return weft_atlas_sample_grad_pool(weft_atlas_unorm, samp, at, info.layer, ddx, ddy, info.max_lod); }
        case 2u: { return weft_atlas_sample_grad_pool(weft_atlas_r8, samp, at, info.layer, ddx, ddy, info.max_lod); }
        case 3u: { return weft_atlas_sample_grad_pool(weft_atlas_rgba16f, samp, at, info.layer, ddx, ddy, info.max_lod); }
        case 4u: { return weft_atlas_sample_grad_pool(weft_atlas_surface, samp, at, info.layer, ddx, ddy, info.max_lod); }
        default: { return vec4<f32>(0.0); }
    }
}

fn weft_atlas_sample_level(index: u32, samp: sampler, uv: vec2<f32>, level: f32) -> vec4<f32> {
    let info = weft_atlas_texture_info[index];
    let clamped_uv = clamp(uv, vec2<f32>(0.0), vec2<f32>(1.0));
    let at = clamped_uv * info.uv_rect.zw + info.uv_rect.xy;
    switch info.pool {
        case 0u: { return weft_atlas_sample_level_pool(weft_atlas_srgb, samp, at, info.layer, level, info.max_lod); }
        case 1u: { return weft_atlas_sample_level_pool(weft_atlas_unorm, samp, at, info.layer, level, info.max_lod); }
        case 2u: { return weft_atlas_sample_level_pool(weft_atlas_r8, samp, at, info.layer, level, info.max_lod); }
        case 3u: { return weft_atlas_sample_level_pool(weft_atlas_rgba16f, samp, at, info.layer, level, info.max_lod); }
        case 4u: { return weft_atlas_sample_level_pool(weft_atlas_surface, samp, at, info.layer, level, info.max_lod); }
        default: { return vec4<f32>(0.0); }
    }
}

fn weft_atlas_sample_grad(index: u32, samp: sampler, uv: vec2<f32>, ddx: vec2<f32>, ddy: vec2<f32>) -> vec4<f32> {
    let info = weft_atlas_texture_info[index];
    let clamped_uv = clamp(uv, vec2<f32>(0.0), vec2<f32>(1.0));
    let at = clamped_uv * info.uv_rect.zw + info.uv_rect.xy;
    let dx = ddx * info.uv_rect.zw;
    let dy = ddy * info.uv_rect.zw;
    switch info.pool {
        case 0u: { return weft_atlas_sample_grad_pool(weft_atlas_srgb, samp, at, info.layer, dx, dy, info.max_lod); }
        case 1u: { return weft_atlas_sample_grad_pool(weft_atlas_unorm, samp, at, info.layer, dx, dy, info.max_lod); }
        case 2u: { return weft_atlas_sample_grad_pool(weft_atlas_r8, samp, at, info.layer, dx, dy, info.max_lod); }
        case 3u: { return weft_atlas_sample_grad_pool(weft_atlas_rgba16f, samp, at, info.layer, dx, dy, info.max_lod); }
        case 4u: { return weft_atlas_sample_grad_pool(weft_atlas_surface, samp, at, info.layer, dx, dy, info.max_lod); }
        default: { return vec4<f32>(0.0); }
    }
}
"#;

/// Rewrite only the global texture-table forms of the three sampling builtins
/// used by Weft. Other textures (notably standalone depth resources) are left
/// alone. The scanner balances nested brackets and skips WGSL comments, so
/// texture indices may be arbitrary expressions rather than simple names.
pub(crate) fn rewrite_texture_samples(source: &str) -> String {
    let bytes = source.as_bytes();
    let mut out = String::with_capacity(source.len());
    let mut copied = 0;
    let mut i = 0;

    while i < bytes.len() {
        if bytes[i] == b'/' && i + 1 < bytes.len() {
            if bytes[i + 1] == b'/' {
                i = skip_line_comment(bytes, i + 2);
                continue;
            }
            if bytes[i + 1] == b'*' {
                i = skip_block_comment(bytes, i + 2);
                continue;
            }
        }

        if !is_ident_start(bytes[i]) {
            i += 1;
            continue;
        }

        let ident_start = i;
        i += 1;
        while i < bytes.len() && is_ident_continue(bytes[i]) {
            i += 1;
        }
        let Some(replacement) = sample_name(&source[ident_start..i]) else { continue };

        let open = skip_trivia(bytes, i);
        if bytes.get(open) != Some(&b'(') {
            continue;
        }
        let arg = skip_trivia(bytes, open + 1);
        if !starts_ident(bytes, arg, b"textures") {
            continue;
        }
        let after_name = skip_trivia(bytes, arg + b"textures".len());
        if bytes.get(after_name) != Some(&b'[') {
            continue;
        }
        let index_start = after_name + 1;
        let Some(index_end) = matching_square_bracket(bytes, after_name) else { continue };
        if bytes.get(skip_trivia(bytes, index_end + 1)) != Some(&b',') {
            continue;
        }

        out.push_str(&source[copied..ident_start]);
        out.push_str(replacement);
        out.push('(');
        out.push_str(&source[index_start..index_end]);
        copied = index_end + 1;
        i = copied;
    }

    out.push_str(&source[copied..]);
    out
}

fn sample_name(name: &str) -> Option<&'static str> {
    match name {
        "textureSample" => Some("weft_atlas_sample"),
        "textureSampleLevel" => Some("weft_atlas_sample_level"),
        "textureSampleGrad" => Some("weft_atlas_sample_grad"),
        _ => None,
    }
}

fn is_ident_start(c: u8) -> bool {
    c == b'_' || c.is_ascii_alphabetic()
}

fn is_ident_continue(c: u8) -> bool {
    is_ident_start(c) || c.is_ascii_digit()
}

fn starts_ident(bytes: &[u8], at: usize, ident: &[u8]) -> bool {
    bytes.get(at..at + ident.len()) == Some(ident)
        && bytes.get(at + ident.len()).is_none_or(|c| !is_ident_continue(*c))
}

fn skip_line_comment(bytes: &[u8], mut i: usize) -> usize {
    while i < bytes.len() && bytes[i] != b'\n' {
        i += 1;
    }
    i
}

fn skip_block_comment(bytes: &[u8], mut i: usize) -> usize {
    let mut depth = 1u32;
    while i < bytes.len() && depth != 0 {
        if i + 1 < bytes.len() && bytes[i] == b'/' && bytes[i + 1] == b'*' {
            depth += 1;
            i += 2;
        } else if i + 1 < bytes.len() && bytes[i] == b'*' && bytes[i + 1] == b'/' {
            depth -= 1;
            i += 2;
        } else {
            i += 1;
        }
    }
    i
}

fn skip_trivia(bytes: &[u8], mut i: usize) -> usize {
    loop {
        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        if i + 1 < bytes.len() && bytes[i] == b'/' && bytes[i + 1] == b'/' {
            i = skip_line_comment(bytes, i + 2);
        } else if i + 1 < bytes.len() && bytes[i] == b'/' && bytes[i + 1] == b'*' {
            i = skip_block_comment(bytes, i + 2);
        } else {
            return i;
        }
    }
}

fn matching_square_bracket(bytes: &[u8], open: usize) -> Option<usize> {
    let mut depth = 1u32;
    let mut i = open + 1;
    while i < bytes.len() {
        if i + 1 < bytes.len() && bytes[i] == b'/' && bytes[i + 1] == b'/' {
            i = skip_line_comment(bytes, i + 2);
        } else if i + 1 < bytes.len() && bytes[i] == b'/' && bytes[i + 1] == b'*' {
            i = skip_block_comment(bytes, i + 2);
        } else {
            match bytes[i] {
                b'[' => depth += 1,
                b']' => {
                    depth -= 1;
                    if depth == 0 {
                        return Some(i);
                    }
                }
                _ => {}
            }
            i += 1;
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use naga::valid::{Capabilities, ValidationFlags, Validator};

    #[test]
    fn rewrites_dynamic_sample_indices() {
        let source = r#"
            let a = textureSample(textures[in.layer], nearest_clamp, in.uv);
            let b = textureSampleLevel(textures[in.data.y & MASK], linear_mipped, uv, 2.0);
            let c = textureSampleGrad(textures[frames[i].tex], linear_mipped, uv, dx, dy);
        "#;
        let rewritten = rewrite_texture_samples(source);
        assert!(rewritten.contains("weft_atlas_sample(in.layer, nearest_clamp, in.uv)"));
        assert!(rewritten.contains("weft_atlas_sample_level(in.data.y & MASK, linear_mipped, uv, 2.0)"));
        assert!(rewritten.contains("weft_atlas_sample_grad(frames[i].tex, linear_mipped, uv, dx, dy)"));
    }

    #[test]
    fn skips_comments_and_non_global_textures() {
        let source = r#"
            // textureSample(textures[0], nearest_clamp, uv)
            let a = textureSample(other_texture, nearest_clamp, uv);
            let b = textureSample(textures[indices[i /* nested */]], nearest_clamp, uv);
        "#;
        let rewritten = rewrite_texture_samples(source);
        assert!(rewritten.contains("// textureSample(textures[0], nearest_clamp, uv)"));
        assert!(rewritten.contains("textureSample(other_texture, nearest_clamp, uv)"));
        assert!(rewritten.contains("weft_atlas_sample(indices[i /* nested */], nearest_clamp, uv)"));
    }

    #[test]
    fn generated_prelude_and_rewritten_sampling_validate() {
        let body = rewrite_texture_samples(r#"
            @fragment
            fn fs(@location(0) @interpolate(flat) id: u32, @location(1) uv: vec2<f32>) -> @location(0) vec4<f32> {
                let a = textureSample(textures[id], nearest_clamp, uv);
                let b = textureSampleLevel(textures[id], linear_mipped, uv, 2.0);
                return a + b;
            }
        "#);
        let source = format!("{}\n{}", PRELUDE, body);
        let module = naga::front::wgsl::parse_str(&source).unwrap();
        Validator::new(ValidationFlags::all(), Capabilities::all())
            .validate(&module)
            .unwrap();
    }

    #[test]
    fn gpu_metadata_matches_wgsl_record_size() {
        assert_eq!(std::mem::size_of::<AtlasTextureInfo>(), 32);
        assert_eq!(std::mem::align_of::<AtlasTextureInfo>(), 16);
    }
}
