//! Noise in 32-bit integers only (wrapping arithmetic, shifts, integer division), so the CPU and
//! the GPU compute the same bits: WGSL has neither doubles nor 64-bit integers, and float
//! results may differ between GPUs. The engine's `shaders/terrain.wgsl` is a line-by-line
//! copy; keep them in step (testkit's `gpu_terrain` and `core:terrain_check` compare cubes).
//!
//! Positions are in 1/16 block (`Q4`), noise values, weights and fractions in 1/4096 (`Q12`).

/// What the terrain's noises are salted with, one name each: the CPU uses these and the GPU gets
/// the seeds made from them (`gpu_layout::terrain::SEEDS`).
pub mod salt {
    pub const CONTINENT: u64 = 0x11;
    pub const TEMPERATURE: u64 = 0x22;
    pub const HUMIDITY: u64 = 0x33;
    pub const HILLS: u64 = 0x55;
    pub const MOUNTAINS: u64 = 0x66;
    pub const PLATEAUS: u64 = 0x77;
    pub const CANYONS: u64 = 0x88;
    pub const DUNES: u64 = 0x99;
    pub const CRATERS: u64 = 0xC7A7;
    /// The two noodle cave fields, the cheese caverns and the cavern roof's patches.
    pub const CAVE_A: u64 = 0xC1;
    pub const CAVE_B: u64 = 0xC2;
    pub const CAVERN: u64 = 0xC3;
    pub const CAVERN_ROOF: u64 = 0xC4;
    pub const LAVA: u64 = 0x1A7A;
    pub const CLIMB: u64 = 0x51E1;
    pub const WORN: u64 = 0xE01D;
    pub const RIDGES: u64 = 0x06E0;
    pub const STRATA_EDGE: u64 = WORN ^ 0xED6E;
    pub const STRATA_MARBLE: u64 = 0x4D415242;
    pub const STRATA_SAND: u64 = 0x5A4D;
    /// Cave biome `k` uses `CAVE_BIOME ^ k`.
    pub const CAVE_BIOME: u64 = 0xCB10;
}

/// 1.0 in Q12.
pub const ONE: i32 = 4096;

#[inline]
pub fn fmix(mut h: u32) -> u32 {
    h ^= h >> 16;
    h = h.wrapping_mul(0x85EB_CA6B);
    h ^= h >> 13;
    h = h.wrapping_mul(0xC2B2_AE35);
    h ^ (h >> 16)
}

#[inline]
pub fn hash(seed: u32, x: i32, y: i32, z: i32) -> u32 {
    fmix(seed ^ fmix(x as u32 ^ fmix(y as u32 ^ fmix(z as u32 ^ 0x27D4_EB2F))))
}

/// A 32-bit seed for one field of a 64-bit world seed.
pub fn seed32(seed: u64, salt: u64) -> u32 {
    let s = seed ^ salt;
    fmix(s as u32 ^ fmix((s >> 32) as u32))
}

/// Floor division and the remainder in `0..d` (`d > 0`).
#[inline]
pub fn div_floor(p: i32, d: i32) -> (i32, i32) {
    let mut q = p / d;
    if p % d != 0 && p < 0 {
        q -= 1;
    }
    (q, p - q * d)
}

/// Cell and Q12 fraction of position `p` (Q4) on a lattice of `scale` (Q4, at most 2^20).
#[inline]
fn lattice(p: i32, scale: i32) -> (i32, i32) {
    let s = scale.clamp(1, (1 << 20) - 1);
    let (cell, r) = div_floor(p, s);
    (cell, ((r as u32 * 4096) / s as u32) as i32)
}

#[inline]
fn fade(t: i32) -> i32 {
    let t3 = (((t * t) >> 12) * t) >> 12;
    (t3 * (((t * (t * 6 - 15 * ONE)) >> 12) + 10 * ONE)) >> 12
}

#[inline]
fn lerp(a: i32, b: i32, t: i32) -> i32 {
    a + (((b - a) * t) >> 12)
}

#[inline]
fn grad2(h: u32, x: i32, y: i32) -> i32 {
    match h & 7 {
        0 => x + y,
        1 => x - y,
        2 => -x + y,
        3 => -x - y,
        4 => x,
        5 => -x,
        6 => y,
        _ => -y,
    }
}

#[inline]
fn grad3(h: u32, x: i32, y: i32, z: i32) -> i32 {
    match h % 12 {
        0 => x + y,
        1 => -x + y,
        2 => x - y,
        3 => -x - y,
        4 => x + z,
        5 => -x + z,
        6 => x - z,
        7 => -x - z,
        8 => y + z,
        9 => -y + z,
        10 => y - z,
        _ => -y - z,
    }
}

