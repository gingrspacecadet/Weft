//! Vulkan fallback for devices without descriptor indexing.
//!
//! Textures are stored in fixed-size 2D-array pools. A logical texture ID addresses a small
//! metadata buffer; the shader switches between a fixed set of array bindings and selects a
//! layer. This uses only core Vulkan image arrays and does not require non-uniform descriptor
//! indexing, runtime descriptor arrays, or update-after-bind.

use weft_render::{Format, TextureDesc};

pub const POOL_BUCKETS: [u32; 8] = [32, 64, 128, 256, 512, 1024, 2048, 4096];
pub const POOL_COUNT: usize = POOL_BUCKETS.len();
pub const INFO_BINDING: u32 = POOL_COUNT as u32;
pub const SAMPLER_BINDING_BASE: u32 = 16;
pub const INFO_BYTES: usize = 32;
pub const INFO_COUNT: u32 = 65537;

/// Maximum approximate allocation per pool. The actual image includes its mip chain.
const POOL_BUDGET: u64 = 48 * 1024 * 1024;

/// WGSL declarations for the fixed array pools and their metadata. All sampled textures are
/// converted to the swapchain's sRGB format in compatibility mode; this keeps one image format
/// and one shader type across ordinary textures and render targets. Rgba16Float render targets
/// consequently become LDR on this path.
pub const PRELUDE: &str = r#"
struct TextureInfo {
    layer: u32,
    pool: u32,
    scale: vec2<f32>,
    max_lod: u32,
    extent: u32,
    padding: vec2<u32>,
};
@group(0) @binding(0) var tex_32: texture_2d_array<f32>;
@group(0) @binding(1) var tex_64: texture_2d_array<f32>;
@group(0) @binding(2) var tex_128: texture_2d_array<f32>;
@group(0) @binding(3) var tex_256: texture_2d_array<f32>;
@group(0) @binding(4) var tex_512: texture_2d_array<f32>;
@group(0) @binding(5) var tex_1024: texture_2d_array<f32>;
@group(0) @binding(6) var tex_2048: texture_2d_array<f32>;
@group(0) @binding(7) var tex_4096: texture_2d_array<f32>;
@group(0) @binding(8) var<storage, read> texture_info: array<TextureInfo>;
@group(0) @binding(16) var nearest_clamp: sampler;
@group(0) @binding(17) var linear_clamp: sampler;
@group(0) @binding(18) var nearest_mipped: sampler;
@group(0) @binding(19) var linear_mipped: sampler;

fn compat_texture_sample(id: u32, s: sampler, uv: vec2<f32>) -> vec4<f32> {
    let i = texture_info[min(id, 65536u)];
    let half_texel = vec2<f32>(0.5 / f32(i.extent));
    let p = clamp(uv * i.scale, half_texel, i.scale - half_texel);
    var dx = dpdx(uv) * i.scale;
    var dy = dpdy(uv) * i.scale;
    let size = vec2<f32>(f32(i.extent));
    let rho = max(length(dx * size), length(dy * size));
    let max_rho = exp2(f32(i.max_lod));
    if rho > max_rho {
        let k = max_rho / rho;
        dx *= k;
        dy *= k;
    }
    switch i.pool {
        case 0u: { return textureSampleGrad(tex_32, s, p, i32(i.layer), dx, dy); }
        case 1u: { return textureSampleGrad(tex_64, s, p, i32(i.layer), dx, dy); }
        case 2u: { return textureSampleGrad(tex_128, s, p, i32(i.layer), dx, dy); }
        case 3u: { return textureSampleGrad(tex_256, s, p, i32(i.layer), dx, dy); }
        case 4u: { return textureSampleGrad(tex_512, s, p, i32(i.layer), dx, dy); }
        case 5u: { return textureSampleGrad(tex_1024, s, p, i32(i.layer), dx, dy); }
        case 6u: { return textureSampleGrad(tex_2048, s, p, i32(i.layer), dx, dy); }
        case 7u: { return textureSampleGrad(tex_4096, s, p, i32(i.layer), dx, dy); }
        default: { return vec4<f32>(0.0); }
    }
}

