//! Pure-Rust Hansen (2016) CMA-ES in normalized `[0, 1]^D` coordinates with
//! cyclic Jacobi eigendecomposition and log/linear parameter transforms.

#[derive(Clone, Debug)]
pub struct ParamTransform {
    pub name: String,
    pub min: f32,
    pub max: f32,
    pub use_log: bool,
    pub log_floor: f32,
}

impl ParamTransform {
    pub fn new(name: String, min: f32, max: f32, unit: Option<&str>) -> Self {
        let is_ms = unit.is_some_and(|u| u.eq_ignore_ascii_case("ms"));
        let is_hz = unit.is_some_and(|u| u.eq_ignore_ascii_case("hz"));
        let wide_positive = min > 0.0 && max / min >= 8.0;
        let zero_based_ms = is_ms && min == 0.0 && max >= 50.0;
        let zero_based_hz = is_hz && min == 0.0 && max >= 500.0;
        let use_log = wide_positive || zero_based_ms || zero_based_hz;
        let log_floor = if min > 0.0 {
            min
        } else if zero_based_ms {
            0.2
        } else if zero_based_hz {
            10.0
        } else {
            min
        };
        Self {
            name,
            min,
            max,
            use_log,
            log_floor,
        }
    }

    pub fn to_z(&self, natural: f32) -> f64 {
        let clamped = natural.clamp(self.min, self.max);
        if self.use_log {
            let lo = (self.log_floor as f64).ln();
            let hi = (self.max as f64).ln();
            let span = (hi - lo).max(1e-9);
            (((clamped.max(self.log_floor) as f64).ln() - lo) / span).clamp(0.0, 1.0)
        } else {
            let span = (self.max - self.min) as f64;
            if span.abs() < 1e-12 {
                0.5
            } else {
                ((clamped - self.min) as f64 / span).clamp(0.0, 1.0)
            }
        }
    }

    pub fn from_z(&self, z: f64) -> f32 {
        let zc = z.clamp(0.0, 1.0);
        let natural = if self.use_log {
            let lo = (self.log_floor as f64).ln();
            let hi = (self.max as f64).ln();
            if zc <= 1e-6 && self.min == 0.0 {
                0.0
            } else {
                (lo + zc * (hi - lo)).exp() as f32
            }
        } else {
            self.min + (zc as f32) * (self.max - self.min)
        };
        natural.clamp(self.min, self.max)
    }
}

pub struct SplitMix64 {
    state: u64,
}

impl SplitMix64 {
    pub fn new(seed: u64) -> Self {
        Self {
            state: seed.wrapping_add(0x9E37_79B9_7F4A_7C15),
        }
    }

    pub fn next_u64(&mut self) -> u64 {
        self.state = self.state.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.state;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }

    pub fn uniform(&mut self) -> f64 {
        ((self.next_u64() >> 11) as f64) * (1.0 / 9_007_199_254_740_992.0)
    }

    pub fn gaussian(&mut self) -> f64 {
        let u1 = self.uniform().max(1e-15);
        let u2 = self.uniform();
        (-2.0 * u1.ln()).sqrt() * (2.0 * std::f64::consts::PI * u2).cos()
    }
}

pub struct CmaEs {
    dim: usize,
    lam: usize,
    mu: usize,
    mean: Vec<f64>,
    sigma: f64,
    weights: Vec<f64>,
    mueff: f64,
    cc: f64,
    cs: f64,
    c1: f64,
    cmu: f64,
    damps: f64,
    chi_n: f64,
    pc: Vec<f64>,
    ps: Vec<f64>,
    cov: Vec<f64>,  // dim x dim row-major
    b_mat: Vec<f64>, // eigenvectors (columns = eigenvectors)
    d_vec: Vec<f64>, // sqrt(eigenvalues)
    eig_counter: usize,
    rng: SplitMix64,
}

