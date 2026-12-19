use crate::rules::piece::Piece;

const STATE_LEN: usize = 312;
const SHIFT: usize = 156;
const UPPER_MASK: u64 = 0xFFFF_FFFF_8000_0000;
const LOWER_MASK: u64 = 0x0000_0000_7FFF_FFFF;
const MATRIX_A: u64 = 0xB502_6F5A_A966_19E9;
const SEED_MULTIPLIER: u64 = 0x5851_F42D_4C95_7F2D;
const TEMPER_U: u32 = 29;
const TEMPER_D: u64 = 0x5555_5555_5555_5555;
const TEMPER_S: u32 = 17;
const TEMPER_B: u64 = 0x71D6_7FFF_EDA6_0000;
const TEMPER_T: u32 = 37;
const TEMPER_C: u64 = 0xFFF7_EEE0_0000_0000;
const TEMPER_L: u32 = 43;
const UNIT_SCALE: f64 = 1.0 / 9_007_199_254_740_992.0;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Mt19937_64 {
    state: [u64; STATE_LEN],
    index: usize,
}

impl Mt19937_64 {
    pub fn new(seed: u64) -> Self {
        let mut state = [0u64; STATE_LEN];
        state[0] = seed;
        for i in 1..STATE_LEN {
            let previous = state[i - 1];
            state[i] = SEED_MULTIPLIER
                .wrapping_mul(previous ^ (previous >> 62))
                .wrapping_add(i as u64);
        }
        Self {
            state,
            index: STATE_LEN,
        }
    }

    pub fn next_u64(&mut self) -> u64 {
        if self.index >= STATE_LEN {
            self.twist();
        }
        let value = Self::temper(self.state[self.index]);
        self.index += 1;
        value
    }

    fn twist(&mut self) {
        for k in 0..STATE_LEN {
            let y = (self.state[k] & UPPER_MASK) | (self.state[(k + 1) % STATE_LEN] & LOWER_MASK);
            let next = self.state[(k + SHIFT) % STATE_LEN];
            self.state[k] = next ^ (y >> 1) ^ if y & 1 != 0 { MATRIX_A } else { 0 };
        }
        self.index = 0;
    }

    fn temper(mut value: u64) -> u64 {
        value ^= (value >> TEMPER_U) & TEMPER_D;
        value ^= (value << TEMPER_S) & TEMPER_B;
        value ^= (value << TEMPER_T) & TEMPER_C;
        value ^= value >> TEMPER_L;
        value
    }
}

impl Default for Mt19937_64 {
    fn default() -> Self {
        Self::new(5489)
    }
}

impl Iterator for Mt19937_64 {
    type Item = u64;

    fn next(&mut self) -> Option<u64> {
        Some(self.next_u64())
    }
}