/// About -1..1 (Q12) at (`x`, `y`) (Q4), `scale` (Q4) per lattice cell.
pub fn perlin2(seed: u32, x: i32, y: i32, scale: i32) -> i32 {
    let (xi, xf) = lattice(x, scale);
    let (yi, yf) = lattice(y, scale);
    let (u, v) = (fade(xf), fade(yf));
    let g = |dx: i32, dy: i32| grad2(hash(seed, xi + dx, yi + dy, 0), xf - dx * ONE, yf - dy * ONE);
    let a = lerp(g(0, 0), g(1, 0), u);
    let b = lerp(g(0, 1), g(1, 1), u);
    (lerp(a, b, v) * 2867) >> 12
}

/// Like `perlin2` in three dimensions, with a scale per axis.
pub fn perlin3(seed: u32, x: i32, y: i32, z: i32, sx: i32, sy: i32, sz: i32) -> i32 {
    let (xi, xf) = lattice(x, sx);
    let (yi, yf) = lattice(y, sy);
    let (zi, zf) = lattice(z, sz);
    let (u, v, w) = (fade(xf), fade(yf), fade(zf));
    let g = |dx: i32, dy: i32, dz: i32| grad3(hash(seed, xi + dx, yi + dy, zi + dz), xf - dx * ONE, yf - dy * ONE, zf - dz * ONE);
    let x00 = lerp(g(0, 0, 0), g(1, 0, 0), u);
    let x10 = lerp(g(0, 1, 0), g(1, 1, 0), u);
    let x01 = lerp(g(0, 0, 1), g(1, 0, 1), u);
    let x11 = lerp(g(0, 1, 1), g(1, 1, 1), u);
    lerp(lerp(x00, x10, v), lerp(x01, x11, v), w)
}

/// Octaves of `perlin2`, each twice as fine and half as strong, about -1..1.
pub fn fbm(seed: u32, x: i32, z: i32, scale: i32, octaves: u32) -> i32 {
    let (mut sum, mut norm) = (0i32, 0i32);
    for o in 0..octaves.min(12) {
        let amp = ONE >> o;
        sum += (perlin2(seed.wrapping_add(o * 7919), x, z, (scale >> o).max(1)) * amp) >> 12;
        norm += amp;
    }
    if norm == 0 { 0 } else { sum * ONE / norm }
}

/// 0 at `from`, 1 at `to` (Q12), linear in between; `from > to` gives a falling edge.
pub fn ramp(v: i32, from: i32, to: i32) -> i32 {
    if to == from {
        return if v >= to { ONE } else { 0 };
    }
    // Parameters are within +-2^18 (`q12` clamps), so this stays in 32 bits.
    ((v.wrapping_sub(from)).clamp(-(1 << 18), 1 << 18) * ONE / (to - from)).clamp(0, ONE)
}

/// To Q12 (and Q4 below), rounded, for parameters given as decimals; out of range (an open
/// range's infinity) saturates at +-2^18, far past any field.
pub fn q12(v: f64) -> i32 {
    (v * 4096.0)
        .round()
        .clamp(-(1 << 18) as f64, (1 << 18) as f64) as i32
}

pub fn q4(v: f64) -> i32 {
    (v * 16.0).round().clamp(i32::MIN as f64, i32::MAX as f64) as i32
}

/// Where `weft_abi::expr::SITE` looks: the square of the distance from (`x`, `z`) (Q4) to the
/// nearest point of the grid cells around, in units of that point's radius (Q12). A cell of
/// `spacing` (Q4) holds one point at a seeded spot with chance `chance` (Q12), and its radius is
/// `radius` (Q4) times 0.5 to 1.5. 8192 where none is within reach.
pub fn site(seed: u32, x: i32, z: i32, spacing: i32, chance: i32, radius: i32) -> i32 {
    let sp = spacing.clamp(16, 512 * 16);
    let (cx, cz) = (div_floor(x, sp).0, div_floor(z, sp).0);
    let (bx, bz) = (x >> 4, z >> 4);
    let mut nearest = 2 * ONE;
    for dz in -1..=1 {
        for dx in -1..=1 {
            let h = hash(seed, cx + dx, 0, cz + dz);
            let h2 = fmix(h);
            if (h & 4095) as i32 > chance {
                continue;
            }
            // In blocks from here on: squares of Q4 distances overflow 32 bits.
            let r = ((radius.clamp(16, 512 * 16) * (2048 + ((h >> 12) & 4095) as i32)) >> 12) >> 4;
            let r2 = (r * r).max(1);
            let px = ((cx + dx) * sp + (((h2 & 4095) as i32 * sp) >> 12)) >> 4;
            let pz = ((cz + dz) * sp + ((((h2 >> 12) & 4095) as i32 * sp) >> 12)) >> 4;
            let d2 = (bx - px) * (bx - px) + (bz - pz) * (bz - pz);
            if d2 >= r2 * 2 {
                continue;
            }
            nearest = nearest.min(((d2 as u32 * 4096) / r2 as u32) as i32);
        }
    }
    nearest
}

