//! Standard normal CDF and inverse CDF (PPF) — TDD RED stub (V6-16 Slice 2).

use super::MathError;

pub fn normal_cdf(x: f64) -> Result<f64, MathError> {
    let _ = x;
    Err(MathError::InvalidParameter {
        name: "unimplemented",
    })
}

pub fn normal_ppf(p: f64) -> Result<f64, MathError> {
    let _ = p;
    Err(MathError::InvalidParameter {
        name: "unimplemented",
    })
}
