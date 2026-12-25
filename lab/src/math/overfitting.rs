//! PSR, DSR, MinTRL, MinBTL, and CSCV PBO — TDD RED stub (V6-16 Slice 2).

use super::{MathError, MetricOutcome, PboSummary};

pub const EULER_MASCHERONI: f64 = 0.577_215_664_901_532_9;

pub fn psr(
    sr_hat: f64,
    sr_benchmark: f64,
    n_obs: usize,
    skewness: f64,
    raw_kurtosis: f64,
) -> Result<MetricOutcome<f64>, MathError> {
    let _ = (sr_hat, sr_benchmark, n_obs, skewness, raw_kurtosis);
    Err(MathError::InvalidParameter {
        name: "unimplemented",
    })
}

pub fn dsr(
    sr_hat: f64,
    trials_sr_variance: Option<f64>,
    n_independent_trials: usize,
    n_obs: usize,
    skewness: f64,
    raw_kurtosis: f64,
) -> Result<MetricOutcome<f64>, MathError> {
    let _ = (
        sr_hat,
        trials_sr_variance,
        n_independent_trials,
        n_obs,
        skewness,
        raw_kurtosis,
    );
    Err(MathError::InvalidParameter {
        name: "unimplemented",
    })
}

pub fn min_trl(
    sr_hat: f64,
    sr_benchmark: f64,
    skewness: f64,
    raw_kurtosis: f64,
    confidence_level: f64,
) -> Result<MetricOutcome<f64>, MathError> {
    let _ = (sr_hat, sr_benchmark, skewness, raw_kurtosis, confidence_level);
    Err(MathError::InvalidParameter {
        name: "unimplemented",
    })
}

pub fn min_btl(
    n_independent_trials: usize,
    target_annualized_sr: f64,
) -> Result<MetricOutcome<f64>, MathError> {
    let _ = (n_independent_trials, target_annualized_sr);
    Err(MathError::InvalidParameter {
        name: "unimplemented",
    })
}

pub fn pbo(
    performance_matrix: &[Vec<f64>],
    num_partitions: usize,
) -> Result<MetricOutcome<PboSummary>, MathError> {
    let _ = (performance_matrix, num_partitions);
    Err(MathError::InvalidParameter {
        name: "unimplemented",
    })
}