fn isqrt(n: u32) -> u32 {
    let mut bit = 1u32 << 30;
    let mut rest = n;
    let mut root = 0u32;
    while bit > rest {
        bit >>= 2;
    }
    while bit != 0 {
        let trial = root + bit;
        if rest >= trial {
            rest -= trial;
            root = (root >> 1) + bit;
        } else {
            root >>= 1;
        }
        bit >>= 2;
    }
    root
}

const SIN_Q: [i32; 257] = [
    0, 25, 50, 75, 101, 126, 151, 176, 201, 226, 251, 276, 301, 326, 351, 376, 401, 426, 451, 476, 501, 526, 551, 576, 601, 626, 651, 675,
    700, 725, 750, 774, 799, 824, 848, 873, 897, 922, 946, 971, 995, 1020, 1044, 1068, 1092, 1117, 1141, 1165, 1189, 1213, 1237, 1261,
    1285, 1309, 1332, 1356, 1380, 1404, 1427, 1451, 1474, 1498, 1521, 1544, 1567, 1591, 1614, 1637, 1660, 1683, 1706, 1729, 1751, 1774,
    1797, 1819, 1842, 1864, 1886, 1909, 1931, 1953, 1975, 1997, 2019, 2041, 2062, 2084, 2106, 2127, 2149, 2170, 2191, 2213, 2234, 2255,
    2276, 2296, 2317, 2338, 2359, 2379, 2399, 2420, 2440, 2460, 2480, 2500, 2520, 2540, 2559, 2579, 2598, 2618, 2637, 2656, 2675, 2694,
    2713, 2732, 2751, 2769, 2788, 2806, 2824, 2843, 2861, 2878, 2896, 2914, 2932, 2949, 2967, 2984, 3001, 3018, 3035, 3052, 3068, 3085,
    3102, 3118, 3134, 3150, 3166, 3182, 3198, 3214, 3229, 3244, 3260, 3275, 3290, 3305, 3320, 3334, 3349, 3363, 3378, 3392, 3406, 3420,
    3433, 3447, 3461, 3474, 3487, 3500, 3513, 3526, 3539, 3551, 3564, 3576, 3588, 3600, 3612, 3624, 3636, 3647, 3659, 3670, 3681, 3692,
    3703, 3713, 3724, 3734, 3745, 3755, 3765, 3775, 3784, 3794, 3803, 3812, 3822, 3831, 3839, 3848, 3857, 3865, 3873, 3881, 3889, 3897,
    3905, 3912, 3920, 3927, 3934, 3941, 3948, 3954, 3961, 3967, 3973, 3979, 3985, 3991, 3996, 4002, 4007, 4012, 4017, 4022, 4027, 4031,
    4036, 4040, 4044, 4048, 4052, 4055, 4059, 4062, 4065, 4068, 4071, 4074, 4076, 4079, 4081, 4083, 4085, 4087, 4088, 4090, 4091, 4092,
    4093, 4094, 4095, 4095, 4096, 4096, 4096,
];

const GAUSS_Q: [i32; 65] = [
    4050, 3772, 3513, 3272, 3046, 2836, 2641, 2458, 2288, 2130, 1982, 1844, 1716, 1597, 1485, 1381, 1284, 1194, 1110, 1031, 958, 890, 827,
    767, 712, 661, 613, 568, 526, 488, 451, 418, 386, 357, 330, 304, 280, 258, 238, 218, 200, 184, 168, 154, 140, 128, 116, 105, 95, 85,
    76, 68, 60, 53, 46, 40, 34, 29, 24, 19, 15, 11, 7, 3, 0,
];

const TAU_Q: i32 = 25736;
const QUARTER: i32 = 6434;
const GAUSS_END: i32 = 9216;

fn sin_quarter(r: i32) -> i32 {
    let pos = r * 256;
    let idx = pos / QUARTER;
    if idx >= 256 {
        return SIN_Q[256];
    }
    let frac = pos - idx * QUARTER;
    SIN_Q[idx as usize] + (SIN_Q[idx as usize + 1] - SIN_Q[idx as usize]) * frac / QUARTER
}

