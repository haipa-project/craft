use std::fmt;
use std::str::FromStr;

use anyhow::{bail, Result};
use rand::SeedableRng;
use rand_chacha::ChaCha8Rng;
use rand_distr::{Distribution, StandardNormal};
use serde::{Deserialize, Serialize};

const EPSILON: f64 = 1e-8;
const CSA_CS_MAX: f64 = 0.5;
const CSA_DAMP_INNER: f64 = 3.0;
const CSA_DAMP_ATTENUATION_DIM: f64 = 9.0;
const CSA_MAX_LOG_DELTA_SIGMA: f64 = 1.0;

#[derive(Clone, Debug, PartialEq)]
pub struct Solution {
    pub params: Vec<f64>,
    pub value: f64,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Variant {
    #[default]
    Full,
    Sep,
    Simple,
}

impl Variant {
    pub const fn as_str(self) -> &'static str {
        match self {
            Variant::Full => "full",
            Variant::Sep => "sep",
            Variant::Simple => "simple",
        }
    }
}

impl fmt::Display for Variant {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for Variant {
    type Err = String;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        match value {
            "full" => Ok(Variant::Full),
            "sep" => Ok(Variant::Sep),
            "simple" => Ok(Variant::Simple),
            other => Err(format!("unknown optimizer variant: {other}")),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct State {
    pub mean: Vec<f64>,
    pub sigma: f64,
    pub sigma0: f64,
    pub c: Vec<f64>,
    pub pc: Vec<f64>,
    pub ps: Vec<f64>,
    pub gen: i64,
    pub rng: ChaCha8Rng,
    pub population: usize,
    #[serde(default)]
    pub variant: Variant,
}

#[allow(non_snake_case)]
pub fn DefaultPopulationSize(dim: usize) -> usize {
    4 + (3.0 * (dim as f64).ln()) as usize
}

pub struct Optimizer {
    mean: Vec<f64>,
    sigma: f64,
    sigma0: f64,
    c: Vec<f64>,
    b: Vec<f64>,
    d: Vec<f64>,
    dim: usize,
    mu: usize,
    mu_eff: f64,
    popsize: usize,
    cc: f64,
    c1: f64,
    cmu: f64,
    c_sigma: f64,
    d_sigma: f64,
    cm: f64,
    chi_n: f64,
    p_sigma: Vec<f64>,
    pc: Vec<f64>,
    weights: Vec<f64>,
    rng: ChaCha8Rng,
    gen: i64,
    variant: Variant,
}

impl Optimizer {
    pub fn new(dim: usize, sigma0: f64, popsize: usize, seed: [u8; 32]) -> Result<Self> {
        Self::new_with_variant(dim, sigma0, popsize, seed, Variant::Full)
    }

    pub fn new_with_variant(
        dim: usize,
        sigma0: f64,
        popsize: usize,
        seed: [u8; 32],
        variant: Variant,
    ) -> Result<Self> {
        if dim == 0 {
            bail!("dimension must be at least 1");
        }
        if !sigma0.is_finite() || sigma0 <= 0.0 {
            bail!("sigma should be non-zero positive number");
        }
        if popsize < 2 {
            bail!("popsize must be at least 2");
        }
        let mut optimizer = Self {
            mean: vec![0.0; dim],
            sigma: sigma0,
            sigma0,
            c: vec![0.0; dim * dim],
            b: Vec::new(),
            d: Vec::new(),
            dim,
            mu: 0,
            mu_eff: 0.0,
            popsize,
            cc: 0.0,
            c1: 0.0,
            cmu: 0.0,
            c_sigma: 0.0,
            d_sigma: 0.0,
            cm: 0.0,
            chi_n: 0.0,
            p_sigma: vec![0.0; dim],
            pc: vec![0.0; dim],
            weights: vec![0.0; popsize],
            rng: ChaCha8Rng::from_seed(seed),
            gen: 0,
            variant,
        };
        for i in 0..dim {
            optimizer.c[i * dim + i] = 1.0;
        }
        optimizer.init_constants()?;
        optimizer.eigendecomposition();
        Ok(optimizer)
    }

    fn init_constants(&mut self) -> Result<()> {
        let dim = self.dim as f64;
        let popsize = self.popsize;
        let mu = popsize / 2;
        let mut weights_prime = vec![0.0; popsize];
        let mut sum_before = 0.0;
        let mut sum_before_sq = 0.0;
        let mut sum_after = 0.0;
        let mut sum_after_sq = 0.0;
        let mut positive_sum = 0.0;
        let mut negative_sum = 0.0;
        for (i, slot) in weights_prime.iter_mut().enumerate() {
            let wp = ((popsize as f64 + 1.0) / 2.0).ln() - ((i + 1) as f64).ln();
            *slot = wp;
            if i < mu {
                sum_before += wp;
                sum_before_sq += wp * wp;
            } else {
                sum_after += wp;
                sum_after_sq += wp * wp;
            }
            if wp > 0.0 {
                positive_sum += wp;
            } else {
                negative_sum -= wp;
            }
        }
        self.mu = mu;
        self.mu_eff = sum_before * sum_before / sum_before_sq;
        let mu_eff_minus = sum_after * sum_after / sum_after_sq;
        let (c1, cmu) = match self.variant {
            Variant::Full => {
                let alpha_cov = 2.0;
                let c1 = alpha_cov / ((dim + 1.3).powi(2) + self.mu_eff);
                let cmu = (1.0 - c1).min(
                    alpha_cov * (self.mu_eff - 2.0 + 1.0 / self.mu_eff)
                        / ((dim + 2.0).powi(2) + alpha_cov * self.mu_eff / 2.0),
                );
                (c1, cmu)
            }
            Variant::Sep => {
                let c1 = 1.0 / (dim + 2.0 * dim.sqrt() + self.mu_eff / dim);
                let cmu = (1.0 - c1).min(
                    (0.25 + self.mu_eff + 1.0 / self.mu_eff - 2.0)
                        / (dim + 4.0 * dim.sqrt() + self.mu_eff / 2.0),
                );
                (c1, cmu)
            }
            Variant::Simple => (0.0, 0.0),
        };
        self.c1 = c1;
        self.cmu = cmu;
        if self.c1 + self.cmu > 1.0 {
            bail!("invalid learning rate for the rank-one and rank-mu update");
        }
        let alpha_min = if self.cmu > 0.0 {
            (1.0 + self.c1 / self.cmu)
                .min(1.0 + (2.0 * mu_eff_minus) / (self.mu_eff + 2.0))
                .min((1.0 - self.c1 - self.cmu) / (dim * self.cmu))
        } else {
            0.0
        };
        for (weight, &wp) in self.weights.iter_mut().zip(&weights_prime) {
            if wp > 0.0 {
                *weight = wp / positive_sum;
            } else if self.cmu > 0.0 {
                *weight = alpha_min / negative_sum * wp;
            } else {
                *weight = 0.0;
            }
        }
        self.cm = 1.0;
        self.c_sigma = CSA_CS_MAX.min((self.mu_eff + 2.0) / (dim + self.mu_eff + 3.0));
        let damp_in = CSA_DAMP_INNER * (1.0 - 0.5f64.powf(dim / CSA_DAMP_ATTENUATION_DIM));
        self.d_sigma = 1.0
            + 2.0 * (damp_in * ((self.mu_eff - 1.0) / (dim + 1.0)).sqrt() - 1.0).max(0.0)
            + self.c_sigma;
        if self.c_sigma >= 1.0 {
            bail!("invalid learning rate for cumulation for the step-size control");
        }
        self.cc = match self.variant {
            Variant::Sep => {
                (1.0 + 1.0 / dim + self.mu_eff / dim)
                    / (dim.sqrt() + 1.0 / dim + 2.0 * self.mu_eff / dim)
            }
            Variant::Full | Variant::Simple => {
                (4.0 + self.mu_eff / dim) / (dim + 4.0 + 2.0 * self.mu_eff / dim)
            }
        };
        if self.cc > 1.0 {
            bail!("invalid learning rate for cumulation for the rank-one update");
        }
        self.chi_n = dim.sqrt() * (1.0 - 1.0 / (4.0 * dim) + 1.0 / (21.0 * dim.powi(2)));
        Ok(())
    }

    pub fn population_size(&self) -> usize {
        self.popsize
    }

    pub fn generation(&self) -> i64 {
        self.gen
    }

    pub fn sigma(&self) -> f64 {
        self.sigma
    }

    pub fn mean(&self) -> Vec<f64> {
        self.mean.clone()
    }

    pub fn axis_ratio(&self) -> f64 {
        let mut max_d = self.d[0];
        let mut min_d = self.d[0];
        for &value in &self.d[1..] {
            if value > max_d {
                max_d = value;
            }
            if value < min_d {
                min_d = value;
            }
        }
        max_d / min_d
    }

    pub fn ask(&mut self) -> Vec<f64> {
        let mut z = vec![0.0; self.dim];
        for value in &mut z {
            *value = StandardNormal.sample(&mut self.rng);
        }
        self.sample_offset(&z)
    }

    fn sample_offset(&self, z: &[f64]) -> Vec<f64> {
        let dim = self.dim;
        let mut x = vec![0.0; dim];
        for (i, slot) in x.iter_mut().enumerate() {
            let mut value = 0.0;
            for (j, &zj) in z.iter().enumerate() {
                value += self.b[i * dim + j] * self.d[j] * zj;
            }
            *slot = self.mean[i] + self.sigma * value;
        }
        x
    }

    pub fn tell(&mut self, solutions: &[Solution]) -> Result<()> {
        if solutions.len() != self.popsize {
            bail!("must tell popsize-length solutions");
        }
        for (index, solution) in solutions.iter().enumerate() {
            if solution.params.len() != self.dim {
                bail!(
                    "solution {index} has {} parameters, expected {}",
                    solution.params.len(),
                    self.dim
                );
            }
            if !solution.value.is_finite() || !solution.params.iter().all(|value| value.is_finite())
            {
                bail!("solution {index} contains non-finite values");
            }
        }
        let dim = self.dim;
        let popsize = self.popsize;
        self.gen += 1;
        let mut sorted = solutions.to_vec();
        sorted.sort_by(|left, right| left.value.total_cmp(&right.value));

        let mut yk = vec![0.0; popsize * dim];
        for i in 0..popsize {
            for j in 0..dim {
                yk[i * dim + j] = (sorted[i].params[j] - self.mean[j]) / self.sigma;
            }
        }
        let mut yw = vec![0.0; dim];
        for i in 0..self.mu {
            for j in 0..dim {
                yw[j] += self.weights[i] * yk[i * dim + j];
            }
        }
        for (mean, &yw_value) in self.mean.iter_mut().zip(&yw) {
            *mean += self.cm * self.sigma * yw_value + EPSILON;
        }
        let inverse_half = match self.variant {
            Variant::Full => Some(mat_c_inverse_half(&self.b, &self.d, dim)),
            Variant::Sep | Variant::Simple => None,
        };
        let ps_scale = (self.c_sigma * (2.0 - self.c_sigma) * self.mu_eff).sqrt();
        let mut ps_update = vec![0.0; dim];
        for (j, slot) in ps_update.iter_mut().enumerate() {
            let value = match &inverse_half {
                Some(matrix) => {
                    let mut sum = 0.0;
                    for k in 0..dim {
                        sum += matrix[j * dim + k] * yw[k];
                    }
                    sum
                }
                None => yw[j] / self.d[j],
            };
            *slot = ps_scale * value;
        }
        for (sigma, update) in self.p_sigma.iter_mut().zip(&ps_update) {
            *sigma = (1.0 - self.c_sigma) * *sigma + *update;
        }
        let norm_p_sigma = norm(&self.p_sigma);
        let sigma_change = ((self.c_sigma / self.d_sigma) * (norm_p_sigma / self.chi_n - 1.0))
            .clamp(-CSA_MAX_LOG_DELTA_SIGMA, CSA_MAX_LOG_DELTA_SIGMA);
        self.sigma *= sigma_change.exp();
        let h_sigma_sum =
            norm_p_sigma * norm_p_sigma / (1.0 - (1.0 - self.c_sigma).powf((2 * self.gen) as f64));
        let mut h_sigma = 0.0;
        if h_sigma_sum / dim as f64 - 1.0 < 1.0 + 4.0 / (dim as f64 + 1.0) {
            h_sigma = 1.0;
        }
        for (pc, &yw_value) in self.pc.iter_mut().zip(&yw) {
            *pc = (1.0 - self.cc) * *pc
                + h_sigma * (self.cc * (2.0 - self.cc) * self.mu_eff).sqrt() * yw_value;
        }
        if self.variant == Variant::Simple {
            return Ok(());
        }
        let mut c2yk = vec![0.0; popsize * dim];
        for i in 0..popsize {
            for j in 0..dim {
                let value = match &inverse_half {
                    Some(matrix) => {
                        let mut sum = 0.0;
                        for k in 0..dim {
                            sum += matrix[j * dim + k] * yk[i * dim + k];
                        }
                        sum
                    }
                    None => yk[i * dim + j] / self.d[j],
                };
                c2yk[i * dim + j] = value;
            }
        }
        let mut wio = vec![0.0; popsize];
        for (i, (&weight, slot)) in self.weights.iter().zip(wio.iter_mut()).enumerate() {
            if weight > 0.0 {
                *slot = weight;
            } else {
                let row_norm = norm_row(&c2yk, i, dim);
                *slot = weight * dim as f64 / (row_norm * row_norm);
            }
        }
        let delta_h_sigma = (1.0 - h_sigma) * self.cc * (2.0 - self.cc);
        let mut weights_sum = 0.0;
        for &value in &self.weights {
            weights_sum += value;
        }
        let scale = 1.0 + self.c1 * delta_h_sigma - self.c1 - self.cmu * weights_sum;
        if self.variant == Variant::Sep {
            for p in 0..dim {
                let mut rank_mu_pp = 0.0;
                for i in 0..popsize {
                    rank_mu_pp += wio[i] * yk[i * dim + p] * yk[i * dim + p];
                }
                self.c[p * dim + p] = scale * self.c[p * dim + p]
                    + self.c1 * self.pc[p] * self.pc[p]
                    + self.cmu * rank_mu_pp;
            }
            for i in 0..dim {
                if self.c[i * dim + i] <= 0.0 {
                    self.c[i * dim + i] += EPSILON;
                }
                self.d[i] = self.c[i * dim + i].sqrt();
            }
            return Ok(());
        }
        let mut rank_one = vec![0.0; dim * dim];
        for i in 0..dim {
            for j in 0..dim {
                rank_one[i * dim + j] = self.pc[i] * self.pc[j];
            }
        }
        let mut rank_mu = vec![0.0; dim * dim];
        for i in 0..popsize {
            for p in 0..dim {
                for q in 0..dim {
                    rank_mu[p * dim + q] += wio[i] * yk[i * dim + p] * yk[i * dim + q];
                }
            }
        }
        for index in 0..self.c.len() {
            self.c[index] =
                scale * self.c[index] + self.c1 * rank_one[index] + self.cmu * rank_mu[index];
        }
        for i in 0..dim {
            if self.c[i * dim + i] <= 0.0 {
                self.c[i * dim + i] += EPSILON;
            }
        }
        self.eigendecomposition();
        Ok(())
    }

    fn eigendecomposition(&mut self) {
        let (vec, val) = jacobi(&self.c, self.dim);
        self.b = vec;
        self.d = val
            .into_iter()
            .map(|value| {
                let value = if value < 0.0 { 0.0 } else { value };
                value.sqrt()
            })
            .collect();
    }

    pub fn save_state(&self) -> State {
        State {
            mean: self.mean.clone(),
            sigma: self.sigma,
            sigma0: self.sigma0,
            c: self.c.clone(),
            pc: self.pc.clone(),
            ps: self.p_sigma.clone(),
            gen: self.gen,
            rng: self.rng.clone(),
            population: self.popsize,
            variant: self.variant,
        }
    }

    pub fn restore_state(state: State) -> Result<Self> {
        let dim = state.mean.len();
        if dim == 0 {
            bail!("state has no mean");
        }
        if !state.sigma0.is_finite() || state.sigma0 <= 0.0 {
            bail!("state has invalid sigma0");
        }
        if !state.sigma.is_finite() || state.sigma <= 0.0 {
            bail!("state has invalid sigma");
        }
        if state.population < 2 {
            bail!("state has invalid population");
        }
        if state.gen < 0 {
            bail!("state has a negative generation");
        }
        let Some(dim_squared) = dim.checked_mul(dim) else {
            bail!("state covariance dimensions do not match the mean");
        };
        if state.c.len() != dim_squared || state.pc.len() != dim || state.ps.len() != dim {
            bail!("state covariance dimensions do not match the mean");
        }
        if !all_finite(&state.mean)
            || !all_finite(&state.c)
            || !all_finite(&state.pc)
            || !all_finite(&state.ps)
        {
            bail!("state contains non-finite values");
        }
        if state.variant == Variant::Sep && !is_diagonal(&state.c, dim) {
            bail!("state covariance is not diagonal for the sep variant");
        }
        if state.variant == Variant::Simple && !is_identity(&state.c, dim) {
            bail!("state covariance is not the identity for the simple variant");
        }
        let State {
            mean,
            sigma,
            sigma0,
            c,
            pc,
            ps,
            gen,
            rng,
            population,
            variant,
        } = state;
        let mut optimizer =
            Self::new_with_variant(dim, sigma0, population, rng.get_seed(), variant)?;
        optimizer.mean = mean;
        optimizer.sigma = sigma;
        optimizer.c = c;
        optimizer.pc = pc;
        optimizer.p_sigma = ps;
        optimizer.gen = gen;
        optimizer.rng = rng;
        optimizer.eigendecomposition();
        Ok(optimizer)
    }
}

fn mat_c_inverse_half(b: &[f64], d: &[f64], dim: usize) -> Vec<f64> {
    let mut result = vec![0.0; dim * dim];
    for i in 0..dim {
        for j in 0..dim {
            let mut value = 0.0;
            for k in 0..dim {
                value += b[i * dim + k] * b[j * dim + k] / d[k];
            }
            result[i * dim + j] = value;
        }
    }
    result
}

fn norm(values: &[f64]) -> f64 {
    let mut total = 0.0;
    for &value in values {
        total += value * value;
    }
    total.sqrt()
}

fn norm_row(values: &[f64], row: usize, width: usize) -> f64 {
    let mut total = 0.0;
    for j in 0..width {
        let value = values[row * width + j];
        total += value * value;
    }
    total.sqrt()
}

fn all_finite(values: &[f64]) -> bool {
    values.iter().all(|value| value.is_finite())
}

fn is_diagonal(matrix: &[f64], dim: usize) -> bool {
    for i in 0..dim {
        for j in 0..dim {
            if i != j && matrix[i * dim + j] != 0.0 {
                return false;
            }
        }
    }
    true
}

fn is_identity(matrix: &[f64], dim: usize) -> bool {
    for i in 0..dim {
        for j in 0..dim {
            let expected = if i == j { 1.0 } else { 0.0 };
            if matrix[i * dim + j] != expected {
                return false;
            }
        }
    }
    true
}

fn jacobi(m: &[f64], dim: usize) -> (Vec<f64>, Vec<f64>) {
    let mut a = m.to_vec();
    let mut v = vec![0.0; dim * dim];
    for i in 0..dim {
        v[i * dim + i] = 1.0;
    }
    for _ in 0..100 {
        let mut off = 0.0;
        let mut norm_total = 0.0;
        for &value in &a {
            norm_total += value * value;
        }
        for p in 0..dim {
            for q in (p + 1)..dim {
                off += a[p * dim + q] * a[p * dim + q];
            }
        }
        if off <= 1e-30 * norm_total {
            break;
        }
        for p in 0..dim {
            for q in (p + 1)..dim {
                let apq = a[p * dim + q];
                if apq.abs() < 1e-300 {
                    continue;
                }
                let tau = (a[q * dim + q] - a[p * dim + p]) / (2.0 * apq);
                let mut t = 1.0;
                if tau != 0.0 {
                    t = 1.0 / (tau.abs() + (1.0 + tau * tau).sqrt());
                    if tau < 0.0 {
                        t = -t;
                    }
                }
                let c = 1.0 / (1.0 + t * t).sqrt();
                let s = t * c;
                for k in 0..dim {
                    let akp = a[k * dim + p];
                    let akq = a[k * dim + q];
                    a[k * dim + p] = c * akp - s * akq;
                    a[k * dim + q] = s * akp + c * akq;
                }
                for k in 0..dim {
                    let apk = a[p * dim + k];
                    let aqk = a[q * dim + k];
                    a[p * dim + k] = c * apk - s * aqk;
                    a[q * dim + k] = s * apk + c * aqk;
                }
                for k in 0..dim {
                    let vkp = v[k * dim + p];
                    let vkq = v[k * dim + q];
                    v[k * dim + p] = c * vkp - s * vkq;
                    v[k * dim + q] = s * vkp + c * vkq;
                }
            }
        }
    }
    let mut values = vec![0.0; dim];
    for i in 0..dim {
        values[i] = a[i * dim + i];
    }
    (v, values)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn seed(value: u8) -> [u8; 32] {
        let mut bytes = [0u8; 32];
        bytes[0] = value;
        bytes
    }

    fn run_generation(optimizer: &mut Optimizer) {
        let mut solutions = Vec::with_capacity(optimizer.population_size());
        for i in 0..optimizer.population_size() {
            let x = optimizer.ask();
            let value = x.iter().map(|v| (v - i as f64) * (v - i as f64)).sum();
            solutions.push(Solution { params: x, value });
        }
        optimizer.tell(&solutions).unwrap();
    }

    fn close(left: f64, right: f64, tolerance: f64) -> bool {
        (left - right).abs() <= tolerance
    }

    #[test]
    fn sphere_converges() {
        let mut optimizer = Optimizer::new(10, 0.3, 8, seed(1)).unwrap();
        for _ in 0..200 {
            let mut solutions = Vec::with_capacity(optimizer.population_size());
            for _ in 0..optimizer.population_size() {
                let x = optimizer.ask();
                let value = x.iter().map(|v| v * v).sum();
                solutions.push(Solution { params: x, value });
            }
            optimizer.tell(&solutions).unwrap();
        }
        let mean = optimizer.mean();
        assert!(
            mean.iter().all(|v| v.abs() <= 0.01),
            "sphere function did not converge: mean {mean:?}"
        );
        assert!(
            optimizer.sigma() <= 0.1,
            "sigma did not shrink: {}",
            optimizer.sigma()
        );
    }

    #[test]
    fn axis_ratio_starts_at_one() {
        let optimizer = Optimizer::new(6, 0.5, 6, seed(2)).unwrap();
        assert!(close(optimizer.axis_ratio(), 1.0, 1e-9));
    }

    #[test]
    fn state_roundtrip() {
        let mut optimizer = Optimizer::new(8, 0.3, 6, seed(3)).unwrap();
        run_generation(&mut optimizer);
        run_generation(&mut optimizer);
        let state = optimizer.save_state();
        let encoded = serde_json::to_string(&state).unwrap();
        let decoded: State = serde_json::from_str(&encoded).unwrap();
        let mut restored = Optimizer::restore_state(decoded).unwrap();
        let next_original = optimizer.ask();
        let next_restored = restored.ask();
        assert_eq!(next_original, next_restored);
        assert_eq!(restored.generation(), optimizer.generation());
        assert_eq!(restored.sigma(), optimizer.sigma());
        assert_eq!(restored.population_size(), optimizer.population_size());
        assert_eq!(restored.mean(), optimizer.mean());
    }

    #[test]
    fn state_roundtrip_preserves_json_fields() {
        let optimizer = Optimizer::new(3, 0.3, 4, seed(9)).unwrap();
        let state = optimizer.save_state();
        let value = serde_json::to_value(&state).unwrap();
        let object = value.as_object().unwrap();
        let mut fields: Vec<&str> = object.keys().map(|key| key.as_str()).collect();
        fields.sort_unstable();
        assert_eq!(
            fields,
            [
                "c",
                "gen",
                "mean",
                "pc",
                "population",
                "ps",
                "rng",
                "sigma",
                "sigma0",
                "variant"
            ]
        );
    }

    #[test]
    fn restore_state_rejects_corrupt() {
        type Mutation = Box<dyn Fn(&mut State)>;
        let mut optimizer = Optimizer::new(4, 0.3, 4, seed(2)).unwrap();
        run_generation(&mut optimizer);
        let cases: Vec<(&str, Mutation)> = vec![
            ("no mean", Box::new(|state| state.mean.clear())),
            ("zero sigma", Box::new(|state| state.sigma = 0.0)),
            ("nan sigma", Box::new(|state| state.sigma = f64::NAN)),
            (
                "infinite sigma",
                Box::new(|state| state.sigma = f64::INFINITY),
            ),
            ("zero sigma0", Box::new(|state| state.sigma0 = 0.0)),
            ("negative sigma0", Box::new(|state| state.sigma0 = -1.0)),
            ("nan sigma0", Box::new(|state| state.sigma0 = f64::NAN)),
            (
                "infinite sigma0",
                Box::new(|state| state.sigma0 = f64::INFINITY),
            ),
            ("invalid population", Box::new(|state| state.population = 1)),
            ("short covariance", Box::new(|state| state.c.truncate(3))),
            ("short pc", Box::new(|state| state.pc.truncate(2))),
            ("short ps", Box::new(|state| state.ps.truncate(2))),
            (
                "non-finite mean",
                Box::new(|state| state.mean[0] = f64::NAN),
            ),
            (
                "non-finite covariance",
                Box::new(|state| state.c[0] = f64::INFINITY),
            ),
            ("non-finite pc", Box::new(|state| state.pc[0] = f64::NAN)),
            (
                "non-finite ps",
                Box::new(|state| state.ps[0] = f64::INFINITY),
            ),
            ("negative generation", Box::new(|state| state.gen = -1)),
        ];
        for (name, mutate) in cases {
            let mut state = optimizer.save_state();
            mutate(&mut state);
            assert!(Optimizer::restore_state(state).is_err(), "{name} accepted");
        }
    }

    #[test]
    fn new_validates_inputs() {
        assert!(Optimizer::new(0, 0.3, 4, seed(1)).is_err());
        assert!(Optimizer::new(4, 0.0, 4, seed(1)).is_err());
        assert!(Optimizer::new(4, -0.3, 4, seed(1)).is_err());
        assert!(Optimizer::new(4, f64::NAN, 4, seed(1)).is_err());
        assert!(Optimizer::new(4, f64::INFINITY, 4, seed(1)).is_err());
        assert!(Optimizer::new(4, 0.3, 1, seed(1)).is_err());
        assert!(Optimizer::new(4, 0.3, 0, seed(1)).is_err());
        assert!(Optimizer::new(4, 0.3, 4, seed(1)).is_ok());
    }

    #[test]
    fn tell_validates_solutions() {
        let mut optimizer = Optimizer::new(3, 0.3, 4, seed(1)).unwrap();
        assert!(optimizer.tell(&[]).is_err());
        let wrong_dim = vec![
            Solution {
                params: vec![0.0; 2],
                value: 1.0
            };
            4
        ];
        assert!(optimizer.tell(&wrong_dim).is_err());
        let mut non_finite = vec![
            Solution {
                params: vec![0.0; 3],
                value: 1.0
            };
            4
        ];
        non_finite[0].value = f64::NAN;
        assert!(optimizer.tell(&non_finite).is_err());
        assert_eq!(optimizer.generation(), 0);
    }

    #[test]
    fn ask_deterministic() {
        let mut first = Optimizer::new(5, 0.3, 4, seed(4)).unwrap();
        let mut second = Optimizer::new(5, 0.3, 4, seed(4)).unwrap();
        assert_eq!(first.ask(), second.ask());
    }

    #[test]
    fn ask_transform_has_covariance_c() {
        let mut optimizer = Optimizer::new(3, 1.0, 4, seed(11)).unwrap();
        optimizer.c = vec![4.0, 1.0, 0.5, 1.0, 3.0, 0.2, 0.5, 0.2, 2.0];
        optimizer.eigendecomposition();
        let dim = optimizer.dim;
        let mut transform = vec![0.0; dim * dim];
        for j in 0..dim {
            let mut z = vec![0.0; dim];
            z[j] = 1.0;
            let x = optimizer.sample_offset(&z);
            for i in 0..dim {
                transform[i * dim + j] = (x[i] - optimizer.mean[i]) / optimizer.sigma;
            }
        }
        for i in 0..dim {
            for j in 0..dim {
                let mut covariance = 0.0;
                for k in 0..dim {
                    covariance += transform[i * dim + k] * transform[j * dim + k];
                }
                assert!(
                    close(covariance, optimizer.c[i * dim + j], 1e-9),
                    "covariance {i},{j}: {covariance} vs {}",
                    optimizer.c[i * dim + j]
                );
            }
        }
    }

    #[test]
    fn sigma_follows_cumulative_path() {
        let mut optimizer = Optimizer::new(6, 0.3, 8, seed(3)).unwrap();
        for generation in 0..5 {
            let mut solutions = Vec::with_capacity(optimizer.population_size());
            for _ in 0..optimizer.population_size() {
                let x = optimizer.ask();
                let value = x.iter().map(|v| (v - 0.5) * (v - 0.5)).sum();
                solutions.push(Solution { params: x, value });
            }
            let before = optimizer.sigma();
            optimizer.tell(&solutions).unwrap();
            let change = ((optimizer.c_sigma / optimizer.d_sigma)
                * (norm(&optimizer.p_sigma) / optimizer.chi_n - 1.0))
                .clamp(-CSA_MAX_LOG_DELTA_SIGMA, CSA_MAX_LOG_DELTA_SIGMA);
            let want = before * change.exp();
            assert!(
                (optimizer.sigma() - want).abs() <= 1e-12 * want,
                "generation {generation}: sigma {}, want {want}",
                optimizer.sigma()
            );
        }
    }

    #[test]
    fn step_size_constants_match_reference() {
        let optimizer = Optimizer::new(41, 0.3, 30, seed(5)).unwrap();
        assert!(close(optimizer.c_sigma, 0.2021743480119576, 1e-12));
        assert!(close(optimizer.d_sigma, 1.6528645035843004, 1e-12));
        assert!(close(optimizer.chi_n, 6.364262183443727, 1e-12));
    }

    #[test]
    fn default_population_size_matches_platform_dims() {
        assert_eq!(DefaultPopulationSize(1), 4);
        assert_eq!(DefaultPopulationSize(156), 19);
        assert_eq!(DefaultPopulationSize(193), 19);
        assert_eq!(DefaultPopulationSize(247), 20);
    }

    #[test]
    fn eigendecomposition_reconstructs_covariance() {
        let matrix = [4.0, 1.0, 0.5, 1.0, 3.0, 0.2, 0.5, 0.2, 2.0];
        let (vectors, values) = jacobi(&matrix, 3);
        for i in 0..3 {
            for j in 0..3 {
                let mut sum = 0.0;
                for k in 0..3 {
                    sum += vectors[k * 3 + i] * vectors[k * 3 + j];
                }
                let expected = if i == j { 1.0 } else { 0.0 };
                assert!(close(sum, expected, 1e-12), "orthogonality {i},{j}: {sum}");
            }
        }
        let mut reconstructed = [0.0; 9];
        for i in 0..3 {
            for j in 0..3 {
                let mut sum = 0.0;
                for k in 0..3 {
                    sum += vectors[i * 3 + k] * values[k] * vectors[j * 3 + k];
                }
                reconstructed[i * 3 + j] = sum;
            }
        }
        for index in 0..9 {
            assert!(
                close(reconstructed[index], matrix[index], 1e-12),
                "reconstruction {index}: {} vs {}",
                reconstructed[index],
                matrix[index]
            );
        }
    }

    #[test]
    fn eigendecomposition_sets_axis_ratio() {
        let mut optimizer = Optimizer::new(2, 0.3, 4, seed(8)).unwrap();
        optimizer.c = vec![4.0, 0.0, 0.0, 1.0];
        optimizer.eigendecomposition();
        assert!(close(optimizer.axis_ratio(), 2.0, 1e-12));
    }

    #[test]
    fn covariance_factors_match_eigendecomposition() {
        let mut optimizer = Optimizer::new(4, 0.3, 6, seed(10)).unwrap();
        run_generation(&mut optimizer);
        run_generation(&mut optimizer);
        let dim = optimizer.dim;
        let inverse_half = mat_c_inverse_half(&optimizer.b, &optimizer.d, dim);
        let mut square_half = vec![0.0; dim * dim];
        for i in 0..dim {
            for j in 0..dim {
                let mut sum = 0.0;
                for k in 0..dim {
                    sum += optimizer.b[i * dim + k] * optimizer.d[k] * optimizer.b[j * dim + k];
                }
                square_half[i * dim + j] = sum;
            }
        }
        for i in 0..dim {
            for j in 0..dim {
                let mut sum = 0.0;
                for k in 0..dim {
                    sum += inverse_half[i * dim + k] * square_half[k * dim + j];
                }
                let expected = if i == j { 1.0 } else { 0.0 };
                assert!(close(sum, expected, 1e-9), "identity {i},{j}: {sum}");
            }
        }
    }

    #[test]
    fn sep_constants_match_reference() {
        let optimizer = Optimizer::new_with_variant(10, 0.3, 8, seed(5), Variant::Sep).unwrap();
        assert!(close(optimizer.c1, 0.06029699937181619, 1e-12));
        assert!(close(optimizer.cmu, 0.05155778715826213, 1e-12));
        assert!(close(optimizer.cc, 0.35957302572584116, 1e-12));
        let large = Optimizer::new_with_variant(357, 0.3, 21, seed(5), Variant::Sep).unwrap();
        assert!(close(large.c1, 0.002532888017771755, 1e-12));
        assert!(close(large.cmu, 0.010574583706656815, 1e-12));
        assert!(close(large.cc, 0.05388540225647556, 1e-12));
        assert!(large.c1 > 100.0 * Optimizer::new(357, 0.3, 21, seed(5)).unwrap().c1);
    }

    #[test]
    fn sep_covariance_stays_diagonal() {
        let mut optimizer = Optimizer::new_with_variant(6, 0.3, 6, seed(6), Variant::Sep).unwrap();
        for _ in 0..8 {
            run_generation(&mut optimizer);
            for i in 0..6 {
                for j in 0..6 {
                    if i != j {
                        assert_eq!(optimizer.c[i * 6 + j], 0.0);
                    }
                }
            }
        }
        for i in 0..6 {
            assert!(optimizer.c[i * 6 + i] > 0.0);
            assert!(close(optimizer.d[i], optimizer.c[i * 6 + i].sqrt(), 1e-12));
        }
        for i in 0..6 {
            for j in 0..6 {
                let expected = if i == j { 1.0 } else { 0.0 };
                assert_eq!(optimizer.b[i * 6 + j], expected);
            }
        }
    }

    #[test]
    fn simple_covariance_stays_identity() {
        let mut optimizer =
            Optimizer::new_with_variant(6, 0.3, 6, seed(7), Variant::Simple).unwrap();
        let before = optimizer.sigma();
        for _ in 0..8 {
            run_generation(&mut optimizer);
        }
        for i in 0..6 {
            for j in 0..6 {
                let expected = if i == j { 1.0 } else { 0.0 };
                assert_eq!(optimizer.c[i * 6 + j], expected);
                assert_eq!(optimizer.d[i], 1.0);
                assert_eq!(optimizer.b[i * 6 + j], expected);
            }
        }
        assert!(close(optimizer.axis_ratio(), 1.0, 1e-12));
        assert!(optimizer.sigma() != before);
    }

    #[test]
    fn variants_roundtrip_and_default_to_full() {
        for variant in [Variant::Full, Variant::Sep, Variant::Simple] {
            let mut optimizer = Optimizer::new_with_variant(5, 0.3, 6, seed(8), variant).unwrap();
            run_generation(&mut optimizer);
            let state = optimizer.save_state();
            let mut restored = Optimizer::restore_state(state.clone()).unwrap();
            assert_eq!(restored.variant, variant);
            run_generation(&mut restored);
            let mut expected = state.clone();
            expected.variant = variant;
            let mut raw = serde_json::to_value(&expected).unwrap();
            raw.as_object_mut().unwrap().remove("variant");
            let decoded: State = serde_json::from_value(raw).unwrap();
            assert_eq!(decoded.variant, Variant::Full);
        }
    }

    #[test]
    fn restore_rejects_variant_covariance_mismatch() {
        let mut sep = Optimizer::new_with_variant(4, 0.3, 4, seed(9), Variant::Sep).unwrap();
        run_generation(&mut sep);
        let mut sep_state = sep.save_state();
        sep_state.c[1] = 0.1;
        assert!(Optimizer::restore_state(sep_state).is_err());
        let mut simple = Optimizer::new_with_variant(4, 0.3, 4, seed(9), Variant::Simple).unwrap();
        run_generation(&mut simple);
        let mut simple_state = simple.save_state();
        simple_state.c[0] = 2.0;
        assert!(Optimizer::restore_state(simple_state).is_err());
    }

    #[test]
    fn variant_text_roundtrip() {
        for variant in [Variant::Full, Variant::Sep, Variant::Simple] {
            assert_eq!(variant.as_str().parse::<Variant>().unwrap(), variant);
        }
        assert!("bogus".parse::<Variant>().is_err());
    }
}
