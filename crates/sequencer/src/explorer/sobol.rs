//! Deterministic scrambled Sobol quasi-random sequences (up to 64 dimensions)
//! and farthest-point diverse basin selection for global Synth Explorer search.
//!
//! Uses standard primitive polynomials over GF(2) and Joe & Kuo (2008) direction
//! numbers so high-dimensional synth parameter spaces (20–64D) are covered with
//! far lower discrepancy than pseudo-random Monte Carlo sampling.

/// Primitive polynomial descriptors `(degree, a_bits, initial_m)` for dims 2..=64
/// (Joe & Kuo, *Constructing Sobol sequences with better two-dimensional projections*, 2008).
const JOE_KUO_INIT: &[(u32, u32, &[u32])] = &[
    (1, 0, &[1]),
    (2, 1, &[1, 3]),
    (3, 1, &[1, 3, 1]),
    (3, 2, &[1, 1, 1]),
    (4, 1, &[1, 1, 3, 3]),
    (4, 4, &[1, 3, 5, 13]),
    (5, 2, &[1, 1, 5, 5, 17]),
    (5, 4, &[1, 1, 5, 5, 5]),
    (5, 7, &[1, 1, 7, 11, 19]),
    (5, 11, &[1, 1, 5, 1, 1]),
    (5, 13, &[1, 1, 1, 3, 11]),
    (5, 14, &[1, 3, 5, 5, 31]),
    (6, 1, &[1, 3, 3, 9, 7, 49]),
    (6, 13, &[1, 1, 1, 15, 21, 21]),
    (6, 16, &[1, 3, 1, 13, 27, 49]),
    (6, 19, &[1, 1, 1, 15, 7, 5]),
    (6, 22, &[1, 3, 1, 15, 13, 25]),
    (6, 25, &[1, 1, 5, 5, 19, 61]),
    (7, 1, &[1, 3, 7, 11, 23, 15, 103]),
    (7, 4, &[1, 3, 7, 13, 13, 15, 69]),
    (7, 7, &[1, 1, 3, 13, 7, 35, 63]),
    (7, 8, &[1, 3, 5, 9, 1, 25, 53]),
    (7, 14, &[1, 3, 1, 13, 9, 35, 107]),
    (7, 19, &[1, 3, 1, 5, 27, 61, 31]),
    (7, 21, &[1, 1, 5, 11, 19, 41, 61]),
    (7, 28, &[1, 3, 5, 3, 3, 13, 69]),
    (7, 31, &[1, 1, 7, 13, 1, 19, 1]),
    (7, 32, &[1, 3, 7, 5, 13, 41, 59]),
    (7, 37, &[1, 1, 3, 9, 25, 29, 41]),
    (7, 41, &[1, 3, 5, 13, 23, 1, 55]),
    (7, 42, &[1, 3, 7, 3, 13, 59, 17]),
    (7, 50, &[1, 1, 3, 13, 11, 35, 25]),
    (7, 55, &[1, 3, 1, 1, 15, 37, 93]),
    (7, 56, &[1, 1, 5, 9, 29, 39, 99]),
    (7, 59, &[1, 3, 7, 15, 17, 15, 9]),
    (7, 62, &[1, 1, 1, 7, 23, 55, 121]),
    (8, 14, &[1, 3, 3, 11, 27, 31, 77, 173]),
    (8, 21, &[1, 1, 5, 13, 11, 53, 69, 25]),
    (8, 22, &[1, 3, 7, 3, 19, 19, 97, 95]),
    (8, 38, &[1, 1, 1, 13, 25, 5, 83, 251]),
    (8, 47, &[1, 3, 5, 11, 7, 11, 103, 29]),
    (8, 49, &[1, 3, 1, 7, 17, 63, 75, 197]),
    (8, 50, &[1, 1, 7, 5, 11, 37, 125, 209]),
    (8, 52, &[1, 3, 3, 9, 19, 57, 43, 43]),
    (8, 56, &[1, 1, 5, 15, 3, 27, 89, 155]),
    (8, 67, &[1, 3, 1, 1, 21, 53, 39, 11]),
    (8, 70, &[1, 1, 3, 11, 15, 23, 65, 245]),
    (8, 84, &[1, 3, 7, 13, 5, 45, 111, 87]),
    (8, 97, &[1, 1, 3, 3, 27, 61, 13, 165]),
    (8, 103, &[1, 3, 5, 5, 23, 9, 109, 231]),
    (8, 115, &[1, 1, 7, 9, 31, 43, 51, 131]),
    (8, 122, &[1, 3, 1, 15, 9, 31, 85, 61]),
    (9, 8, &[1, 1, 5, 11, 13, 33, 29, 189, 417]),
    (9, 13, &[1, 3, 7, 1, 29, 17, 117, 141, 293]),
    (9, 16, &[1, 1, 1, 7, 17, 49, 73, 13, 355]),
    (9, 22, &[1, 3, 3, 13, 5, 3, 15, 221, 119]),
    (9, 25, &[1, 1, 7, 15, 23, 39, 101, 107, 451]),
    (9, 44, &[1, 3, 5, 9, 3, 59, 57, 179, 249]),
    (9, 47, &[1, 1, 3, 5, 19, 21, 127, 65, 133]),
    (9, 52, &[1, 3, 1, 3, 25, 47, 45, 237, 477]),
    (9, 55, &[1, 1, 5, 13, 9, 13, 91, 53, 381]),
    (9, 59, &[1, 3, 7, 11, 15, 29, 33, 203, 205]),
    (9, 62, &[1, 1, 3, 1, 31, 51, 115, 115, 79]),
];