fn sin_cos(angle: i32) -> (i32, i32) {
    let mut a = angle % TAU_Q;
    if a < 0 {
        a += TAU_Q;
    }
    let quad = a / QUARTER;
    let r = a - quad * QUARTER;
    let s = sin_quarter(r);
    let c = sin_quarter(QUARTER - r);
    match quad {
        0 => (s, c),
        1 => (c, -s),
        2 => (-s, -c),
        _ => (-c, s),
    }
}

fn gauss_weight(d2: i32) -> i32 {
    if d2 <= 0 {
        return GAUSS_Q[0];
    }
    if d2 >= GAUSS_END {
        return 0;
    }
    let pos = d2 * 64;
    let idx = (pos / GAUSS_END) as usize;
    let frac = pos - idx as i32 * GAUSS_END;
    GAUSS_Q[idx] + (GAUSS_Q[idx + 1] - GAUSS_Q[idx]) * frac / GAUSS_END
}

fn unit(x: i32, z: i32) -> (i32, i32) {
    let (mut x, mut z) = (x, z);
    let big = x.abs().max(z.abs());
    if big == 0 {
        return (0, 0);
    }
    if big > 16384 {
        let s = big / 16384 + 1;
        x /= s;
        z /= s;
    }
    let len = isqrt((x * x + z * z) as u32) as i32;
    if len < 8 {
        return (0, 0);
    }
    ((x * ONE) / len, (z * ONE) / len)
}

const COL_RELIEF: i32 = 2401;
const PEAK_FACE: i32 = 3773;
const SUMMIT_ISOLATION: i32 = 139;
const FACE_RUN: i32 = 80;

fn range_shape(seed: u32, x: i32, z: i32, width: i32) -> i32 {
    let d = (fbm(seed, x, z, width, 2).abs() * 3).min(ONE);
    let d2 = d * d >> 12;
    let d3 = d2 * d >> 12;
    let crest = (ONE - 3 * d2 + 2 * d3).clamp(0, ONE);
    let along = fbm(seed.wrapping_add(1), x, z, (width * SUMMIT_ISOLATION / FACE_RUN).max(1), 2);
    let span = (along + ONE).clamp(0, ONE * 2) / 2;
    let col = ONE * COL_RELIEF / PEAK_FACE;
    let factor = col + (ONE - col) * span / ONE;
    (crest * factor) >> 12
}

fn ease_out(t: i32) -> i32 {
    let v = ONE - t.clamp(0, ONE);
    ONE - (v * v >> 12)
}

fn smooth_start(t: i32, s: i32) -> i32 {
    let t = t.max(0);
    if s <= 0 {
        return t.min(ONE);
    }
    if t >= s { (t - s / 2).min(ONE) } else { (t * t / s) >> 1 }
}

fn pow_inv_3_2(t: i32) -> i32 {
    let u = ONE - t.clamp(0, ONE);
    let root = isqrt(u as u32 * ONE as u32) as i32;
    ONE - (u * root >> 12)
}

fn stripes(jitter: u32, x: i32, z: i32, cell: i32, dx: i32, dz: i32) -> (i32, i32) {
    if dx == 0 && dz == 0 || cell < 16 {
        return (0, 0);
    }
    let (cx, fx) = div_floor(x, cell);
    let (cz, fz) = div_floor(z, cell);
    let px = fx * ONE / cell;
    let pz = fz * ONE / cell;
    let mut pc = 0i32;
    let mut ps = 0i32;
    let mut ws = 0i32;
    for j in -1..=2 {
        for i in -1..=2 {
            let h = hash(jitter, cx + i, 0, cz + j);
            let rx = (h & 4095) as i32 - 2048;
            let rz = ((h >> 12) & 4095) as i32 - 2048;
            let vx = px - i * ONE - rx;
            let vz = pz - j * ONE - rz;
            let d2 = (vx * vx >> 12) + (vz * vz >> 12);
            let w = gauss_weight(d2);
            if w == 0 {
                continue;
            }
            let across = (vx * -dz + vz * dx) >> 12;
            let (s, c) = sin_cos((across * 7 / 10) * TAU_Q / ONE + QUARTER);
            pc += c * w >> 12;
            ps += s * w >> 12;
            ws += w;
        }
    }
    if ws == 0 {
        return (0, 0);
    }
    let mut ic = (pc * ONE / ws).clamp(-8192, 8192);
    let mut isn = (ps * ONE / ws).clamp(-8192, 8192);
    let mag = isqrt((ic * ic + isn * isn) as u32) as i32;
    if mag >= 8 {
        let target = (mag * 2).min(ONE);
        ic = ic * target / mag;
        isn = isn * target / mag;
    }
    (ic, isn)
}

