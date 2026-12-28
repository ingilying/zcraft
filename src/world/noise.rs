#![allow(clippy::too_many_arguments)]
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

/// Exact RFC 1321 MD5 128-bit digest matching Guava `Hashing.md5()` in Paper `RandomSupport.seedFromHashOf`.
pub fn md5_128(input: &[u8]) -> [u8; 16] {
    const S: [u32; 64] = [
        7, 12, 17, 22, 7, 12, 17, 22, 7, 12, 17, 22, 7, 12, 17, 22, 5, 9, 14, 20, 5, 9, 14, 20, 5,
        9, 14, 20, 5, 9, 14, 20, 4, 11, 16, 23, 4, 11, 16, 23, 4, 11, 16, 23, 4, 11, 16, 23, 6, 10,
        15, 21, 6, 10, 15, 21, 6, 10, 15, 21, 6, 10, 15, 21,
    ];
    const K: [u32; 64] = [
        0xd76aa478, 0xe8c7b756, 0x242070db, 0xc1bdceee, 0xf57c0faf, 0x4787c62a, 0xa8304613,
        0xfd469501, 0x698098d8, 0x8b44f7af, 0xffff5bb1, 0x895cd7be, 0x6b901122, 0xfd987193,
        0xa679438e, 0x49b40821, 0xf61e2562, 0xc040b340, 0x265e5a51, 0xe9b6c7aa, 0xd62f105d,
        0x02441453, 0xd8a1e681, 0xe7d3fbc8, 0x21e1cde6, 0xc33707d6, 0xf4d50d87, 0x455a14ed,
        0xa9e3e905, 0xfcefa3f8, 0x676f02d9, 0x8d2a4c8a, 0xfffa3942, 0x8771f681, 0x6d9d6122,
        0xfde5380c, 0xa4beea44, 0x4bdecfa9, 0xf6bb4b60, 0xbebfbc70, 0x289b7ec6, 0xeaa127fa,
        0xd4ef3085, 0x04881d05, 0xd9d4d039, 0xe6db99e5, 0x1fa27cf8, 0xc4ac5665, 0xf4292244,
        0x432aff97, 0xab9423a7, 0xfc93a039, 0x655b59c3, 0x8f0ccc92, 0xffeff47d, 0x85845dd1,
        0x6fa87e4f, 0xfe2ce6e0, 0xa3014314, 0x4e0811a1, 0xf7537e82, 0xbd3af235, 0x2ad7d2bb,
        0xeb86d391,
    ];

    let mut msg = input.to_vec();
    let bit_len = (input.len() as u64).wrapping_mul(8);
    msg.push(0x80);
    while msg.len() % 64 != 56 {
        msg.push(0);
    }
    msg.extend_from_slice(&bit_len.to_le_bytes());

    let mut a0: u32 = 0x6745_2301;
    let mut b0: u32 = 0xefcd_ab89;
    let mut c0: u32 = 0x98ba_dcfe;
    let mut d0: u32 = 0x1032_5476;

    for chunk in msg.as_chunks::<64>().0 {
        let mut m = [0u32; 16];
        for i in 0..16 {
            m[i] = u32::from_le_bytes(chunk[i * 4..i * 4 + 4].try_into().unwrap());
        }
        let (mut a, mut b, mut c, mut d) = (a0, b0, c0, d0);
        for i in 0..64 {
            let (f, g) = match i {
                0..=15 => ((b & c) | ((!b) & d), i),
                16..=31 => ((d & b) | ((!d) & c), (5 * i + 1) % 16),
                32..=47 => (b ^ c ^ d, (3 * i + 5) % 16),
                _ => (c ^ (b | (!d)), (7 * i) % 16),
            };
            let temp = d;
            d = c;
            c = b;
            b = b.wrapping_add(
                a.wrapping_add(f)
                    .wrapping_add(K[i])
                    .wrapping_add(m[g])
                    .rotate_left(S[i]),
            );
            a = temp;
        }
        a0 = a0.wrapping_add(a);
        b0 = b0.wrapping_add(b);
        c0 = c0.wrapping_add(c);
        d0 = d0.wrapping_add(d);
    }

    let mut out = [0u8; 16];
    out[0..4].copy_from_slice(&a0.to_le_bytes());
    out[4..8].copy_from_slice(&b0.to_le_bytes());
    out[8..12].copy_from_slice(&c0.to_le_bytes());
    out[12..16].copy_from_slice(&d0.to_le_bytes());
    out
}

/// Exact RFC 6234 SHA-256 of 8-byte little-endian `seed`, returning the first 8 bytes little-endian,
/// matching Guava `Hashing.sha256().hashLong(seed).asLong()` in Paper `BiomeManager.obfuscateSeed`.
pub fn obfuscate_seed_sha256(seed: i64) -> i64 {
    const K: [u32; 64] = [
        0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4,
        0xab1c5ed5, 0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe,
        0x9bdc06a7, 0xc19bf174, 0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f,
        0x4a7484aa, 0x5cb0a9dc, 0x76f988da, 0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7,
        0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967, 0x27b70a85, 0x2e1b2138, 0x4d2c6dfc,
        0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85, 0xa2bfe8a1, 0xa81a664b,
        0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070, 0x19a4c116,
        0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
        0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7,
        0xc67178f2,
    ];
    let mut block = [0u8; 64];
    block[0..8].copy_from_slice(&seed.to_le_bytes());
    block[8] = 0x80;
    block[63] = 64; // 8 bytes = 64 bits

    let mut w = [0u32; 64];
    for i in 0..16 {
        w[i] = u32::from_be_bytes(block[i * 4..i * 4 + 4].try_into().unwrap());
    }
    for i in 16..64 {
        let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
        let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
        w[i] = w[i - 16]
            .wrapping_add(s0)
            .wrapping_add(w[i - 7])
            .wrapping_add(s1);
    }

    let mut h: [u32; 8] = [
        0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c, 0x1f83d9ab,
        0x5be0cd19,
    ];
    let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut hh] = h;
    for i in 0..64 {
        let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
        let ch = (e & f) ^ ((!e) & g);
        let t1 = hh
            .wrapping_add(s1)
            .wrapping_add(ch)
            .wrapping_add(K[i])
            .wrapping_add(w[i]);
        let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
        let maj = (a & b) ^ (a & c) ^ (b & c);
        let t2 = s0.wrapping_add(maj);
        hh = g;
        g = f;
        f = e;
        e = d.wrapping_add(t1);
        d = c;
        c = b;
        b = a;
        a = t1.wrapping_add(t2);
    }
    h[0] = h[0].wrapping_add(a);
    h[1] = h[1].wrapping_add(b);
    let mut out = [0u8; 8];
    out[0..4].copy_from_slice(&h[0].to_be_bytes());
    out[4..8].copy_from_slice(&h[1].to_be_bytes());
    i64::from_le_bytes(out)
}

