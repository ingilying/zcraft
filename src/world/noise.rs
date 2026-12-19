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