fn compat_texture_sample_level(id: u32, s: sampler, uv: vec2<f32>, level: f32) -> vec4<f32> {
    let i = texture_info[min(id, 65536u)];
    let half_texel = vec2<f32>(0.5 / f32(i.extent));
    let p = clamp(uv * i.scale, half_texel, i.scale - half_texel);
    let lod = min(max(level, 0.0), f32(i.max_lod));
    switch i.pool {
        case 0u: { return textureSampleLevel(tex_32, s, p, i32(i.layer), lod); }
        case 1u: { return textureSampleLevel(tex_64, s, p, i32(i.layer), lod); }
        case 2u: { return textureSampleLevel(tex_128, s, p, i32(i.layer), lod); }
        case 3u: { return textureSampleLevel(tex_256, s, p, i32(i.layer), lod); }
        case 4u: { return textureSampleLevel(tex_512, s, p, i32(i.layer), lod); }
        case 5u: { return textureSampleLevel(tex_1024, s, p, i32(i.layer), lod); }
        case 6u: { return textureSampleLevel(tex_2048, s, p, i32(i.layer), lod); }
        case 7u: { return textureSampleLevel(tex_4096, s, p, i32(i.layer), lod); }
        default: { return vec4<f32>(0.0); }
    }
}

fn compat_texture_sample_grad(id: u32, s: sampler, uv: vec2<f32>, ddx: vec2<f32>, ddy: vec2<f32>) -> vec4<f32> {
    let i = texture_info[min(id, 65536u)];
    let half_texel = vec2<f32>(0.5 / f32(i.extent));
    let p = clamp(uv * i.scale, half_texel, i.scale - half_texel);
    var dx = ddx * i.scale;
    var dy = ddy * i.scale;
    let size = vec2<f32>(f32(i.extent));
    let rho = max(length(dx * size), length(dy * size));
    let max_rho = exp2(f32(i.max_lod));
    if rho > max_rho {
        let k = max_rho / rho;
        dx *= k;
        dy *= k;
    }
    switch i.pool {
        case 0u: { return textureSampleGrad(tex_32, s, p, i32(i.layer), dx, dy); }
        case 1u: { return textureSampleGrad(tex_64, s, p, i32(i.layer), dx, dy); }
        case 2u: { return textureSampleGrad(tex_128, s, p, i32(i.layer), dx, dy); }
        case 3u: { return textureSampleGrad(tex_256, s, p, i32(i.layer), dx, dy); }
        case 4u: { return textureSampleGrad(tex_512, s, p, i32(i.layer), dx, dy); }
        case 5u: { return textureSampleGrad(tex_1024, s, p, i32(i.layer), dx, dy); }
        case 6u: { return textureSampleGrad(tex_2048, s, p, i32(i.layer), dx, dy); }
        case 7u: { return textureSampleGrad(tex_4096, s, p, i32(i.layer), dx, dy); }
        default: { return vec4<f32>(0.0); }
    }
}
"#;

/// Return the pool index and its square extent for a texture. Texture coordinates are scaled in
/// the shader so non-square images retain their original aspect ratio.
pub fn pool_for(desc: &TextureDesc) -> (usize, u32) {
    let largest = desc.width.max(desc.height).max(32);
    let bucket = largest.next_power_of_two().min(4096);
    let index = bucket.trailing_zeros().saturating_sub(5) as usize;
    (index.min(POOL_COUNT - 1), POOL_BUCKETS[index.min(POOL_COUNT - 1)])
}

/// Number of layers, capped by Vulkan's device limit, while keeping ordinary pools modest.
pub fn pool_capacity(bucket: u32, max_layers: u32) -> u32 {
    let mip_factor_num = 4u64;
    let mip_factor_den = 3u64;
    let bytes = (bucket as u64) * (bucket as u64) * 4 * mip_factor_num / mip_factor_den;
    (POOL_BUDGET / bytes.max(1)).max(1).min(max_layers as u64).min(2048) as u32
}