/// Exact Paper 26.3 `BiomeManager.getBiome(x, y, z)` Voronoi quart coordinate selector.
#[inline]
pub fn biome_manager_quart(zoom_seed: i64, x: i32, y: i32, z: i32) -> (i32, i32, i32) {
    #[inline]
    fn lcg_next(seed: i64, salt: i64) -> i64 {
        seed.wrapping_mul(
            seed.wrapping_mul(6_364_136_223_846_793_005)
                .wrapping_add(1_442_695_040_888_963_407),
        )
        .wrapping_add(salt)
    }
    #[inline]
    fn fiddle(rval: i64) -> f64 {
        ((((rval >> 24) & 1023) - 512) as f64) * (0.9 / 1024.0)
    }

    let abs_x = x - 2;
    let abs_y = y - 2;
    let abs_z = z - 2;
    let parent_x = abs_x >> 2;
    let parent_y = abs_y >> 2;
    let parent_z = abs_z >> 2;
    let fract_x = f64::from(abs_x & 3) / 4.0;
    let fract_y = f64::from(abs_y & 3) / 4.0;
    let fract_z = f64::from(abs_z & 3) / 4.0;

    let mut min_i = 0;
    let mut min_dist = f64::INFINITY;
    for i in 0..8 {
        let xe = (i & 4) == 0;
        let ye = (i & 2) == 0;
        let ze = (i & 1) == 0;
        let cx = if xe { parent_x } else { parent_x + 1 };
        let cy = if ye { parent_y } else { parent_y + 1 };
        let cz = if ze { parent_z } else { parent_z + 1 };
        let dx = if xe { fract_x } else { fract_x - 1.0 };
        let dy = if ye { fract_y } else { fract_y - 1.0 };
        let dz = if ze { fract_z } else { fract_z - 1.0 };

        let mut r = lcg_next(zoom_seed, i64::from(cx));
        r = lcg_next(r, i64::from(cy));
        r = lcg_next(r, i64::from(cz));
        r = lcg_next(r, i64::from(cx));
        r = lcg_next(r, i64::from(cy));
        r = lcg_next(r, i64::from(cz));
        let fx = fiddle(r);
        r = lcg_next(r, zoom_seed);
        let fy = fiddle(r);
        r = lcg_next(r, zoom_seed);
        let fz = fiddle(r);
        let d = (dz + fz) * (dz + fz) + (dy + fy) * (dy + fy) + (dx + fx) * (dx + fx);
        if min_dist > d {
            min_dist = d;
            min_i = i;
        }
    }

    let bx = if (min_i & 4) == 0 {
        parent_x
    } else {
        parent_x + 1
    };
    let by = if (min_i & 2) == 0 {
        parent_y
    } else {
        parent_y + 1
    };
    let bz = if (min_i & 1) == 0 {
        parent_z
    } else {
        parent_z + 1
    };
    (bx, by, bz)
}

/// Column-scoped `BiomeManager.getBiome` Voronoi quart evaluator for fixed `(zoom_seed, x, z)`,
/// caching the 8 corner LCG jitter terms across consecutive `y` sharing `parent_y = (y - 2) >> 2`.
pub struct BiomeZoomColumn {
    zoom_seed: i64,
    parent_x: i32,
    parent_z: i32,
    dx_e: [f64; 2],
    dz_e: [f64; 2],
    cached_py: i32,
    /// `(dz_plus_fz_sq, fy, dx_plus_fx_sq)` for each of the 8 corners `i = 0..8`.
    corners: [(f64, f64, f64); 8],
}

impl BiomeZoomColumn {
    #[inline]
    pub fn new(zoom_seed: i64, x: i32, z: i32) -> Self {
        let abs_x = x - 2;
        let abs_z = z - 2;
        let parent_x = abs_x >> 2;
        let parent_z = abs_z >> 2;
        let fract_x = f64::from(abs_x & 3) / 4.0;
        let fract_z = f64::from(abs_z & 3) / 4.0;
        Self {
            zoom_seed,
            parent_x,
            parent_z,
            dx_e: [fract_x, fract_x - 1.0],
            dz_e: [fract_z, fract_z - 1.0],
            cached_py: i32::MIN,
            corners: [(0.0, 0.0, 0.0); 8],
        }
    }

    /// Exact bit-for-bit equivalent of `biome_manager_quart(zoom_seed, x, y, z)`.
    #[inline]
    pub fn quart_at_y(&mut self, y: i32) -> (i32, i32, i32) {
        #[inline]
        fn lcg_next(seed: i64, salt: i64) -> i64 {
            seed.wrapping_mul(
                seed.wrapping_mul(6_364_136_223_846_793_005)
                    .wrapping_add(1_442_695_040_888_963_407),
            )
            .wrapping_add(salt)
        }
        #[inline]
        fn fiddle(rval: i64) -> f64 {
            ((((rval >> 24) & 1023) - 512) as f64) * (0.9 / 1024.0)
        }

        let abs_y = y - 2;
        let parent_y = abs_y >> 2;
        let fract_y = f64::from(abs_y & 3) / 4.0;

        if self.cached_py != parent_y {
            self.cached_py = parent_y;
            for i in 0..8usize {
                let x_hi = usize::from((i & 4) != 0);
                let y_hi = i32::from((i & 2) != 0);
                let z_hi = usize::from((i & 1) != 0);
                let cx = i64::from(self.parent_x + x_hi as i32);
                let cy = i64::from(parent_y + y_hi);
                let cz = i64::from(self.parent_z + z_hi as i32);

                let mut r = lcg_next(self.zoom_seed, cx);
                r = lcg_next(r, cy);
                r = lcg_next(r, cz);
                r = lcg_next(r, cx);
                r = lcg_next(r, cy);
                r = lcg_next(r, cz);
                let fx = fiddle(r);
                r = lcg_next(r, self.zoom_seed);
                let fy = fiddle(r);
                r = lcg_next(r, self.zoom_seed);
                let fz = fiddle(r);
                let dz_fz = self.dz_e[z_hi] + fz;
                let dx_fx = self.dx_e[x_hi] + fx;
                self.corners[i] = (dz_fz * dz_fz, fy, dx_fx * dx_fx);
            }
        }

        let dy0 = fract_y;
        let dy1 = fract_y - 1.0;
        let mut min_i = 0usize;
        let mut min_dist = f64::INFINITY;
        for (i, &(dz_sq, fy, dx_sq)) in self.corners.iter().enumerate() {
            let dy = if (i & 2) == 0 { dy0 } else { dy1 };
            let dy_fy = dy + fy;
            // Preserve exact left-to-right IEEE-754 addition order: `(dz_sq + dy_sq) + dx_sq`.
            let d = (dz_sq + dy_fy * dy_fy) + dx_sq;
            if min_dist > d {
                min_dist = d;
                min_i = i;
            }
        }

        (
            if (min_i & 4) == 0 {
                self.parent_x
            } else {
                self.parent_x + 1
            },
            if (min_i & 2) == 0 {
                parent_y
            } else {
                parent_y + 1
            },
            if (min_i & 1) == 0 {
                self.parent_z
            } else {
                self.parent_z + 1
            },
        )
    }
}

/// Exact Paper `Mth.getSeed(int x, int y, int z)`.
#[inline]
pub fn mth_get_seed(x: i32, y: i32, z: i32) -> i64 {
    let mut seed = i64::from(x.wrapping_mul(3_129_871))
        ^ (i64::from(z).wrapping_mul(116_129_781))
        ^ i64::from(y);
    seed = seed
        .wrapping_mul(seed)
        .wrapping_mul(42_317_861)
        .wrapping_add(seed.wrapping_mul(11));
    seed >> 16
}

