//! Checked chip arithmetic for pot-relative raise totals.

use rinnegan_game::Chips;
use thiserror::Error;

/// A positive, reduced rational fraction. Equivalent values have one encoding.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Fraction {
    numerator: u64,
    denominator: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Error)]
pub enum FractionError {
    #[error("fraction must have a positive numerator and denominator")]
    InvalidFraction,
    #[error("chip arithmetic overflow or underflow")]
    Arithmetic,
}

/// Exact components of a pot-relative raise.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RaiseAmounts {
    pub call: Chips,
    pub after_call: Chips,
    pub increment: Chips,
    pub raise_to: Chips,
    pub transfer: Chips,
}

impl Fraction {
    pub const HALF: Self = Self {
        numerator: 1,
        denominator: 2,
    };
    pub const THREE_QUARTERS: Self = Self {
        numerator: 3,
        denominator: 4,
    };
    pub const POT: Self = Self {
        numerator: 1,
        denominator: 1,
    };

    /// Reduce a positive fraction to its unique canonical representation.
    pub fn new(numerator: u64, denominator: u64) -> Result<Self, FractionError> {
        if numerator == 0 || denominator == 0 {
            return Err(FractionError::InvalidFraction);
        }
        let mut a = numerator;
        let mut b = denominator;
        while b != 0 {
            (a, b) = (b, a % b);
        }
        Ok(Self {
            numerator: numerator / a,
            denominator: denominator / a,
        })
    }

    pub const fn numerator(self) -> u64 {
        self.numerator
    }

    pub const fn denominator(self) -> u64 {
        self.denominator
    }

    /// Compute the target street payment, rounding the increment half up.
    pub fn raise_amounts(
        self,
        pot: Chips,
        paid: Chips,
        price: Chips,
    ) -> Result<RaiseAmounts, FractionError> {
        let arithmetic = FractionError::Arithmetic;
        let call = price.get().checked_sub(paid.get()).ok_or(arithmetic)?;
        let after_call = pot.get().checked_add(call).ok_or(arithmetic)?;
        let doubled = 2_u64
            .checked_mul(self.numerator)
            .and_then(|value| value.checked_mul(after_call))
            .ok_or(arithmetic)?;
        let increment = doubled.checked_add(self.denominator).ok_or(arithmetic)?
            / 2_u64.checked_mul(self.denominator).ok_or(arithmetic)?;
        let raise_to = paid
            .get()
            .checked_add(call)
            .and_then(|value| value.checked_add(increment))
            .ok_or(arithmetic)?;
        let transfer = raise_to.checked_sub(paid.get()).ok_or(arithmetic)?;
        // Chips stores u64 exactly, so these checked intermediates require no narrowing.
        Ok(RaiseAmounts {
            call: Chips::new(call),
            after_call: Chips::new(after_call),
            increment: Chips::new(increment),
            raise_to: Chips::new(raise_to),
            transfer: Chips::new(transfer),
        })
    }
}