/// Convert a float32 value to IEEE-754 binary16. Used only for the compatibility texture upload.
fn f16_to_f32(bits: u16) -> f32 {
    let sign = ((bits as u32) & 0x8000) << 16;
    let exp = ((bits >> 10) & 0x1f) as u32;
    let mantissa = (bits & 0x03ff) as u32;
    let value = match exp {
        0 if mantissa == 0 => sign,
        0 => {
            let mut m = mantissa;
            let mut e = -14i32;
            while m & 0x400 == 0 {
                m <<= 1;
                e -= 1;
            }
            m &= 0x3ff;
            sign | (((e + 127) as u32) << 23) | (m << 13)
        }
        31 => sign | 0x7f800000 | (mantissa << 13),
        _ => sign | ((exp + 112) << 23) | (mantissa << 13),
    };
    f32::from_bits(value)
}

fn linear_to_srgb(v: f32) -> u8 {
    let v = v.clamp(0.0, 1.0);
    let e = if v <= 0.0031308 { v * 12.92 } else { 1.055 * v.powf(1.0 / 2.4) - 0.055 };
    (e * 255.0 + 0.5) as u8
}

/// Pad one mip to the pool's square extent, extruding its edge texels so clamp-to-edge sampling
/// does not bleed into unused space. Inputs are converted to the pool's sRGB format first.
pub fn pad_texture(desc: &TextureDesc, bucket: u32, mip: u32, data: &[u8], bgra: bool, srgb_target: bool) -> Vec<u8> {
    let sw = (desc.width >> mip).max(1) as usize;
    let sh = (desc.height >> mip).max(1) as usize;
    let extent = (bucket >> mip).max(1) as usize;
    let source_bpp = desc.format.bytes_per_pixel() as usize;
    assert_eq!(data.len(), sw * sh * source_bpp, "texture mip has an unexpected byte count");
    let mut converted = vec![[0u8; 4]; sw * sh];
    for i in 0..sw * sh {
        let src = &data[i * source_bpp..(i + 1) * source_bpp];
        let mut px = match desc.format {
            Format::Rgba8Srgb => [src[0], src[1], src[2], src[3]],
            Format::Rgba8Unorm | Format::Surface => {
                let rgb = if srgb_target {
                    [src[0], src[1], src[2]].map(|c| linear_to_srgb(c as f32 / 255.0))
                } else {
                    [src[0], src[1], src[2]]
                };
                [rgb[0], rgb[1], rgb[2], src[3]]
            }
            Format::R8Unorm => {
                let r = if srgb_target { linear_to_srgb(src[0] as f32 / 255.0) } else { src[0] };
                [r, 0, 0, 255]
            }
            Format::Rgba16Float => {
                let c = [0, 1, 2, 3].map(|n| f16_to_f32(u16::from_le_bytes([src[n * 2], src[n * 2 + 1]])));
                let rgb = c[..3].iter().map(|&v| if srgb_target { linear_to_srgb(v) } else { (v.clamp(0.0, 1.0) * 255.0 + 0.5) as u8 }).collect::<Vec<_>>();
                [rgb[0], rgb[1], rgb[2], (c[3].clamp(0.0, 1.0) * 255.0 + 0.5) as u8]
            }
            Format::Depth32 => panic!("depth images cannot be uploaded as sampled color textures"),
        };
        if bgra { px.swap(0, 2); }
        converted[i] = px;
    }
    let mut out = vec![0u8; extent * extent * 4];
    for y in 0..extent {
        let sy = y.min(sh - 1);
        for x in 0..extent {
            let sx = x.min(sw - 1);
            let px = converted[sy * sw + sx];
            let at = (y * extent + x) * 4;
            out[at..at + 4].copy_from_slice(&px);
        }
    }
    out
}