impl CmaEs {
    pub fn new(x0: Vec<f64>, sigma0: f64, popsize: usize, seed: u64) -> Self {
        let dim = x0.len().max(1);
        let lam = popsize.max(4);
        let mu = (lam / 2).max(1);
        let mut weights: Vec<f64> = (1..=mu)
            .map(|i| ((mu as f64) + 0.5).ln() - (i as f64).ln())
            .collect();
        let w_sum: f64 = weights.iter().sum();
        for w in &mut weights {
            *w /= w_sum;
        }
        let mueff = 1.0 / weights.iter().map(|w| w * w).sum::<f64>();
        let d = dim as f64;
        let cc = (4.0 + mueff / d) / (d + 4.0 + 2.0 * mueff / d);
        let cs = (mueff + 2.0) / (d + mueff + 5.0);
        let c1 = 2.0 / ((d + 1.3).powi(2) + mueff);
        let cmu = (1.0 - c1).min(2.0 * (mueff - 2.0 + 1.0 / mueff) / ((d + 2.0).powi(2) + mueff));
        let damps = 1.0 + 2.0 * (((mueff - 1.0) / (d + 1.0)).sqrt() - 1.0).max(0.0) + cs;
        let chi_n = d.sqrt() * (1.0 - 1.0 / (4.0 * d) + 1.0 / (21.0 * d * d));

        let mut cov = vec![0.0; dim * dim];
        let mut b_mat = vec![0.0; dim * dim];
        for i in 0..dim {
            cov[i * dim + i] = 1.0;
            b_mat[i * dim + i] = 1.0;
        }

        Self {
            dim,
            lam,
            mu,
            mean: x0,
            sigma: sigma0.max(1e-4),
            weights,
            mueff,
            cc,
            cs,
            c1,
            cmu,
            damps,
            chi_n,
            pc: vec![0.0; dim],
            ps: vec![0.0; dim],
            cov,
            b_mat,
            d_vec: vec![1.0; dim],
            eig_counter: 0,
            rng: SplitMix64::new(seed),
        }
    }

    pub fn ask(&mut self) -> Vec<Vec<f64>> {
        let mut out = Vec::with_capacity(self.lam);
        let mut z = vec![0.0; self.dim];
        for _ in 0..self.lam {
            for i in 0..self.dim {
                z[i] = self.rng.gaussian() * self.d_vec[i];
            }
            let mut x = vec![0.0; self.dim];
            for r in 0..self.dim {
                let mut acc = 0.0;
                for c in 0..self.dim {
                    acc += self.b_mat[r * self.dim + c] * z[c];
                }
                x[r] = reflect_unit(self.mean[r] + self.sigma * acc);
            }
            out.push(x);
        }
        out
    }

    pub fn tell(&mut self, candidates: &[Vec<f64>], scores: &[f32]) {
        if candidates.len() != scores.len() || candidates.is_empty() {
            return;
        }
        let mut order: Vec<usize> = (0..candidates.len()).collect();
        order.sort_by(|&a, &b| {
            let sa = if scores[a].is_finite() { scores[a] } else { f32::INFINITY };
            let sb = if scores[b].is_finite() { scores[b] } else { f32::INFINITY };
            sa.total_cmp(&sb)
        });

        let old_mean = self.mean.clone();
        let mut new_mean = vec![0.0; self.dim];
        let take = self.mu.min(order.len());
        for (k, &idx) in order.iter().take(take).enumerate() {
            let w = self.weights[k];
            for d in 0..self.dim {
                new_mean[d] += w * candidates[idx][d];
            }
        }
        let mut y_mean = vec![0.0; self.dim];
        for d in 0..self.dim {
            y_mean[d] = (new_mean[d] - old_mean[d]) / self.sigma.max(1e-12);
        }

        // C^{-1/2} y_mean = B D^{-1} B^T y_mean
        let mut bt_y = vec![0.0; self.dim];
        for c in 0..self.dim {
            let mut acc = 0.0;
            for r in 0..self.dim {
                acc += self.b_mat[r * self.dim + c] * y_mean[r];
            }
            bt_y[c] = acc / self.d_vec[c].max(1e-9);
        }
        let mut inv_sqrt_y = vec![0.0; self.dim];
        for r in 0..self.dim {
            let mut acc = 0.0;
            for c in 0..self.dim {
                acc += self.b_mat[r * self.dim + c] * bt_y[c];
            }
            inv_sqrt_y[r] = acc;
        }

        let ps_scale = (self.cs * (2.0 - self.cs) * self.mueff).sqrt();
        for d in 0..self.dim {
            self.ps[d] = (1.0 - self.cs) * self.ps[d] + ps_scale * inv_sqrt_y[d];
        }
        let ps_norm = self.ps.iter().map(|v| v * v).sum::<f64>().sqrt();
        self.eig_counter += 1;
        let gen = self.eig_counter as f64;
        let hsig = if ps_norm / (1.0 - (1.0 - self.cs).powf(2.0 * gen)).sqrt().max(1e-9)
            < (1.4 + 2.0 / (self.dim as f64 + 1.0)) * self.chi_n
        {
            1.0
        } else {
            0.0
        };

        let pc_scale = (self.cc * (2.0 - self.cc) * self.mueff).sqrt();
        for d in 0..self.dim {
            self.pc[d] = (1.0 - self.cc) * self.pc[d] + hsig * pc_scale * y_mean[d];
        }

        let delta_h = (1.0 - hsig) * self.cc * (2.0 - self.cc);
        let decay = 1.0 - self.c1 - self.cmu + self.c1 * delta_h;
        for i in 0..self.dim {
            for j in 0..self.dim {
                let mut rank_mu = 0.0;
                for (k, &idx) in order.iter().take(take).enumerate() {
                    let yi = (candidates[idx][i] - old_mean[i]) / self.sigma.max(1e-12);
                    let yj = (candidates[idx][j] - old_mean[j]) / self.sigma.max(1e-12);
                    rank_mu += self.weights[k] * yi * yj;
                }
                self.cov[i * self.dim + j] = decay * self.cov[i * self.dim + j]
                    + self.c1 * self.pc[i] * self.pc[j]
                    + self.cmu * rank_mu;
            }
        }
        // Symmetrize
        for i in 0..self.dim {
            for j in (i + 1)..self.dim {
                let avg = 0.5 * (self.cov[i * self.dim + j] + self.cov[j * self.dim + i]);
                self.cov[i * self.dim + j] = avg;
                self.cov[j * self.dim + i] = avg;
            }
        }

        self.sigma = (self.sigma
            * ((self.cs / self.damps) * (ps_norm / self.chi_n - 1.0)).exp())
        .clamp(1e-4, 0.5);
        self.mean = new_mean;

        // Refresh eigendecomposition every ~dim/10 updates (or every step for small dim)
        let eig_period = (self.dim / 8).max(1);
        if self.eig_counter % eig_period == 0 {
            let (b, evals) = jacobi_eigen(&self.cov, self.dim);
            self.b_mat = b;
            self.d_vec = evals.into_iter().map(|e| e.max(1e-12).sqrt()).collect();
        }
    }