/// Java `String.hashCode()` for ASCII/UTF-16 strings (used by `LegacyPositionalRandomFactory.fromHashOf`).
#[inline]
pub fn java_string_hash_code(s: &str) -> i32 {
    let mut h: i32 = 0;
    for unit in s.encode_utf16() {
        h = h.wrapping_mul(31).wrapping_add(i32::from(unit));
    }
    h
}

/// Vanilla-compatible `LegacyRandomSource` (48-bit Java LCG matching `net.minecraft.world.level.levelgen.LegacyRandomSource`).
#[derive(Debug, Clone)]
pub struct LegacyRandomSource {
    seed: u64,
}

impl LegacyRandomSource {
    const MODULUS_MASK: u64 = (1u64 << 48) - 1;
    const MULTIPLIER: u64 = 25_214_903_917;
    const INCREMENT: u64 = 11;

    pub fn new(seed: i64) -> Self {
        Self {
            seed: ((seed as u64) ^ Self::MULTIPLIER) & Self::MODULUS_MASK,
        }
    }

    #[inline]
    pub fn next(&mut self, bits: u32) -> i32 {
        self.seed = (self
            .seed
            .wrapping_mul(Self::MULTIPLIER)
            .wrapping_add(Self::INCREMENT))
            & Self::MODULUS_MASK;
        (self.seed >> (48 - bits)) as i32
    }

    #[inline]
    pub fn next_i64(&mut self) -> i64 {
        let upper = i64::from(self.next(32));
        let lower = i64::from(self.next(32));
        (upper << 32).wrapping_add(lower)
    }

    #[inline]
    pub fn next_u32_bounded(&mut self, bound: u32) -> u32 {
        let b = bound.max(1) as i32;
        if (b & (b - 1)) == 0 {
            return ((i64::from(b) * i64::from(self.next(31))) >> 31) as u32;
        }
        loop {
            let sample = self.next(31);
            let modulo = sample % b;
            if sample.wrapping_sub(modulo).wrapping_add(b - 1) >= 0 {
                return modulo as u32;
            }
        }
    }

    #[inline]
    pub fn next_f32(&mut self) -> f32 {
        (self.next(24) as f32) * 5.9604645e-8_f32
    }

    #[inline]
    pub fn next_f64(&mut self) -> f64 {
        let upper = i64::from(self.next(26));
        let lower = i64::from(self.next(27));
        let combined = (upper << 27) + lower;
        // nextDouble uses all 53 bits in the server bytecode.
        combined as f64 * 2.0_f64.powi(-53)
    }

    #[inline]
    pub fn consume_count(&mut self, rounds: usize) {
        for _ in 0..rounds {
            self.next(32);
        }
    }

    pub fn fork_positional(&mut self) -> LegacyPositionalRandomFactory {
        LegacyPositionalRandomFactory {
            seed: self.next_i64(),
        }
    }
}

/// Vanilla-compatible `LegacyRandomSource.LegacyPositionalRandomFactory`.
#[derive(Debug, Clone, Copy)]
pub struct LegacyPositionalRandomFactory {
    seed: i64,
}

impl LegacyPositionalRandomFactory {
    pub fn from_hash_of(&self, name: &str) -> LegacyRandomSource {
        LegacyRandomSource::new(i64::from(java_string_hash_code(name)) ^ self.seed)
    }

    #[inline]
    pub fn at(&self, x: i32, y: i32, z: i32) -> LegacyRandomSource {
        LegacyRandomSource::new(mth_get_seed(x, y, z) ^ self.seed)
    }
}

/// Unified vanilla worldgen PRNG (`XoroshiroRandomSource` for Overworld, `LegacyRandomSource` for Nether/End).
#[derive(Debug, Clone)]
pub enum VanillaRandom {
    Xoroshiro(Xoroshiro128PlusPlus),
    Legacy(LegacyRandomSource),
}

impl VanillaRandom {
    #[inline]
    pub fn next_u32_bounded(&mut self, bound: u32) -> u32 {
        match self {
            Self::Xoroshiro(r) => r.next_u32_bounded(bound),
            Self::Legacy(r) => r.next_u32_bounded(bound),
        }
    }

    #[inline]
    pub fn next_f32(&mut self) -> f32 {
        match self {
            Self::Xoroshiro(r) => r.next_f32(),
            Self::Legacy(r) => r.next_f32(),
        }
    }

    #[inline]
    pub fn next_f64(&mut self) -> f64 {
        match self {
            Self::Xoroshiro(r) => r.next_f64(),
            Self::Legacy(r) => r.next_f64(),
        }
    }

    #[inline]
    pub fn consume_count(&mut self, rounds: usize) {
        match self {
            Self::Xoroshiro(r) => {
                for _ in 0..rounds {
                    r.next_u64();
                }
            }
            Self::Legacy(r) => r.consume_count(rounds),
        }
    }

    pub fn fork_positional(&mut self) -> VanillaPositionalRandom {
        match self {
            Self::Xoroshiro(r) => VanillaPositionalRandom::Xoroshiro(r.fork_positional()),
            Self::Legacy(r) => VanillaPositionalRandom::Legacy(r.fork_positional()),
        }
    }
}

/// Exact Paper 26.3 `WorldgenRandom` (`net.minecraft.world.level.levelgen.WorldgenRandom`).
/// Extends `BitRandomSource` delegating `next(bits)` to either `LegacyRandomSource` or `Xoroshiro128PlusPlus`.
#[derive(Debug, Clone)]
pub struct WorldgenRandom {
    inner: VanillaRandom,
    /// `MarsagliaPolarGaussian` cache (mirrors `WorldgenRandom extends LegacyRandomSource`):
    /// not reset by `setSeed` in vanilla, only at construction of the inner legacy source.
    next_next_gaussian: f64,
    have_next_gaussian: bool,
}

impl WorldgenRandom {
    pub fn new_legacy(seed: i64) -> Self {
        Self {
            inner: VanillaRandom::Legacy(LegacyRandomSource::new(seed)),
            next_next_gaussian: 0.0,
            have_next_gaussian: false,
        }
    }

    pub fn new_xoroshiro(seed: i64) -> Self {
        Self {
            inner: VanillaRandom::Xoroshiro(Xoroshiro128PlusPlus::from_seed(seed)),
            next_next_gaussian: 0.0,
            have_next_gaussian: false,
        }
    }

    /// Exact `MarsagliaPolarGaussian.nextGaussian()` as inherited by `WorldgenRandom`.
    pub fn next_gaussian(&mut self) -> f64 {
        if self.have_next_gaussian {
            self.have_next_gaussian = false;
            return self.next_next_gaussian;
        }
        loop {
            let x = 2.0 * self.next_f64() - 1.0;
            let y = 2.0 * self.next_f64() - 1.0;
            let radius_sq = x * x + y * y;
            if radius_sq < 1.0 && radius_sq != 0.0 {
                let multiplier = (-2.0 * radius_sq.ln() / radius_sq).sqrt();
                self.next_next_gaussian = y * multiplier;
                self.have_next_gaussian = true;
                return x * multiplier;
            }
        }
    }