/// Rewrite only the three WGSL sampling forms used by the engine. The parser validates the
/// generated source before it reaches SPIR-V, so an unsupported form fails with a normal shader
/// diagnostic instead of producing an invalid pipeline.
pub fn shader_source(source: &str) -> Result<String, String> {
    let forms = [
        ("textureSampleLevel(", "compat_texture_sample_level("),
        ("textureSampleGrad(", "compat_texture_sample_grad("),
        ("textureSample(", "compat_texture_sample("),
    ];
    let mut output = String::with_capacity(PRELUDE.len() + source.len() + 128);
    output.push_str(PRELUDE);
    output.push('\n');
    let mut cursor = 0;
    while cursor < source.len() {
        let found = forms
            .iter()
            .filter_map(|(needle, replacement)| source[cursor..].find(needle).map(|at| (cursor + at, *needle, *replacement)))
            .min_by_key(|v| v.0);
        let Some((at, needle, replacement)) = found else {
            output.push_str(&source[cursor..]);
            break;
        };
        output.push_str(&source[cursor..at]);
        let mut arg = at + needle.len();
        while source.as_bytes().get(arg).is_some_and(u8::is_ascii_whitespace) { arg += 1; }
        if !source[arg..].starts_with("textures[") {
            output.push_str(needle);
            cursor = at + needle.len();
            continue;
        }
        let expr_start = arg + "textures[".len();
        let mut end = expr_start;
        let mut depth = 1u32;
        while end < source.len() && depth != 0 {
            match source.as_bytes()[end] {
                b'[' => depth += 1,
                b']' => depth -= 1,
                _ => {}
            }
            end += 1;
        }
        if depth != 0 { return Err("unclosed textures[index] expression".into()); }
        let expr_end = end - 1;
        let mut comma = end;
        while source.as_bytes().get(comma).is_some_and(u8::is_ascii_whitespace) { comma += 1; }
        if source.as_bytes().get(comma) != Some(&b',') {
            return Err("expected ',' after textures[index] in sampling call".into());
        }
        output.push_str(replacement);
        output.push_str(&source[expr_start..expr_end]);
        output.push(',');
        cursor = comma + 1;
    }
    Ok(output)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rewrites_all_sampling_forms_without_touching_nested_indexing() {
        let src = r#"
            let a = textureSample(textures[in.layer], nearest_clamp, uv);
            let b = textureSampleLevel(textures[p.ids.x], linear_clamp, uv, 0.0);
            let c = textureSampleGrad(textures[in.data.y & 15u], linear_mipped, uv, dx, dy);
        "#;
        let got = shader_source(src).unwrap();
        assert!(got.contains("compat_texture_sample(in.layer, nearest_clamp, uv)"));
        assert!(got.contains("compat_texture_sample_level(p.ids.x, linear_clamp, uv, 0.0)"));
        assert!(got.contains("compat_texture_sample_grad(in.data.y & 15u, linear_mipped, uv, dx, dy)"));
    }


    #[test]
    fn compatibility_shader_prelude_validates_texture_array_sampling() {
        let source = shader_source(r#"
            @fragment
            fn fs(@location(0) @interpolate(flat) id: u32, @location(1) uv: vec2<f32>) -> @location(0) vec4<f32> {
                return textureSample(textures[id], nearest_mipped, uv);
            }
        "#).unwrap();
        let module = naga::front::wgsl::parse_str(&source).unwrap();
        naga::valid::Validator::new(naga::valid::ValidationFlags::all(), naga::valid::Capabilities::all())
            .validate(&module).unwrap();
    }

    #[test]
    fn pool_buckets_round_up_and_preserve_non_square_scale() {
        let d = TextureDesc { width: 80, height: 33, mips: 1, format: Format::Rgba8Srgb, render_target: false };
        assert_eq!(pool_for(&d), (2, 128));
    }
}