    pub fn sigma(&self) -> f64 {
        self.sigma
    }
}

fn reflect_unit(mut v: f64) -> f64 {
    if !v.is_finite() {
        return 0.5;
    }
    for _ in 0..8 {
        if v < 0.0 {
            v = -v;
        } else if v > 1.0 {
            v = 2.0 - v;
        } else {
            break;
        }
    }
    v.clamp(0.0, 1.0)
}

/// Cyclic Jacobi symmetric eigendecomposition for `n x n` row-major matrix.
/// Returns `(eigenvectors_col_major_as_row_major, eigenvalues)`.
fn jacobi_eigen(mat: &[f64], n: usize) -> (Vec<f64>, Vec<f64>) {
    let mut a = mat.to_vec();
    let mut v = vec![0.0; n * n];
    for i in 0..n {
        v[i * n + i] = 1.0;
    }
    if n <= 1 {
        let ev = if n == 1 { vec![a[0]] } else { vec![] };
        return (v, ev);
    }

    for _sweep in 0..32 {
        let mut max_off = 0.0f64;
        for p in 0..n {
            for q in (p + 1)..n {
                let apq = a[p * n + q];
                if apq.abs() > max_off {
                    max_off = apq.abs();
                }
                if apq.abs() < 1e-12 {
                    continue;
                }
                let app = a[p * n + p];
                let aqq = a[q * n + q];
                let tau = (aqq - app) / (2.0 * apq);
                let t = if tau >= 0.0 {
                    1.0 / (tau + (1.0 + tau * tau).sqrt())
                } else {
                    -1.0 / (-tau + (1.0 + tau * tau).sqrt())
                };
                let c = 1.0 / (1.0 + t * t).sqrt();
                let s = t * c;

                a[p * n + p] = app - t * apq;
                a[q * n + q] = aqq + t * apq;
                a[p * n + q] = 0.0;
                a[q * n + p] = 0.0;

                for r in 0..n {
                    if r == p || r == q {
                        continue;
                    }
                    let arp = a[r * n + p];
                    let arq = a[r * n + q];
                    let nrp = c * arp - s * arq;
                    let nrq = s * arp + c * arq;
                    a[r * n + p] = nrp;
                    a[p * n + r] = nrp;
                    a[r * n + q] = nrq;
                    a[q * n + r] = nrq;
                }
                for r in 0..n {
                    let vrp = v[r * n + p];
                    let vrq = v[r * n + q];
                    v[r * n + p] = c * vrp - s * vrq;
                    v[r * n + q] = s * vrp + c * vrq;
                }
            }
        }
        if max_off < 1e-10 {
            break;
        }
    }

    let evals = (0..n).map(|i| a[i * n + i]).collect();
    (v, evals)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cmaes_minimizes_5d_quadratic() {
        let target = [0.2, 0.75, 0.4, 0.85, 0.15];
        let mut opt = CmaEs::new(vec![0.5; 5], 0.25, 16, 42);
        let mut best = f32::INFINITY;
        for _ in 0..45 {
            let cands = opt.ask();
            let scores: Vec<f32> = cands
                .iter()
                .map(|x| {
                    x.iter()
                        .zip(target.iter())
                        .map(|(a, b)| ((a - b) * (a - b)) as f32)
                        .sum()
                })
                .collect();
            for &s in &scores {
                if s < best {
                    best = s;
                }
            }
            opt.tell(&cands, &scores);
        }
        assert!(best < 1e-3, "best={best}");
    }
}