    pub fn set_seed(&mut self, seed: i64) {
        match &mut self.inner {
            VanillaRandom::Legacy(r) => *r = LegacyRandomSource::new(seed),
            VanillaRandom::Xoroshiro(r) => *r = Xoroshiro128PlusPlus::from_seed(seed),
        }
    }

    thread_local! {
        /// Debug: when `ZCRAFT_TREE_TRACE` is set, counts RNG draws (read by the tree feature).
        pub(crate) static RNG_TRACE_CALLS: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
    }

    #[inline]
    fn rng_trace_enabled() -> bool {
        use std::sync::atomic::{AtomicU8, Ordering};
        static STATE: AtomicU8 = AtomicU8::new(0);
        let s = STATE.load(Ordering::Relaxed);
        if s != 0 {
            return s == 2;
        }
        let enabled = std::env::var_os("ZCRAFT_TREE_TRACE").is_some();
        STATE.store(if enabled { 2 } else { 1 }, Ordering::Relaxed);
        enabled
    }

    #[cold]
    fn record_rng_trace() {
        Self::RNG_TRACE_CALLS.with(|c| c.set(c.get().wrapping_add(1)));
    }

    #[inline]
    pub fn next(&mut self, bits: u32) -> i32 {
        if Self::rng_trace_enabled() {
            Self::record_rng_trace();
        }
        match &mut self.inner {
            VanillaRandom::Legacy(r) => r.next(bits),
            VanillaRandom::Xoroshiro(r) => (r.next_u64() >> (64 - bits)) as i32,
        }
    }

    #[inline]
    pub fn next_bool(&mut self) -> bool {
        self.next(1) != 0
    }

    #[inline]
    pub fn next_i32(&mut self) -> i32 {
        self.next(32)
    }

    #[inline]
    pub fn next_i64(&mut self) -> i64 {
        let upper = i64::from(self.next(32));
        let lower = i64::from(self.next(32));
        (upper << 32).wrapping_add(lower)
    }

    #[inline]
    pub fn next_u32_bounded(&mut self, bound: u32) -> u32 {
        let b = bound.max(1) as i32;
        if (b & (b - 1)) == 0 {
            return ((i64::from(b) * i64::from(self.next(31))) >> 31) as u32;
        }
        loop {
            let sample = self.next(31);
            let modulo = sample % b;
            if sample.wrapping_sub(modulo).wrapping_add(b - 1) >= 0 {
                return modulo as u32;
            }
        }
    }

    #[inline]
    pub fn next_f32(&mut self) -> f32 {
        (self.next(24) as f32) * 5.9604645e-8_f32
    }

    #[inline]
    pub fn next_f64(&mut self) -> f64 {
        let upper = i64::from(self.next(26));
        let lower = i64::from(self.next(27));
        let combined = (upper << 27) + lower;
        // nextDouble uses all 53 bits in the server bytecode.
        combined as f64 * 2.0_f64.powi(-53)
    }

    pub fn set_decoration_seed(&mut self, seed: i64, min_block_x: i32, min_block_z: i32) -> i64 {
        self.set_seed(seed);
        let x_scale = self.next_i64() | 1;
        let z_scale = self.next_i64() | 1;
        let result = i64::from(min_block_x)
            .wrapping_mul(x_scale)
            .wrapping_add(i64::from(min_block_z).wrapping_mul(z_scale))
            ^ seed;
        self.set_seed(result);
        result
    }

    pub fn set_feature_seed(&mut self, decoration_seed: i64, index: i32, step: i32) {
        let result = decoration_seed
            .wrapping_add(i64::from(index))
            .wrapping_add(10_000 * i64::from(step));
        self.set_seed(result);
    }

    pub fn set_large_feature_seed(&mut self, seed: i64, chunk_x: i32, chunk_z: i32) {
        self.set_seed(seed);
        let x_scale = self.next_i64();
        let z_scale = self.next_i64();
        let result = (i64::from(chunk_x).wrapping_mul(x_scale))
            ^ (i64::from(chunk_z).wrapping_mul(z_scale))
            ^ seed;
        self.set_seed(result);
    }

    pub fn set_large_feature_with_salt(&mut self, seed: i64, x: i32, z: i32, salt: i32) {
        let result = i64::from(x)
            .wrapping_mul(341_873_128_712)
            .wrapping_add(i64::from(z).wrapping_mul(132_897_987_541))
            .wrapping_add(seed)
            .wrapping_add(i64::from(salt));
        self.set_seed(result);
    }
}

/// Unified vanilla `PositionalRandomFactory` (Xoroshiro or Legacy).
#[derive(Debug, Clone, Copy)]
pub enum VanillaPositionalRandom {
    Xoroshiro(XoroshiroPositionalRandomFactory),
    Legacy(LegacyPositionalRandomFactory),
}

impl VanillaPositionalRandom {
    pub fn from_world_seed(seed: i64, use_legacy: bool) -> Self {
        if use_legacy {
            Self::Legacy(LegacyRandomSource::new(seed).fork_positional())
        } else {
            Self::Xoroshiro(XoroshiroPositionalRandomFactory::from_world_seed(seed))
        }
    }

    pub fn from_hash_of(&self, name: &str) -> VanillaRandom {
        match self {
            Self::Xoroshiro(f) => VanillaRandom::Xoroshiro(f.from_hash_of(name)),
            Self::Legacy(f) => VanillaRandom::Legacy(f.from_hash_of(name)),
        }
    }

    #[inline]
    pub fn at(&self, x: i32, y: i32, z: i32) -> VanillaRandom {
        match self {
            Self::Xoroshiro(f) => VanillaRandom::Xoroshiro(f.at(x, y, z)),
            Self::Legacy(f) => VanillaRandom::Legacy(f.at(x, y, z)),
        }
    }
}

/// Vanilla-compatible `XoroshiroPositionalRandomFactory` (`XoroshiroRandomSource.XoroshiroPositionalRandomFactory`).
#[derive(Debug, Clone, Copy)]
pub struct XoroshiroPositionalRandomFactory {
    seed_lo: u64,
    seed_hi: u64,
}

impl XoroshiroPositionalRandomFactory {
    pub fn from_world_seed(seed: i64) -> Self {
        Xoroshiro128PlusPlus::from_seed(seed).fork_positional()
    }

    pub fn from_hash_of(&self, name: &str) -> Xoroshiro128PlusPlus {
        let digest = md5_128(name.as_bytes());
        let hash_lo = u64::from_be_bytes(digest[0..8].try_into().unwrap());
        let hash_hi = u64::from_be_bytes(digest[8..16].try_into().unwrap());
        Xoroshiro128PlusPlus::from_pair(hash_lo ^ self.seed_lo, hash_hi ^ self.seed_hi)
    }

    #[inline]
    pub fn at(&self, x: i32, y: i32, z: i32) -> Xoroshiro128PlusPlus {
        let pos_seed = mth_get_seed(x, y, z) as u64;
        Xoroshiro128PlusPlus::from_pair(pos_seed ^ self.seed_lo, self.seed_hi)
    }
}

/// Vanilla-compatible `Xoroshiro128++` PRNG (`net.minecraft.world.level.levelgen.Xoroshiro128PlusPlus`).
#[derive(Debug, Clone)]
pub struct Xoroshiro128PlusPlus {
    lo: u64,
    hi: u64,
}