fn splitmix64(state: &mut u64) -> u64 {
    *state = state.wrapping_add(0x9e37_79b9_7f4a_7c15);
    let mut z = *state;
    z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
    z ^ (z >> 31)
}

fn direction_numbers_for_dim(dim: usize) -> [u32; 32] {
    let mut v = [0u32; 32];
    if dim == 0 {
        for i in 0..32 {
            v[i] = 1u32 << (31 - i);
        }
        return v;
    }
    let idx = (dim - 1) % JOE_KUO_INIT.len();
    let (s, a, m_init) = JOE_KUO_INIT[idx];
    let s_usize = s as usize;
    for i in 0..s_usize {
        v[i] = m_init[i] << (31 - i);
    }
    for i in s_usize..32 {
        let mut acc = v[i - s_usize] ^ (v[i - s_usize] >> s);
        for k in 1..s_usize {
            if ((a >> (s_usize - 1 - k)) & 1) != 0 {
                acc ^= v[i - k];
            }
        }
        v[i] = acc;
    }
    v
}

/// Generate `count` digitally-shifted (scrambled) Sobol points in `[0, 1]^dim`.
///
/// Using Gray-code ordering keeps every power-of-two prefix stratified in all
/// dimensions simultaneously; digital XOR shifting by a deterministic seed
/// avoids the all-zero origin and yields fresh uncorrelated sequences per seed.
pub fn sobol_samples(dim: usize, count: usize, seed: u64) -> Vec<Vec<f32>> {
    if dim == 0 || count == 0 {
        return Vec::new();
    }
    let dirs: Vec<[u32; 32]> = (0..dim).map(direction_numbers_for_dim).collect();
    let mut rng = seed ^ 0x517c_c1b7_2722_0a95;
    let shifts: Vec<u32> = (0..dim).map(|_| (splitmix64(&mut rng) >> 32) as u32).collect();

    const INV_2_32: f64 = 1.0 / 4_294_967_296.0;
    let mut state = vec![0u32; dim];
    let mut out = Vec::with_capacity(count);

    for i in 0..count {
        if i > 0 {
            let c = (i as u32).trailing_zeros() as usize;
            if c < 32 {
                for d in 0..dim {
                    state[d] ^= dirs[d][c];
                }
            }
        }
        let mut pt = Vec::with_capacity(dim);
        for d in 0..dim {
            let u = state[d] ^ shifts[d];
            // Keep strictly inside (0, 1) so log transforms never hit endpoints.
            let val = (((u as f64) + 0.5) * INV_2_32) as f32;
            pt.push(val.clamp(0.001, 0.999));
        }
        out.push(pt);
    }
    out
}

/// Pick up to `k` indices ordered by lowest score while enforcing at least
/// `min_rms_dist` RMS Euclidean distance in normalized `[0, 1]^D` space between
/// selected points (falling back to best remaining scores if fewer than `k` meet
/// the distance floor).
pub fn select_diverse_indices(
    points: &[Vec<f32>],
    scores: &[f32],
    k: usize,
    min_rms_dist: f32,
) -> Vec<usize> {
    let n = points.len().min(scores.len());
    if n == 0 || k == 0 {
        return Vec::new();
    }
    let mut order: Vec<usize> = (0..n).collect();
    order.sort_by(|&a, &b| {
        let sa = if scores[a].is_finite() { scores[a] } else { f32::INFINITY };
        let sb = if scores[b].is_finite() { scores[b] } else { f32::INFINITY };
        sa.total_cmp(&sb).then_with(|| a.cmp(&b))
    });

    let rms_dist = |a: &[f32], b: &[f32]| -> f32 {
        let d = a.len().min(b.len());
        if d == 0 {
            return 1.0;
        }
        let sum_sq: f32 = a[..d]
            .iter()
            .zip(b[..d].iter())
            .map(|(&x, &y)| {
                let diff = x - y;
                diff * diff
            })
            .sum();
        (sum_sq / d as f32).sqrt()
    };

    let mut chosen: Vec<usize> = Vec::with_capacity(k);
    for &idx in &order {
        if chosen.len() >= k {
            break;
        }
        if !scores[idx].is_finite() {
            continue;
        }
        let far_enough = chosen
            .iter()
            .all(|&prev| rms_dist(&points[idx], &points[prev]) >= min_rms_dist);
        if far_enough {
            chosen.push(idx);
        }
    }
    if chosen.len() < k {
        for &idx in &order {
            if chosen.len() >= k {
                break;
            }
            if !chosen.contains(&idx) {
                chosen.push(idx);
            }
        }
    }
    chosen
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sobol_samples_are_stratified_and_bounded() {
        let pts = sobol_samples(32, 256, 42);
        assert_eq!(pts.len(), 256);
        assert!(pts.iter().all(|p| p.len() == 32));
        for d in 0..32 {
            let mean: f32 = pts.iter().map(|p| p[d]).sum::<f32>() / 256.0;
            assert!((mean - 0.5).abs() < 0.04, "dim {d} mean={mean}");
            assert!(pts.iter().all(|p| p[d] > 0.0 && p[d] < 1.0));
        }
    }

    #[test]
    fn diverse_selection_skips_near_duplicates() {
        let pts = vec![
            vec![0.10, 0.10],
            vec![0.11, 0.10],
            vec![0.12, 0.11],
            vec![0.85, 0.80],
            vec![0.20, 0.90],
        ];
        let scores = vec![0.1, 0.12, 0.15, 0.25, 0.30];
        let picked = select_diverse_indices(&pts, &scores, 3, 0.20);
        assert_eq!(picked, vec![0, 3, 4]);
    }
}