pub fn mixed_seed(seed: u64, stream: u64) -> u64 {
    let mut value =
        seed.wrapping_add(0x9E37_79B9_7F4A_7C15u64.wrapping_mul(stream.wrapping_add(1)));
    value = (value ^ (value >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    value = (value ^ (value >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    value ^ (value >> 31)
}

pub fn uniform_unit(rng: &mut Mt19937_64) -> f64 {
    (rng.next_u64() >> 11) as f64 * UNIT_SCALE
}

pub fn uniform_below(rng: &mut Mt19937_64, bound: u64) -> u64 {
    if bound < 2 {
        return 0;
    }
    let mut mask = bound - 1;
    mask |= mask >> 1;
    mask |= mask >> 2;
    mask |= mask >> 4;
    mask |= mask >> 8;
    mask |= mask >> 16;
    mask |= mask >> 32;
    let mut value = rng.next_u64() & mask;
    while value >= bound {
        value = rng.next_u64() & mask;
    }
    value
}

pub fn shuffle<T>(values: &mut [T], rng: &mut Mt19937_64) {
    for i in (1..values.len()).rev() {
        let j = uniform_below(rng, (i + 1) as u64) as usize;
        values.swap(i, j);
    }
}

pub fn make_bag(rng: &mut Mt19937_64) -> [Piece; 7] {
    let mut bag = Piece::ALL;
    shuffle(&mut bag, rng);
    bag
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mt19937_64_matches_cpp_first_outputs() {
        let cases: [(u64, [u64; 6]); 5] = [
            (
                0,
                [
                    2947667278772165694,
                    18301848765998365067,
                    729919693006235833,
                    11021831128136023278,
                    10003392056472839596,
                    1054412044467431918,
                ],
            ),
            (
                1,
                [
                    2469588189546311528,
                    2516265689700432462,
                    8323445853463659930,
                    387828560950575246,
                    6472927700900931384,
                    16811588669333006409,
                ],
            ),
            (
                42,
                [
                    13930160852258120406,
                    11788048577503494824,
                    13874630024467741450,
                    2513787319205155662,
                    16662371453428439381,
                    1735254072534978428,
                ],
            ),
            (
                12345678901234567890,
                [
                    12054311174994914386,
                    8502214639707393188,
                    10030755492240735785,
                    4071929130152209479,
                    12803384066430483767,
                    13202107064701811819,
                ],
            ),
            (
                0x9e3779b97f4a7c15,
                [
                    18166583390611423225,
                    13118201317593763316,
                    10726798203296004101,
                    8788439474943134085,
                    154983281965167621,
                    16464476974487132059,
                ],
            ),
        ];
        for (seed, expected) in cases {
            let mut rng = Mt19937_64::new(seed);
            let actual: [u64; 6] = std::array::from_fn(|_| rng.next_u64());
            assert_eq!(actual, expected, "seed {seed}");
        }
    }

    #[test]
    fn mt19937_64_matches_cpp_across_later_twists() {
        let cases: [(u64, u64, u64, u64, u64, u64); 3] = [
            (
                0,
                14849358538316391691,
                14165040369326021580,
                11228354904504431959,
                13588344625309223635,
                8509604394239671244,
            ),
            (
                42,
                2284652817114888113,
                11300549018354044169,
                5750122803995977291,
                3828873268105487008,
                12760018509149042257,
            ),
            (
                0x9e3779b97f4a7c15,
                14745684740293527477,
                17970779424063273314,
                1594624964209649286,
                6723457760527472431,
                17820440151560986185,
            ),
        ];
        for (seed, at_100, at_311, at_312, at_1000, at_2000) in cases {
            let mut rng = Mt19937_64::new(seed);
            let mut observed = Vec::new();
            for i in 1..=2000 {
                let value = rng.next_u64();
                if matches!(i, 100 | 311 | 312 | 1000 | 2000) {
                    observed.push(value);
                }
            }
            assert_eq!(
                observed,
                vec![at_100, at_311, at_312, at_1000, at_2000],
                "seed {seed}"
            );
        }
    }

    #[test]
    fn uniform_below_rejection_matches_cpp() {
        let mut rng = Mt19937_64::new(42);
        let values: Vec<u64> = (0..12).map(|_| uniform_below(&mut rng, 3)).collect();
        assert_eq!(values, vec![2, 0, 2, 2, 1, 0, 0, 0, 2, 1, 2, 0]);
    }

    #[test]
    fn mt19937_64_default_and_iterator_match_cpp() {
        let mut rng = Mt19937_64::default();
        assert_eq!(rng.next_u64(), 14514284786278117030);
        assert_eq!(rng.next().unwrap(), 4620546740167642908);
        assert_eq!(rng.next_u64(), 13109570281517897720);
    }

    #[test]
    fn mixed_seed_matches_cpp() {
        let cases = [
            (0, 0, 16294208416658607535),
            (0, 1, 7960286522194355700),
            (0, 2, 487617019471545679),
            (0, 3, 17909611376780542444),
            (1, 0, 10451216379200822465),
            (1, 1, 13757245211066428519),
            (1, 2, 17911839290282890590),
            (1, 3, 8196980753821780235),
            (7, 0, 7191089600892374487),
            (7, 1, 309689372594955804),
            (7, 2, 16616101746815609346),
            (7, 3, 10753165928301472203),
            (42, 0, 13679457532755275413),
            (42, 1, 2949826092126892291),
            (42, 2, 5139283748462763858),
            (42, 3, 6349198060258255764),
        ];
        for (seed, stream, expected) in cases {
            assert_eq!(
                mixed_seed(seed, stream),
                expected,
                "seed {seed} stream {stream}"
            );
        }
    }

    #[test]
    #[allow(clippy::excessive_precision)]
    fn uniform_helpers_match_cpp() {
        let mut rng = Mt19937_64::new(42);
        let below: Vec<u64> = (0..10).map(|_| uniform_below(&mut rng, 10)).collect();
        assert_eq!(below, vec![6, 8, 5, 0, 0, 6, 1, 6, 8, 8]);
        let units = [
            uniform_unit(&mut rng),
            uniform_unit(&mut rng),
            uniform_unit(&mut rng),
            uniform_unit(&mut rng),
        ];
        assert_eq!(
            units,
            [
                0.7532185104972261,
                0.448_916_075_747_776_9,
                0.04680301742098758,
                0.064_594_519_318_487_59
            ]
        );
    }

    #[test]
    fn uniform_below_small_bounds_do_not_consume_rng() {
        let mut a = Mt19937_64::new(7);
        let mut b = Mt19937_64::new(7);
        assert_eq!(uniform_below(&mut a, 0), 0);
        assert_eq!(uniform_below(&mut a, 1), 0);
        assert_eq!(a.next_u64(), b.next_u64());
    }

    #[test]
    fn shuffle_matches_cpp() {
        let mut rng = Mt19937_64::new(1);
        let mut values = [0, 1, 2, 3, 4, 5, 6, 7, 8, 9];
        shuffle(&mut values, &mut rng);
        assert_eq!(values, [2, 5, 3, 6, 0, 7, 4, 1, 9, 8]);
    }

    #[test]
    fn make_bag_matches_cpp_sequences() {
        use Piece::{I, J, L, O, S, T, Z};
        let cases: [(u64, [[Piece; 7]; 3]); 4] = [
            (
                0,
                [
                    [L, O, T, S, Z, J, I],
                    [O, L, S, I, J, Z, T],
                    [S, I, L, O, J, Z, T],
                ],
            ),
            (
                1,
                [
                    [O, J, L, Z, I, S, T],
                    [L, S, Z, J, O, I, T],
                    [J, I, T, S, O, Z, L],
                ],
            ),
            (
                7,
                [
                    [T, J, I, Z, L, O, S],
                    [I, S, J, O, T, Z, L],
                    [S, I, O, T, L, Z, J],
                ],
            ),
            (
                42,
                [
                    [J, O, Z, L, S, T, I],
                    [L, O, S, J, Z, I, T],
                    [L, Z, J, S, T, O, I],
                ],
            ),
        ];
        for (seed, expected) in cases {
            let mut rng = Mt19937_64::new(seed);
            for bag in expected {
                assert_eq!(make_bag(&mut rng), bag, "seed {seed}");
            }
        }
    }
}