fn hillside(at: &impl Fn(i32, i32) -> i32, x: i32, z: i32, base: i32, step: i32) -> (i32, i32, i32) {
    let (px, nx) = (at(x + step, z), at(x - step, z));
    let (pz, nz) = (at(x, z + step), at(x, z - step));
    let sx = (px - nx) * ONE / (step * 2);
    let sz = (pz - nz) * ONE / (step * 2);
    let mut drop = 0i32;
    let (mut dx, mut dz) = (0i32, 0i32);
    for (d, ox, oz) in [(base - px, -step, 0), (base - nx, step, 0), (base - pz, 0, -step), (base - nz, 0, step)] {
        if d > drop {
            drop = d;
            dx = ox;
            dz = oz;
        }
    }
    let sided = (drop.max(0) * ONE / step).min(8 * ONE);
    let central = isqrt((sx.abs().min(8 * ONE) as u32).pow(2) + (sz.abs().min(8 * ONE) as u32).pow(2)) as i32;
    let (ux, uz) = if central >= sided / 2 { unit(sx, sz) } else { unit(dx, dz) };
    (ux, uz, central.max(sided))
}

fn eroded(seed: u32, x: i32, z: i32, height: i32, scale: i32, gain: i32, gully: i32) -> i32 {
    let height = height.clamp(0, 4096 * 16);
    let scale = scale.clamp(1, 1 << 16);
    let width = (scale * 200 / 45).clamp(64, (1 << 20) - 1);
    if height == 0 {
        return 0;
    }
    let at = |x: i32, z: i32| range_shape(seed, x, z, width) * height >> 12;
    let base = at(x, z);
    let (ux, uz, slope_len) = hillside(&at, x, z, base, 4 * 16);
    let (mut gx, mut gz) = (ux * 7 / 10, uz * 7 / 10);
    let mut fade = ((base - height / 2) * ONE / (height * 3 / 10).max(1)).clamp(-ONE, ONE);
    let mut mask = ease_out(smooth_start(slope_len, 2048));
    let gain = gain.clamp(0, ONE * 4);
    let gully = gully.clamp(0, ONE * 4);
    let mut cell = (scale * 7 / 10).max(4 * 16);
    let mut strength = (scale * gain) >> 12;
    let mut round_mul = 1i32;
    let mut delta = 0i32;
    let mut magnitude = 0i32;
    for _ in 0..5 {
        let (dirx, dirz) = unit(gx, gz);
        let (c, s) = stripes(seed, x, z, cell, dirx, dirz);
        let faded = (fade * (ONE - mask) + ((c * gully) >> 12) * mask) >> 12;
        delta += faded * strength >> 12;
        magnitude += strength;
        fade = faded;
        let sgn = if s > 0 {
            1
        } else if s < 0 {
            -1
        } else {
            0
        };
        gx += (dirz * sgn * 2830) >> 12;
        gz += (-dirx * sgn * 2830) >> 12;
        let rounding = (c + ONE / 2).clamp(0, ONE) * round_mul / 10;
        let new_mask = ease_out(smooth_start(s.abs() * 5 / 4, rounding * 5 / 4));
        mask = pow_inv_3_2(mask) * new_mask >> 12;
        cell /= 2;
        strength /= 2;
        round_mul *= 2;
        if cell < 2 * 16 {
            break;
        }
    }
    delta -= magnitude * 65 / 100;
    let shore = (8 * 16).min(base);
    (base + delta).max(shore).max(0)
}

pub fn erode(seed: u32, x: i32, z: i32, height: i32, scale: i32, strength: i32, gully: i32) -> i32 {
    type Key = (u32, i32, i32, i32, i32, i32, i32);
    thread_local! {
        static LATTICE: std::cell::RefCell<crate::cache::Samples<Key, i32, 2048>> =
            const { std::cell::RefCell::new(crate::cache::Samples::new()) };
    }
    let step = 4 * 16;
    let (cx, fx) = div_floor(x, step);
    let (cz, fz) = div_floor(z, step);
    LATTICE.with_borrow_mut(|cache| {
        let mut node = |x, z| {
            cache.get(hash(seed, x, height, z), (seed, x, z, height, scale, strength, gully), || {
                eroded(seed, x * step, z * step, height, scale, strength, gully)
            })
        };
        let mut row = |z| {
            let left = node(cx, z) * (step - fx);
            if fx == 0 { left } else { left + node(cx + 1, z) * fx }
        };
        let a = row(cz);
        if fz == 0 {
            return a / step;
        }
        (a * (step - fz) + row(cz + 1) * fz) / (step * step)
    })
}