impl Xoroshiro128PlusPlus {
    pub fn from_pair(lo: u64, hi: u64) -> Self {
        if (lo | hi) == 0 {
            Self {
                lo: 0x9E37_79B9_7F4A_7C15,
                hi: 0x6A09_E667_F3BC_C909,
            }
        } else {
            Self { lo, hi }
        }
    }

    pub fn from_seed(seed: i64) -> Self {
        let s = (seed as u64) ^ 0x6A09_E667_F3BC_C909;
        let lo = splitmix64(s);
        let hi = splitmix64(s.wrapping_add(0x9E37_79B9_7F4A_7C15));
        Self::from_pair(lo, hi)
    }

    pub fn fork_positional(&mut self) -> XoroshiroPositionalRandomFactory {
        let lo = self.next_u64();
        let hi = self.next_u64();
        XoroshiroPositionalRandomFactory {
            seed_lo: lo,
            seed_hi: hi,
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

    /// Exact Paper `XoroshiroRandomSource.nextInt(int bound)` (Lemire unbiased method on low 32 bits).
    #[inline]
    pub fn next_u32_bounded(&mut self, bound: u32) -> u32 {
        let bound_u64 = u64::from(bound.max(1));
        let mut random_bits = u64::from(self.next_u64() as u32);
        let mut multiplied = random_bits * bound_u64;
        let mut frac = multiplied & 0xFFFF_FFFF;
        if frac < bound_u64 {
            let threshold = (bound.wrapping_neg()) % bound.max(1);
            while frac < u64::from(threshold) {
                random_bits = u64::from(self.next_u64() as u32);
                multiplied = random_bits * bound_u64;
                frac = multiplied & 0xFFFF_FFFF;
            }
        }
        (multiplied >> 32) as u32
    }

    /// Exact Paper `XoroshiroRandomSource.nextFloat()`.
    #[inline]
    pub fn next_f32(&mut self) -> f32 {
        ((self.next_u64() >> 40) as f32) * 5.9604645e-8_f32
    }

    /// Exact Paper `XoroshiroRandomSource.nextDouble()`.
    #[inline]
    pub fn next_f64(&mut self) -> f64 {
        (self.next_u64() >> 11) as f64 * 2.0_f64.powi(-53)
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

const GRADIENTS_F32: [[f32; 3]; 16] = [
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

/// Single-octave 3D/2D Improved Perlin noise (`net.minecraft.world.level.levelgen.synth.ImprovedNoise`).
#[derive(Debug, Clone)]
pub struct ImprovedNoise {
    perm: [u8; 256],
    xo: f64,
    yo: f64,
    zo: f64,
    y0_yi: i32,
    y0_yf: f32,
    y0_v: f32,
}

#[inline]
fn fade_f32(t: f32) -> f32 {
    t * t * t * (t * (t * 6.0 - 15.0) + 10.0)
}

impl ImprovedNoise {
    fn from_parts(perm: [u8; 256], xo: f64, yo: f64, zo: f64) -> Self {
        let y0_yi = yo.floor() as i32;
        let y0_yf = (yo - f64::from(y0_yi)) as f32;
        let y0_v = fade_f32(y0_yf);
        Self {
            perm,
            xo,
            yo,
            zo,
            y0_yi,
            y0_yf,
            y0_v,
        }
    }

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
        Self::from_parts(perm, xo, yo, zo)
    }

    pub fn from_vanilla_random(rng: &mut VanillaRandom) -> Self {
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
        Self::from_parts(perm, xo, yo, zo)
    }

    #[inline]
    fn p(&self, idx: i32) -> u8 {
        self.perm[(idx & 255) as usize]
    }

    #[inline]
    fn wrap_coord(v: f64) -> f64 {
        const HALF_ROUND_OFF: f64 = 16_777_215.999_999_998;
        if (-HALF_ROUND_OFF..HALF_ROUND_OFF).contains(&v) {
            v
        } else {
            v - (v / 33_554_432.0 + 0.5).floor() * 33_554_432.0
        }
    }

    #[inline]
    fn sample_and_lerp_f32_with_v(
        &self,
        xi: i32,
        yi: i32,
        zi: i32,
        xf: f32,
        yf: f32,
        zf: f32,
        v: f32,
    ) -> f32 {
        #[inline]
        fn lerp_f32(t: f32, a: f32, b: f32) -> f32 {
            a + t * (b - a)
        }
        #[inline]
        fn gdot_f32(hash: u8, x: f32, y: f32, z: f32) -> f32 {
            let g = GRADIENTS_F32[(hash & 15) as usize];
            g[0] * x + g[1] * y + g[2] * z
        }

        let u = fade_f32(xf);
        let w = fade_f32(zf);

        let a = i32::from(self.p(xi)) + yi;
        let aa = i32::from(self.p(a)) + zi;
        let ab = i32::from(self.p(a + 1)) + zi;
        let b = i32::from(self.p(xi + 1)) + yi;
        let ba = i32::from(self.p(b)) + zi;
        let bb = i32::from(self.p(b + 1)) + zi;

        let x00 = lerp_f32(
            u,
            gdot_f32(self.p(aa), xf, yf, zf),
            gdot_f32(self.p(ba), xf - 1.0, yf, zf),
        );
        let x10 = lerp_f32(
            u,
            gdot_f32(self.p(ab), xf, yf - 1.0, zf),
            gdot_f32(self.p(bb), xf - 1.0, yf - 1.0, zf),
        );
        let x01 = lerp_f32(
            u,
            gdot_f32(self.p(aa + 1), xf, yf, zf - 1.0),
            gdot_f32(self.p(ba + 1), xf - 1.0, yf, zf - 1.0),
        );
        let x11 = lerp_f32(
            u,
            gdot_f32(self.p(ab + 1), xf, yf - 1.0, zf - 1.0),
            gdot_f32(self.p(bb + 1), xf - 1.0, yf - 1.0, zf - 1.0),
        );

        lerp_f32(w, lerp_f32(v, x00, x10), lerp_f32(v, x01, x11))
    }

    #[inline]
    fn sample_and_lerp_f32(
        &self,
        xi: i32,
        yi: i32,
        zi: i32,
        xf: f32,
        yf: f32,
        zf: f32,
        orig_yf: f32,
    ) -> f32 {
        self.sample_and_lerp_f32_with_v(xi, yi, zi, xf, yf, zf, fade_f32(orig_yf))
    }

    /// Samples 3D Perlin noise at `y = 0.0` reusing precomputed `yo` lattice coordinates.
    #[inline]
    pub fn noise_y0_f32(&self, x: f64, z: f64) -> f32 {
        let px = Self::wrap_coord(x) + self.xo;
        let pz = Self::wrap_coord(z) + self.zo;

        let xi = px.floor() as i32;
        let zi = pz.floor() as i32;

        let xf = (px - f64::from(xi)) as f32;
        let zf = (pz - f64::from(zi)) as f32;

        self.sample_and_lerp_f32_with_v(xi, self.y0_yi, zi, xf, self.y0_yf, zf, self.y0_v)
    }

    /// Samples 3D Perlin noise matching Paper 26.3 `PerlinNoise.get(double, double, double)`.
    #[inline]
    pub fn noise3d_f32(&self, x: f64, y: f64, z: f64) -> f32 {
        let px = Self::wrap_coord(x) + self.xo;
        let py = Self::wrap_coord(y) + self.yo;
        let pz = Self::wrap_coord(z) + self.zo;

        let xi = px.floor() as i32;
        let yi = py.floor() as i32;
        let zi = pz.floor() as i32;

        let xf = (px - f64::from(xi)) as f32;
        let yf = (py - f64::from(yi)) as f32;
        let zf = (pz - f64::from(zi)) as f32;

        self.sample_and_lerp_f32_with_v(xi, yi, zi, xf, yf, zf, fade_f32(yf))
    }

    /// Samples 3D Perlin noise roughly in `[-1.0, 1.0]`.
    pub fn noise3d(&self, x: f64, y: f64, z: f64) -> f64 {
        f64::from(self.noise3d_f32(x, y, z))
    }

    /// Samples 3D Perlin noise with vanilla `SmearedPerlinNoise` Y-smearing (`BlendedNoise`).
    pub fn noise3d_smeared_f32(&self, x: f64, y: f64, z: f64, fudge_y_scale: f64) -> f32 {
        let px = Self::wrap_coord(x) + self.xo;
        let py = Self::wrap_coord(y) + self.yo;
        let pz = Self::wrap_coord(z) + self.zo;

        let xi = px.floor() as i32;
        let yi = py.floor() as i32;
        let zi = pz.floor() as i32;

        let xf = (px - f64::from(xi)) as f32;
        let yf_f64 = py - f64::from(yi);
        let zf = (pz - f64::from(zi)) as f32;

        let fudged_yf = if fudge_y_scale > 0.0 {
            let fudge_limit = if y >= 0.0 && y < yf_f64 { y } else { yf_f64 };
            let fudge = (fudge_limit / fudge_y_scale + 1.0e-7_f32 as f64).floor() * fudge_y_scale;
            (yf_f64 - fudge) as f32
        } else {
            yf_f64 as f32
        };

        self.sample_and_lerp_f32(xi, yi, zi, xf, fudged_yf, zf, yf_f64 as f32)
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
/// Combines two independent `PerlinNoise` octave stacks with the vanilla `1.0181268882175227`
/// frequency offset and exact Paper 26.3 `NoiseStack` layer accumulation.
#[derive(Debug, Clone)]
pub struct NormalNoise {
    layers: Vec<(ImprovedNoise, f64, f32)>, // (noise, frequency, amplitude)
}

impl NormalNoise {
    const INPUT_FACTOR: f64 = 1.0181268882175227;
    const LAYER_DEVIATION: f64 = 0.2702247831245211;
    const TARGET_DEVIATION: f64 = 0.3333333333333333;

    /// Builds a `NormalNoise` from a raw seed (used in standalone tests).
    pub fn new(
        seed: i64,
        base_octave: i32,
        base_amplitude: f64,
        octave_count: usize,
        amplitude_modifiers: &[f64],
    ) -> Self {
        Self::from_vanilla_random(
            VanillaRandom::Xoroshiro(Xoroshiro128PlusPlus::from_seed(seed)),
            base_octave,
            base_amplitude,
            octave_count,
            amplitude_modifiers,
        )
    }

    /// Builds a `NormalNoise` matching Paper 26.3 `NormalNoise.create(RandomSource)` bit-for-bit.
    pub fn from_vanilla_random(
        mut rng: VanillaRandom,
        base_octave: i32,
        base_amplitude: f64,
        octave_count: usize,
        amplitude_modifiers: &[f64],
    ) -> Self {
        let count = octave_count.max(1);
        let mut freq = 2.0f64.powi(base_octave);
        let mut amp = base_amplitude
            * (0.5f64.powi(-((count as i32) - 1)) / (0.5f64.powi(-(count as i32)) - 1.0));
        let mut octaves = Vec::with_capacity(count);
        let mut sum_sq_amp = 0.0;
        let mut sum_abs_amp = 0.0;

        for i in 0..count {
            let modifier = amplitude_modifiers.get(i).copied().unwrap_or(1.0);
            if modifier != 0.0 {
                let eff_amp = amp * modifier;
                octaves.push((base_octave + i as i32, freq, eff_amp));
                sum_abs_amp += eff_amp.abs();
                sum_sq_amp += eff_amp * eff_amp;
            }
            freq *= 2.0;
            amp *= 0.5;
        }

        let variance = sum_sq_amp * (Self::LAYER_DEVIATION * Self::LAYER_DEVIATION);
        let normalization_factor = if variance > 0.0 {
            let input_sum_deviation = variance.sqrt() * std::f64::consts::SQRT_2;
            let target_deviation = sum_abs_amp * Self::TARGET_DEVIATION;
            target_deviation / input_sum_deviation
        } else {
            0.0
        };

        let first_random = rng.fork_positional();
        let second_random = rng.fork_positional();
        let mut layers = Vec::with_capacity(octaves.len() * 2);
        for (oct_idx, oct_freq, oct_amp) in octaves {
            let oct_seed = format!("octave_{oct_idx}");
            let mut r1 = first_random.from_hash_of(&oct_seed);
            let mut r2 = second_random.from_hash_of(&oct_seed);
            let n1 = ImprovedNoise::from_vanilla_random(&mut r1);
            let n2 = ImprovedNoise::from_vanilla_random(&mut r2);
            let vf = (normalization_factor * oct_amp) as f32;
            layers.push((n1, oct_freq, vf));
            layers.push((n2, oct_freq * Self::INPUT_FACTOR, vf));
        }

        Self { layers }
    }

    /// Exact Paper 26.3 `NormalNoise.createForLegacyNetherBiome` (`nether/temperature` & `nether/vegetation`).
    pub fn from_legacy_nether_biome(
        mut rng: VanillaRandom,
        base_octave: i32,
        base_amplitude: f64,
        octave_count: usize,
        amplitude_modifiers: &[f64],
    ) -> Self {
        let count = octave_count.max(1);
        let amps: Vec<f64> = if amplitude_modifiers.is_empty() {
            vec![1.0; count]
        } else {
            amplitude_modifiers.to_vec()
        };

        // Compute legacy normalizationFactor (Paper NormalNoise constructor with LEGACY/ENABLED)
        let mut freq = 2.0f64.powi(base_octave);
        let mut amp = base_amplitude
            * (0.5f64.powi(-((count as i32) - 1)) / (0.5f64.powi(-(count as i32)) - 1.0));
        let mut sum_sq_amp = 0.0;
        let mut sum_abs_amp = 0.0;
        for &modifier in &amps {
            if modifier != 0.0 {
                let eff_amp = amp * modifier;
                sum_abs_amp += eff_amp.abs();
                sum_sq_amp += eff_amp * eff_amp;
            }
            freq *= 2.0;
            amp *= 0.5;
        }
        let _ = freq;
        let variance = sum_sq_amp * (Self::LAYER_DEVIATION * Self::LAYER_DEVIATION);
        let normalization_factor = if variance > 0.0 {
            (sum_abs_amp * Self::TARGET_DEVIATION) / (variance.sqrt() * std::f64::consts::SQRT_2)
        } else {
            0.0
        };
        let outer_vf = (normalization_factor * base_amplitude) as f32;

        let build_legacy_stack = |rng: &mut VanillaRandom| -> Vec<(ImprovedNoise, f64, f32)> {
            let octaves = amps.len();
            let zero_idx = (-base_octave) as usize;
            let mut levels: Vec<Option<ImprovedNoise>> = vec![None; octaves];
            let zero_oct = ImprovedNoise::from_vanilla_random(rng);
            if zero_idx < octaves && amps[zero_idx] != 0.0 {
                levels[zero_idx] = Some(zero_oct);
            }
            for i in (0..zero_idx).rev() {
                if i < octaves && amps[i] != 0.0 {
                    levels[i] = Some(ImprovedNoise::from_vanilla_random(rng));
                } else {
                    rng.consume_count(262);
                }
            }
            let mut factor = 2.0f64.powi(-(zero_idx as i32));
            let mut vf = 2.0f64.powi((octaves as i32) - 1) / (2.0f64.powi(octaves as i32) - 1.0);
            let mut out = Vec::new();
            for (i, lvl) in levels.into_iter().enumerate() {
                if let Some(n) = lvl {
                    out.push((n, factor, (vf * amps[i]) as f32));
                }
                factor *= 2.0;
                vf /= 2.0;
            }
            out
        };

        let first = build_legacy_stack(&mut rng);
        let second = build_legacy_stack(&mut rng);
        let mut layers = Vec::with_capacity(first.len() + second.len());
        for (n, f, a) in first {
            layers.push((n, f, a * outer_vf));
        }
        for (n, f, a) in second {
            layers.push((n, f * Self::INPUT_FACTOR, a * outer_vf));
        }
        Self { layers }
    }

    #[inline]
    pub fn sample_y0_f32(&self, x: f64, z: f64) -> f32 {
        let mut value = 0.0f32;
        for &(ref noise, freq, amp) in &self.layers {
            value += amp * noise.noise_y0_f32(x * freq, z * freq);
        }
        value
    }

    #[inline]
    pub fn sample_f32(&self, x: f64, y: f64, z: f64) -> f32 {
        if y == 0.0 {
            return self.sample_y0_f32(x, z);
        }
        let mut value = 0.0f32;
        for &(ref noise, freq, amp) in &self.layers {
            value += amp * noise.noise3d_f32(x * freq, y * freq, z * freq);
        }
        value
    }

    #[inline]
    pub fn sample(&self, x: f64, y: f64, z: f64) -> f64 {
        f64::from(self.sample_f32(x, y, z))
    }
}

/// Vanilla `BlendedNoise` (`minecraft:old_blended_noise`) used for Overworld/Nether/End 3D base terrain,
/// matching Paper 26.3 `net.minecraft.world.level.levelgen.synth.BlendedNoise` (16/16/8 octaves + Y-smearing).
#[derive(Debug, Clone)]
pub struct BlendedNoise {
    min_limit: Vec<(ImprovedNoise, f64, f32, f64)>, // (noise, freq_factor, value_factor, fudge_y_scale)
    max_limit: Vec<(ImprovedNoise, f64, f32, f64)>,
    main_noise: Vec<(ImprovedNoise, f64, f32, f64)>,
    xz_multiplier: f64,
    y_multiplier: f64,
    xz_factor: f64,
    y_factor: f64,
}

impl BlendedNoise {
    const BASE_SCALE: f64 = 684.412;
    const LIMIT_FACTOR: f64 = 0.99998474_f32 as f64;
    const MAIN_FACTOR: f64 = 12.75;

    fn build_fbm(
        rng: &mut VanillaRandom,
        first_octave: i32,
        smear_scale_y: f64,
        value_factor: f64,
    ) -> Vec<(ImprovedNoise, f64, f32, f64)> {
        let octaves = (-first_octave + 1) as usize;
        let mut factor = 1.0;
        let mut vf = value_factor / (2.0f64.powi(octaves as i32) - 1.0);
        let mut layers = Vec::with_capacity(octaves);
        for _ in 0..octaves {
            layers.push((
                ImprovedNoise::from_vanilla_random(rng),
                factor,
                vf as f32,
                smear_scale_y * factor,
            ));
            factor /= 2.0;
            vf *= 2.0;
        }
        layers
    }

    #[inline]
    fn sample_fbm(layers: &[(ImprovedNoise, f64, f32, f64)], x: f64, y: f64, z: f64) -> f32 {
        let mut acc = 0.0f32;
        for &(ref noise, factor, vf, fudge_y_scale) in layers {
            acc +=
                vf * noise.noise3d_smeared_f32(x * factor, y * factor, z * factor, fudge_y_scale);
        }
        acc
    }

    pub fn new(
        seed: i64,
        xz_scale: f64,
        y_scale: f64,
        xz_factor: f64,
        y_factor: f64,
        smear_scale_multiplier: f64,
    ) -> Self {
        Self::from_vanilla_random(
            VanillaRandom::Xoroshiro(Xoroshiro128PlusPlus::from_seed(seed)),
            xz_scale,
            y_scale,
            xz_factor,
            y_factor,
            smear_scale_multiplier,
        )
    }

    pub fn from_vanilla_random(
        mut rng: VanillaRandom,
        xz_scale: f64,
        y_scale: f64,
        xz_factor: f64,
        y_factor: f64,
        smear_scale_multiplier: f64,
    ) -> Self {
        let xz_multiplier = Self::BASE_SCALE * xz_scale;
        let y_multiplier = Self::BASE_SCALE * y_scale;
        let limit_smear_scale_y = y_multiplier * smear_scale_multiplier;
        let main_smear_scale_y = limit_smear_scale_y / y_factor;

        let min_limit = Self::build_fbm(&mut rng, -15, limit_smear_scale_y, Self::LIMIT_FACTOR);
        let max_limit = Self::build_fbm(&mut rng, -15, limit_smear_scale_y, Self::LIMIT_FACTOR);
        let main_noise = Self::build_fbm(&mut rng, -7, main_smear_scale_y, Self::MAIN_FACTOR);
        Self {
            min_limit,
            max_limit,
            main_noise,
            xz_multiplier,
            y_multiplier,
            xz_factor,
            y_factor,
        }
    }

    pub fn sample(&self, x: f64, y: f64, z: f64) -> f64 {
        let d0 = x * self.xz_multiplier;
        let d1 = y * self.y_multiplier;
        let d2 = z * self.xz_multiplier;
        let main_val = Self::sample_fbm(
            &self.main_noise,
            d0 / self.xz_factor,
            d1 / self.y_factor,
            d2 / self.xz_factor,
        );
        let raw_choice = main_val + 0.5_f32;
        if raw_choice <= 0.0_f32 {
            return f64::from(Self::sample_fbm(&self.min_limit, d0, d1, d2));
        }
        if raw_choice >= 1.0_f32 {
            return f64::from(Self::sample_fbm(&self.max_limit, d0, d1, d2));
        }
        let min_val = Self::sample_fbm(&self.min_limit, d0, d1, d2);
        let max_val = Self::sample_fbm(&self.max_limit, d0, d1, d2);
        f64::from(min_val + raw_choice * (max_val - min_val))
    }
}

/// Exact Paper 26.3 2D `SimplexNoise` + `EndIslandFunction` for `minecraft:end_outer_islands`.
#[derive(Debug, Clone)]
pub struct EndIslandNoise(SimplexNoise2d);

#[derive(Debug, Clone)]
pub(crate) struct SimplexNoise2d {
    perm: [u8; 256],
}

impl EndIslandNoise {
    pub fn new(seed: i64) -> Self {
        let mut rng = LegacyRandomSource::new(seed);
        rng.consume_count(17292);
        Self(SimplexNoise2d::new(rng))
    }
}

impl SimplexNoise2d {
    pub(crate) fn new(mut rng: LegacyRandomSource) -> Self {
        // SimplexNoise(random, discardNoiseOffset = true) consumes 3 doubles (offsetX/Y/Z * 0.0) + 256 swaps
        let _ = rng.next_f64();
        let _ = rng.next_f64();
        let _ = rng.next_f64();
        let mut perm = [0u8; 256];
        for (i, slot) in perm.iter_mut().enumerate() {
            *slot = i as u8;
        }
        for i in 0..256 {
            let j = i + rng.next_u32_bounded((256 - i) as u32) as usize;
            perm.swap(i, j);
        }
        Self { perm }
    }

    #[inline]
    fn permute(&self, idx: i32) -> usize {
        usize::from(self.perm[(idx & 255) as usize])
    }

    /// Exact Paper `SimplexNoise.get(double, double)` with zero offset.
    pub(crate) fn sample(&self, xin: f64, yin: f64) -> f32 {
        let sqrt_3 = 3.0_f64.sqrt();
        let f2 = 0.5 * (sqrt_3 - 1.0);
        let g2 = (3.0 - sqrt_3) / 6.0;

        let s = (xin + yin) * f2;
        let i = (xin + s).floor() as i32;
        let j = (yin + s).floor() as i32;
        let t = f64::from(i + j) * g2;
        let x0 = xin - (f64::from(i) - t);
        let y0 = yin - (f64::from(j) - t);
        let (i1, j1) = if x0 > y0 { (1, 0) } else { (0, 1) };

        let x1 = x0 - f64::from(i1) + g2;
        let y1 = y0 - f64::from(j1) + g2;
        let x2 = x0 - 1.0 + 2.0 * g2;
        let y2 = y0 - 1.0 + 2.0 * g2;

        let ii = i & 255;
        let jj = j & 255;
        let gi0 = self.permute(ii + self.permute(jj) as i32) % 12;
        let gi1 = self.permute(ii + i1 + self.permute(jj + j1) as i32) % 12;
        let gi2 = self.permute(ii + 1 + self.permute(jj + 1) as i32) % 12;

        let corner = |gi: usize, x: f64, y: f64| -> f64 {
            let mut t0 = 0.5 - x * x - y * y;
            if t0 < 0.0 {
                0.0
            } else {
                t0 *= t0;
                let g = GRADIENTS[gi];
                t0 * t0 * (g[0] * x + g[1] * y)
            }
        };

        (70.0 * (corner(gi0, x0, y0) + corner(gi1, x1, y1) + corner(gi2, x2, y2))) as f32
    }
}
impl EndIslandNoise {
    /// Exact Paper 26.3 `EndIslandFunction.Sampler.sampleValue(blockX, 0, blockZ)`.
    pub fn sample(&self, block_x: i32, block_z: i32) -> f64 {
        let sx = block_x / 8;
        let sz = block_z / 8;
        let chunk_x = sx / 2;
        let chunk_z = sz / 2;
        let sub_x = sx % 2;
        let sub_z = sz % 2;
        let mut doffs = -100.0_f32;

        for xo in -12..=12 {
            for zo in -12..=12 {
                let total_x = i64::from(chunk_x + xo);
                let total_z = i64::from(chunk_z + zo);
                if total_x * total_x + total_z * total_z > 4096
                    && self.0.sample(total_x as f64, total_z as f64) < -0.9_f32
                {
                    let island_size =
                        ((total_x as f32).abs() * 3439.0 + (total_z as f32).abs() * 147.0) % 13.0
                            + 9.0;
                    let xd = (sub_x - xo * 2) as f32;
                    let zd = (sub_z - zo * 2) as f32;
                    let new_doffs =
                        (100.0 - (xd * xd + zd * zd).sqrt() * island_size).clamp(-100.0, 80.0);
                    doffs = doffs.max(new_doffs);
                }
            }
        }
        f64::from((doffs - 8.0_f32) / 128.0_f32)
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

    #[test]
    fn normal_noise_matches_paper_26_3_target_deviation_and_blended_noise_has_full_range() {
        let single = NormalNoise::new(12345, -6, 1.0, 1, &[]);
        let multi = NormalNoise::new(12345, -8, 1.0, 4, &[1.0, 1.0, 2.0, 2.0]);

        let sample_std = |n: &NormalNoise| -> f64 {
            let mut sum = 0.0;
            let mut sum_sq = 0.0;
            let mut count = 0usize;
            for x in 0..32 {
                for z in 0..32 {
                    let v = n.sample(f64::from(x * 19), 0.0, f64::from(z * 19));
                    sum += v;
                    sum_sq += v * v;
                    count += 1;
                }
            }
            let mean = sum / count as f64;
            (sum_sq / count as f64 - mean * mean).sqrt()
        };

        let std_single = sample_std(&single);
        let std_multi = sample_std(&multi);
        assert!(
            (0.24..=0.45).contains(&std_single),
            "single-octave NormalNoise std_dev should be ~0.333, got {std_single}"
        );
        assert!(
            (0.24..=0.55).contains(&std_multi),
            "multi-octave NormalNoise std_dev should be ~0.333+, got {std_multi}"
        );

        let blended = BlendedNoise::new(12345, 0.25, 0.125, 80.0, 160.0, 8.0);
        let mut min_v = f64::INFINITY;
        let mut max_v = f64::NEG_INFINITY;
        for x in 0..16 {
            for y in 0..8 {
                let v = blended.sample(f64::from(x * 16), f64::from(y * 16), 0.0);
                min_v = min_v.min(v);
                max_v = max_v.max(v);
            }
        }
        assert!(
            max_v - min_v > 0.25,
            "BlendedNoise must have non-trivial 3D range (not crushed to ~0.001), got [{min_v}, {max_v}]"
        );
    }

    #[test]
    fn biome_zoom_column_matches_scalar_biome_manager_quart_bit_for_bit() {
        for seed in [42i64, -42, 0, i64::MAX, i64::MIN] {
            let zoom_seed = obfuscate_seed_sha256(seed);
            for x in [-33, -16, -2, -1, 0, 1, 2, 15, 47] {
                for z in [-19, -2, -1, 0, 1, 2, 13, 64] {
                    let mut col = BiomeZoomColumn::new(zoom_seed, x, z);
                    for y in (-64..320).rev() {
                        assert_eq!(
                            col.quart_at_y(y),
                            biome_manager_quart(zoom_seed, x, y, z),
                            "mismatch at seed={seed} ({x},{y},{z})"
                        );
                    }
                }
            }
        }
    }
}
