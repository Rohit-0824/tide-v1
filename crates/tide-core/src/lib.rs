//! Platform-independent application policy and domain primitives.

use std::fmt;

/// Execution is deliberately restricted to simulation.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum ExecutionMode {
    #[default]
    Paper,
}

impl ExecutionMode {
    #[must_use]
    pub const fn is_paper_only(self) -> bool {
        matches!(self, Self::Paper)
    }
}

/// A checked monetary amount stored as integer paise.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct Paise(i64);

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum FinancialError {
    ZeroQuantity,
    InvalidPrice,
    Overflow,
}

impl fmt::Display for FinancialError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::ZeroQuantity => formatter.write_str("quantity must be greater than zero"),
            Self::InvalidPrice => formatter.write_str("price must be greater than zero"),
            Self::Overflow => formatter.write_str("financial calculation overflow"),
        }
    }
}

impl std::error::Error for FinancialError {}

impl Paise {
    pub const fn new(value: i64) -> Self {
        Self(value)
    }

    pub const fn get(self) -> i64 {
        self.0
    }

    pub const fn checked_add(self, rhs: Self) -> Option<Self> {
        match self.0.checked_add(rhs.0) {
            Some(value) => Some(Self(value)),
            None => None,
        }
    }

    pub const fn checked_sub(self, rhs: Self) -> Option<Self> {
        match self.0.checked_sub(rhs.0) {
            Some(value) => Some(Self(value)),
            None => None,
        }
    }

    pub fn checked_mul_quantity(self, quantity: Quantity) -> Option<Self> {
        let left = i128::from(self.0);
        let right = i128::from(quantity.get());
        let product = left.checked_mul(right)?;
        i64::try_from(product).ok().map(Self)
    }
}

/// A validated positive NSE-style price stored as integer paise.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct PricePaise(Paise);

impl PricePaise {
    pub const fn try_new(value: i64) -> Result<Self, FinancialError> {
        if value <= 0 {
            Err(FinancialError::InvalidPrice)
        } else {
            Ok(Self(Paise::new(value)))
        }
    }

    pub const fn paise(self) -> Paise {
        self.0
    }

    pub const fn get(self) -> i64 {
        self.0.get()
    }
}

/// A validated positive order quantity.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Quantity(u64);

impl Quantity {
    pub const fn try_new(value: u64) -> Result<Self, FinancialError> {
        if value == 0 {
            Err(FinancialError::ZeroQuantity)
        } else {
            Ok(Self(value))
        }
    }

    pub const fn get(self) -> u64 {
        self.0
    }

    pub fn checked_notional(
        price: PricePaise,
        quantity: Quantity,
    ) -> Result<Paise, FinancialError> {
        let notional = i128::from(price.get())
            .checked_mul(i128::from(quantity.get()))
            .ok_or(FinancialError::Overflow)?;
        let paise = i64::try_from(notional).map_err(|_| FinancialError::Overflow)?;
        Ok(Paise::new(paise))
    }
}

#[cfg(test)]
mod tests {
    use super::{ExecutionMode, FinancialError, Paise, PricePaise, Quantity};

    #[test]
    fn default_execution_mode_is_paper_only() {
        let mode = ExecutionMode::default();
        assert_eq!(mode, ExecutionMode::Paper);
        assert!(mode.is_paper_only());
    }

    #[test]
    fn paper_mode_cannot_represent_real_execution() {
        assert!(ExecutionMode::Paper.is_paper_only());
    }

    #[test]
    fn paise_addition_rejects_overflow() {
        assert_eq!(Paise::new(i64::MAX).checked_add(Paise::new(1)), None);
    }

    #[test]
    fn paise_subtraction_rejects_overflow() {
        assert_eq!(Paise::new(i64::MIN).checked_sub(Paise::new(1)), None);
    }

    #[test]
    fn price_must_be_positive() {
        assert_eq!(PricePaise::try_new(0), Err(FinancialError::InvalidPrice));
        assert_eq!(PricePaise::try_new(-1), Err(FinancialError::InvalidPrice));
        assert_eq!(PricePaise::try_new(12_345).unwrap().get(), 12_345);
    }

    #[test]
    fn quantity_must_be_positive() {
        assert_eq!(Quantity::try_new(0), Err(FinancialError::ZeroQuantity));
        assert_eq!(Quantity::try_new(25).unwrap().get(), 25);
    }

    #[test]
    fn notional_is_exact_integer_paise() {
        let price = PricePaise::try_new(12_345).unwrap();
        let quantity = Quantity::try_new(25).unwrap();
        assert_eq!(
            Quantity::checked_notional(price, quantity).unwrap(),
            Paise::new(308_625)
        );
    }

    #[test]
    fn notional_rejects_i64_overflow() {
        let price = PricePaise::try_new(i64::MAX).unwrap();
        let quantity = Quantity::try_new(2).unwrap();
        assert_eq!(
            Quantity::checked_notional(price, quantity),
            Err(FinancialError::Overflow)
        );
    }
}
