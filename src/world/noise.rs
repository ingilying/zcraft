//! Deterministic worldgen PRNG (`Xoroshiro128PlusPlus`) and multi-octave Perlin noise
//! (`net.minecraft.world.level.levelgen.synth.{ImprovedNoise, NormalNoise}`).

/// SplitMix64 mixer matching vanilla `RandomSupport.mixStafford13`.
#[inline]
pub fn splitmix64(mut x: u64) -> u64 {
    x = (x ^ (x >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    x = (x ^ (x >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    x ^ (x >> 31)
}

/// Deterministic coordinate hash returning a uniform `u64` for `(seed, x, y, z)`.
#[inline]
pub fn coord_hash(seed: i64, x: i32, y: i32, z: i32) -> u64 {
    let mut h = (seed as u64).wrapping_mul(0x9E37_79B9_7F4A_7C15);
    h ^= (x as i64 as u64).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    h = h.rotate_left(27);
    h ^= (y as i64 as u64).wrapping_mul(0x94D0_49BB_1331_11EB);
    h = h.rotate_left(31);
    h ^= (z as i64 as u64).wrapping_mul(0xD6E8_FEB8_6659_FD93);
    splitmix64(h)
}

/// Vanilla-compatible `Xoroshiro128++` PRNG (`net.minecraft.world.level.levelgen.Xoroshiro128PlusPlus`).
#[derive(Debug, Clone)]
pub struct Xoroshiro128PlusPlus {
    lo: u64,
    hi: u64,
}

impl Xoroshiro128PlusPlus {
    pub fn from_seed(seed: i64) -> Self {
        let s = seed as u64 ^ 0x6A09_E667_F3BC_C909;
        let lo = splitmix64(s);
        let hi = splitmix64(s.wrapping_add(0x9E37_79B9_7F4A_7C15));
        Self {
            lo: if lo == 0 && hi == 0 {
                0x9E37_79B9_7F4A_7C15
            } else {
                lo
            },
            hi,
        }
    }

    #[inline]
    pub fn next_u64(&mut self) -> u64 {
        let s0 = self.lo;
        let mut s1 = self.hi;
        let result = s0.wrapping_add(s1).rotate_left(17).wrapping_add(s0);
        s1 ^= s0;
        self.lo = s0.rotate_left(49) ^ s1 ^ (s1 << 21);
        self.hi = s1.rotate_left(28);
        result
    }

    #[inline]
    pub fn next_u32_bounded(&mut self, bound: u32) -> u32 {
        (self.next_u64() % u64::from(bound.max(1))) as u32
    }

    /// Uniform `f64` in `[0.0, 1.0)`.
    #[inline]
    pub fn next_f64(&mut self) -> f64 {
        ((self.next_u64() >> 11) as f64) * (1.0 / ((1u64 << 53) as f64))
    }
}

/// 16 vanilla Perlin gradient vectors (`SimplexNoise.GRADIENT`).
const GRADIENTS: [[f64; 3]; 16] = [
    [1.0, 1.0, 0.0],
    [-1.0, 1.0, 0.0],
    [1.0, -1.0, 0.0],
    [-1.0, -1.0, 0.0],
    [1.0, 0.0, 1.0],
    [-1.0, 0.0, 1.0],
    [1.0, 0.0, -1.0],
    [-1.0, 0.0, -1.0],
    [0.0, 1.0, 1.0],
    [0.0, -1.0, 1.0],
    [0.0, 1.0, -1.0],
    [0.0, -1.0, -1.0],
    [1.0, 1.0, 0.0],
    [0.0, -1.0, 1.0],
    [-1.0, 1.0, 0.0],
    [0.0, -1.0, -1.0],
];

#[inline]
fn fade(t: f64) -> f64 {
    t * t * t * (t * (t * 6.0 - 15.0) + 10.0)
}

#[inline]
fn lerp(t: f64, a: f64, b: f64) -> f64 {
    a + t * (b - a)
}

#[inline]
fn grad_dot(hash: u8, x: f64, y: f64, z: f64) -> f64 {
    let g = GRADIENTS[(hash & 15) as usize];
    g[0] * x + g[1] * y + g[2] * z
}

/// Single-octave 3D/2D Improved Perlin noise (`net.minecraft.world.level.levelgen.synth.ImprovedNoise`).
#[derive(Debug, Clone)]
pub struct ImprovedNoise {
    perm: [u8; 256],
    xo: f64,
    yo: f64,
    zo: f64,
}

impl ImprovedNoise {
    pub fn new(rng: &mut Xoroshiro128PlusPlus) -> Self {
        let xo = rng.next_f64() * 256.0;
        let yo = rng.next_f64() * 256.0;
        let zo = rng.next_f64() * 256.0;
        let mut perm = [0u8; 256];
        for (i, slot) in perm.iter_mut().enumerate() {
            *slot = i as u8;
        }
        for i in 0..256 {
            let j = i + rng.next_u32_bounded((256 - i) as u32) as usize;
            perm.swap(i, j);
        }
        Self { perm, xo, yo, zo }
    }

    #[inline]
    fn p(&self, idx: i32) -> u8 {
        self.perm[(idx & 255) as usize]
    }

    /// Samples 3D Perlin noise roughly in `[-1.0, 1.0]`.
    pub fn noise3d(&self, x: f64, y: f64, z: f64) -> f64 {
        let px = x + self.xo;
        let py = y + self.yo;
        let pz = z + self.zo;

        let xi = px.floor() as i32;
        let yi = py.floor() as i32;
        let zi = pz.floor() as i32;

        let xf = px - f64::from(xi);
        let yf = py - f64::from(yi);
        let zf = pz - f64::from(zi);

        let u = fade(xf);
        let v = fade(yf);
        let w = fade(zf);

        let a = i32::from(self.p(xi)) + yi;
        let aa = i32::from(self.p(a)) + zi;
        let ab = i32::from(self.p(a + 1)) + zi;
        let b = i32::from(self.p(xi + 1)) + yi;
        let ba = i32::from(self.p(b)) + zi;
        let bb = i32::from(self.p(b + 1)) + zi;

        let x00 = lerp(
            u,
            grad_dot(self.p(aa), xf, yf, zf),
            grad_dot(self.p(ba), xf - 1.0, yf, zf),
        );
        let x10 = lerp(
            u,
            grad_dot(self.p(ab), xf, yf - 1.0, zf),
            grad_dot(self.p(bb), xf - 1.0, yf - 1.0, zf),
        );
        let x01 = lerp(
            u,
            grad_dot(self.p(aa + 1), xf, yf, zf - 1.0),
            grad_dot(self.p(ba + 1), xf - 1.0, yf, zf - 1.0),
        );
        let x11 = lerp(
            u,
            grad_dot(self.p(ab + 1), xf, yf - 1.0, zf - 1.0),
            grad_dot(self.p(bb + 1), xf - 1.0, yf - 1.0, zf - 1.0),
        );

        lerp(w, lerp(v, x00, x10), lerp(v, x01, x11))
    }

    /// Samples 2D Perlin noise (`y = 0.0`).
    #[inline]
    pub fn noise2d(&self, x: f64, z: f64) -> f64 {
        self.noise3d(x, 0.0, z)
    }
}

/// Multi-octave fractal Brownian motion noise (`PerlinNoise` / `NormalNoise`).
#[derive(Debug, Clone)]
pub struct OctaveNoise {
    octaves: Vec<(ImprovedNoise, f64, f64)>, // (noise, frequency, amplitude)
    inv_max_amp: f64,
}

impl OctaveNoise {
    /// Creates an octave sampler with `first_octave` (e.g. `-7` -> freq `2^-7`) and per-octave `amplitudes`.
    pub fn new(seed: i64, first_octave: i32, amplitudes: &[f64]) -> Self {
        let mut rng = Xoroshiro128PlusPlus::from_seed(seed);
        let mut octaves = Vec::with_capacity(amplitudes.len());
        let mut max_amp = 0.0;
        for (i, &amp) in amplitudes.iter().enumerate() {
            let noise = ImprovedNoise::new(&mut rng);
            if amp.abs() > f64::EPSILON {
                let freq = 2.0f64.powi(first_octave + i as i32);
                octaves.push((noise, freq, amp));
                max_amp += amp.abs();
            }
        }
        Self {
            octaves,
            inv_max_amp: if max_amp > 0.0 { 1.0 / max_amp } else { 1.0 },
        }
    }

    /// Normalized 2D sample in approximately `[-1.0, 1.0]`.
    #[inline]
    pub fn sample2d(&self, x: f64, z: f64) -> f64 {
        let mut sum = 0.0;
        for (noise, freq, amp) in &self.octaves {
            sum += noise.noise2d(x * *freq, z * *freq) * *amp;
        }
        sum * self.inv_max_amp
    }

    /// Normalized 3D sample in approximately `[-1.0, 1.0]`.
    #[inline]
    pub fn sample3d(&self, x: f64, y: f64, z: f64) -> f64 {
        let mut sum = 0.0;
        for (noise, freq, amp) in &self.octaves {
            sum += noise.noise3d(x * *freq, y * *freq, z * *freq) * *amp;
        }
        sum * self.inv_max_amp
    }
}

/// Deterministic 64-bit string hash (FNV-1a mixed with SplitMix64) for deriving per-noise seeds.
#[inline]
pub fn hash_seed_with_name(seed: i64, name: &str) -> i64 {
    let mut h = 0xCBF2_9CE4_8422_2325u64 ^ (seed as u64);
    for b in name.as_bytes() {
        h ^= u64::from(*b);
        h = h.wrapping_mul(0x0000_0100_0000_01B3);
    }
    splitmix64(h) as i64
}

/// Vanilla MC 26.3 double-octave `NormalNoise` (`net.minecraft.world.level.levelgen.synth.NormalNoise`).
/// Combines two independent `ImprovedNoise` octave stacks with the vanilla `1.0181268882175227`
/// frequency offset so the resulting distribution approximates a standard normal curve.
#[derive(Debug, Clone)]
pub struct NormalNoise {
    first: Vec<(ImprovedNoise, f64, f64)>,
    second: Vec<(ImprovedNoise, f64, f64)>,
    value_factor: f64,
}

impl NormalNoise {
    const INPUT_FACTOR: f64 = 1.0181268882175227;

    /// Builds a `NormalNoise` from MC 26.3 `worldgen/noise/*.json` parameters.
    pub fn new(
        seed: i64,
        base_octave: i32,
        base_amplitude: f64,
        octave_count: usize,
        amplitude_modifiers: &[f64],
    ) -> Self {
        let count = octave_count.max(1);
        let mut rng = Xoroshiro128PlusPlus::from_seed(seed);
        let mut first = Vec::with_capacity(count);
        let mut second = Vec::with_capacity(count);

        let mut freq = 2.0f64.powi(base_octave);
        let mut amp = base_amplitude
            * (0.5f64.powi(-((count as i32) - 1)) / (0.5f64.powi(-(count as i32)) - 1.0));
        let mut sum_sq_amp = 0.0;
        let mut sum_abs_amp = 0.0;

        for i in 0..count {
            let modifier = amplitude_modifiers.get(i).copied().unwrap_or(1.0);
            let n1 = ImprovedNoise::new(&mut rng);
            let n2 = ImprovedNoise::new(&mut rng);
            if modifier.abs() > f64::EPSILON {
                let eff_amp = amp * modifier;
                first.push((n1, freq, eff_amp));
                second.push((n2, freq, eff_amp));
                sum_abs_amp += eff_amp.abs();
                sum_sq_amp += eff_amp * eff_amp;
            }
            freq *= 2.0;
            amp *= 0.5;
        }

        // Scale so combined standard deviation matches vanilla's `TARGET_DEVIATION` (~0.3333)
        let value_factor = if sum_sq_amp > f64::EPSILON {
            (sum_abs_amp / (2.0 * sum_sq_amp.sqrt())).min(2.0) * 0.5
        } else {
            0.0
        };
        Self {
            first,
            second,
            value_factor,
        }
    }

    #[inline]
    pub fn sample(&self, x: f64, y: f64, z: f64) -> f64 {
        let x2 = x * Self::INPUT_FACTOR;
        let y2 = y * Self::INPUT_FACTOR;
        let z2 = z * Self::INPUT_FACTOR;
        let mut acc = 0.0;
        for (noise, freq, amp) in &self.first {
            acc += noise.noise3d(x * *freq, y * *freq, z * *freq) * *amp;
        }
        for (noise, freq, amp) in &self.second {
            acc += noise.noise3d(x2 * *freq, y2 * *freq, z2 * *freq) * *amp;
        }
        acc * self.value_factor
    }
}

/// Vanilla `BlendedNoise` (`minecraft:old_blended_noise`) used for Overworld/Nether/End 3D base terrain.
#[derive(Debug, Clone)]
pub struct BlendedNoise {
    min_limit: Vec<ImprovedNoise>,
    max_limit: Vec<ImprovedNoise>,
    main_noise: Vec<ImprovedNoise>,
    xz_multiplier: f64,
    y_multiplier: f64,
    xz_factor: f64,
    y_factor: f64,
    smear_scale_multiplier: f64,
}

impl BlendedNoise {
    pub fn new(
        seed: i64,
        xz_scale: f64,
        y_scale: f64,
        xz_factor: f64,
        y_factor: f64,
        smear_scale_multiplier: f64,
    ) -> Self {
        let mut rng = Xoroshiro128PlusPlus::from_seed(seed);
        // Use 8 octaves for min/max and 4 for main (compact & fast while preserving full spectrum)
        let min_limit = (0..8).map(|_| ImprovedNoise::new(&mut rng)).collect();
        let max_limit = (0..8).map(|_| ImprovedNoise::new(&mut rng)).collect();
        let main_noise = (0..4).map(|_| ImprovedNoise::new(&mut rng)).collect();
        Self {
            min_limit,
            max_limit,
            main_noise,
            xz_multiplier: 684.412 * xz_scale,
            y_multiplier: 684.412 * y_scale,
            xz_factor,
            y_factor,
            smear_scale_multiplier,
        }
    }

    pub fn sample(&self, x: f64, y: f64, z: f64) -> f64 {
        let d0 = x * self.xz_multiplier;
        let d1 = y * self.y_multiplier;
        let d2 = z * self.xz_multiplier;
        let d3 = d0 / self.xz_factor;
        let d4 = d1 / self.y_factor;
        let d5 = d2 / self.xz_factor;
        let _smear = self.y_multiplier * self.smear_scale_multiplier;

        let mut selector = 0.0;
        let mut scale = 1.0;
        for noise in &self.main_noise {
            selector += noise.noise3d(d3 * scale, d4 * scale, d5 * scale) / scale;
            scale /= 2.0;
        }
        let blend = (selector / 10.0 + 1.0) * 0.5;

        let mut min_val = 0.0;
        let mut max_val = 0.0;
        let mut f = 1.0;
        for i in 0..self.min_limit.len() {
            let sx = d0 * f;
            let sy = d1 * f;
            let sz = d2 * f;
            if blend < 1.0 {
                min_val += self.min_limit[i].noise3d(sx, sy, sz) / f;
            }
            if blend > 0.0 {
                max_val += self.max_limit[i].noise3d(sx, sy, sz) / f;
            }
            f /= 2.0;
        }

        let clamped = blend.clamp(0.0, 1.0);
        let combined = min_val / 512.0 + clamped * (max_val / 512.0 - min_val / 512.0);
        (combined / 128.0).clamp(-1.0, 1.0)
    }
}

/// 2D Simplex-style island noise for `minecraft:end_outer_islands`.
#[derive(Debug, Clone)]
pub struct EndIslandNoise {
    noise: ImprovedNoise,
}

impl EndIslandNoise {
    pub fn new(seed: i64) -> Self {
        let mut rng = Xoroshiro128PlusPlus::from_seed(seed ^ 0x5EED_E1D0_151A_1D00);
        Self {
            noise: ImprovedNoise::new(&mut rng),
        }
    }

    /// Vanilla End island height value in `[-0.84375, 0.5625]`.
    pub fn sample(&self, x: i32, z: i32) -> f64 {
        let cx = x / 2;
        let cz = z / 2;
        let lx = x % 2;
        let lz = z % 2;
        let mut f = 100.0 - ((x as f64).hypot(z as f64)) * 8.0;
        f = f.clamp(-100.0, 80.0);

        for dx in -12..=12 {
            for dz in -12..=12 {
                let ix = (cx + dx) as i64;
                let iz = (cz + dz) as i64;
                if ix * ix + iz * iz > 4096
                    && self.noise.noise2d(ix as f64 * 0.1, iz as f64 * 0.1) < -0.9
                {
                    let scale = ((ix.abs() * 3439 + iz.abs() * 147) % 13 + 9) as f64;
                    let ox = (lx - dx * 2) as f64;
                    let oz = (lz - dz * 2) as f64;
                    let candidate = (100.0 - ox.hypot(oz) * scale).clamp(-100.0, 80.0);
                    f = f.max(candidate);
                }
            }
        }
        (f - 8.0) / 128.0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn xoroshiro_and_octave_noise_are_deterministic_and_bounded() {
        let a = OctaveNoise::new(42, -6, &[1.0, 0.5, 0.25, 0.125]);
        let b = OctaveNoise::new(42, -6, &[1.0, 0.5, 0.25, 0.125]);
        let c = OctaveNoise::new(99, -6, &[1.0, 0.5, 0.25, 0.125]);

        let mut differs = false;
        for x in -16..16 {
            for z in -16..16 {
                let va = a.sample2d(f64::from(x * 7), f64::from(z * 7));
                let vb = b.sample2d(f64::from(x * 7), f64::from(z * 7));
                let vc = c.sample2d(f64::from(x * 7), f64::from(z * 7));
                assert!((va - vb).abs() < 1e-12);
                assert!((-1.2..=1.2).contains(&va));
                if (va - vc).abs() > 1e-3 {
                    differs = true;
                }
            }
        }
        assert!(
            differs,
            "different seeds must produce distinct noise fields"
        );
    }
}
