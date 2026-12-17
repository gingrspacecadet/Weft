@group(1) @binding(0) var depth: texture_depth_multisampled_2d;
@group(1) @binding(1) var<storage, read_write> out: array<f32>;

@compute @workgroup_size(8, 8)
fn main(@builtin(global_invocation_id) id: vec3<u32>) {
    let size = textureDimensions(depth);
    if id.x < size.x && id.y < size.y {
        var farthest = 1.0;
        let count = textureNumSamples(depth);
        for (var sample = 0u; sample < count; sample++) {
            farthest = min(farthest, textureLoad(depth, vec2<i32>(id.xy), i32(sample)));
        }
        out[id.y * size.x + id.x] = farthest;
    }
}
