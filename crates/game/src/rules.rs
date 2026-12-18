use std::fmt;

use serde::{Deserialize, Deserializer, Serialize, Serializer};
use thiserror::Error;

pub const SEAT_COUNT: usize = 6;
pub const RULES_SCHEMA: u32 = 1;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "UPPERCASE")]
pub enum Seat {
    Btn,
    Sb,
    Bb,
    Utg,
    Hj,
    Co,
}

impl Seat {
    pub const ORDER: [Self; SEAT_COUNT] =
        [Self::Btn, Self::Sb, Self::Bb, Self::Utg, Self::Hj, Self::Co];

    pub const fn index(self) -> usize {
        match self {
            Self::Btn => 0,
            Self::Sb => 1,
            Self::Bb => 2,
            Self::Utg => 3,
            Self::Hj => 4,
            Self::Co => 5,
        }
    }
}

impl fmt::Display for Seat {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(match self {
            Self::Btn => "BTN",
            Self::Sb => "SB",
            Self::Bb => "BB",
            Self::Utg => "UTG",
            Self::Hj => "HJ",
            Self::Co => "CO",
        })
    }
}

/// Nonnegative integer chip amount. Arithmetic is checked at accounting boundaries.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(transparent)]
pub struct Chips(u64);

impl Chips {
    pub const ZERO: Self = Self(0);

    pub const fn new(value: u64) -> Self {
        Self(value)
    }

    pub const fn get(self) -> u64 {
        self.0
    }

    pub(crate) fn checked_add(self, other: Self) -> Option<Self> {
        self.0.checked_add(other.0).map(Self)
    }

    pub(crate) fn checked_sub(self, other: Self) -> Option<Self> {
        self.0.checked_sub(other.0).map(Self)
    }
}

/// Raw wire input. Only validation can construct executable rules.
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct RawRules {
    pub schema: u32,
    pub id: String,
    pub seats: [Seat; SEAT_COUNT],
    pub stack_chips: u64,
    pub small_blind: u64,
    pub big_blind: u64,
    pub ante: u64,
    pub rake: u64,
}

impl RawRules {
    pub fn validate(self) -> Result<ValidatedRules, RulesError> {
        self.try_into()
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ValidatedRules {
    id: String,
    seats: [Seat; SEAT_COUNT],
    stack_chips: Chips,
    small_blind: Chips,
    big_blind: Chips,
    ante: Chips,
    rake: Chips,
    fingerprint: RulesFingerprint,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RulesFingerprint([u8; 32]);

impl RulesFingerprint {
    pub const fn as_bytes(&self) -> &[u8; 32] {
        &self.0
    }
}

impl fmt::Display for RulesFingerprint {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "{}", blake3::Hash::from_bytes(self.0).to_hex())
    }
}

impl Serialize for RulesFingerprint {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.collect_str(self)
    }
}

impl<'de> Deserialize<'de> for RulesFingerprint {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let hex = String::deserialize(deserializer)?;
        let hash = blake3::Hash::from_hex(&hex).map_err(serde::de::Error::custom)?;
        Ok(Self(*hash.as_bytes()))
    }
}

#[derive(Debug, PartialEq, Eq, Error)]
pub enum RulesError {
    #[error("unsupported rules schema {0}; expected {RULES_SCHEMA}")]
    Schema(u32),
    #[error("unsupported rules ID {0:?}; expected sixmax-v1")]
    Id(String),
    #[error("seat order must be BTN, SB, BB, UTG, HJ, CO")]
    SeatOrder,
    #[error("{field} must be {expected}, got {actual}")]
    Value {
        field: &'static str,
        expected: u64,
        actual: u64,
    },
}

impl TryFrom<RawRules> for ValidatedRules {
    type Error = RulesError;

    fn try_from(raw: RawRules) -> Result<Self, Self::Error> {
        if raw.schema != RULES_SCHEMA {
            return Err(RulesError::Schema(raw.schema));
        }
        if raw.id != "sixmax-v1" {
            return Err(RulesError::Id(raw.id));
        }
        if raw.seats != Seat::ORDER {
            return Err(RulesError::SeatOrder);
        }
        for (field, actual, expected) in [
            ("stack_chips", raw.stack_chips, 10_000),
            ("small_blind", raw.small_blind, 50),
            ("big_blind", raw.big_blind, 100),
            ("ante", raw.ante, 0),
            ("rake", raw.rake, 0),
        ] {
            if actual != expected {
                return Err(RulesError::Value {
                    field,
                    expected,
                    actual,
                });
            }
        }

        // All variable input is bounded by the validated rules ID. Canonical encoding
        // is versioned, length-prefixed for text, and uses fixed little-endian widths.
        let mut digest = blake3::Hasher::new();
        digest.update(b"rinnegan-rules-v1\0");
        digest.update(&raw.schema.to_le_bytes());
        digest.update(&(raw.id.len() as u64).to_le_bytes());
        digest.update(raw.id.as_bytes());
        for seat in raw.seats {
            digest.update(&(seat.index() as u64).to_le_bytes());
        }
        for amount in [
            raw.stack_chips,
            raw.small_blind,
            raw.big_blind,
            raw.ante,
            raw.rake,
        ] {
            digest.update(&amount.to_le_bytes());
        }

        Ok(Self {
            id: raw.id,
            seats: raw.seats,
            stack_chips: Chips::new(raw.stack_chips),
            small_blind: Chips::new(raw.small_blind),
            big_blind: Chips::new(raw.big_blind),
            ante: Chips::new(raw.ante),
            rake: Chips::new(raw.rake),
            fingerprint: RulesFingerprint(*digest.finalize().as_bytes()),
        })
    }
}

impl ValidatedRules {
    pub fn id(&self) -> &str {
        &self.id
    }

    pub const fn seats(&self) -> [Seat; SEAT_COUNT] {
        self.seats
    }

    pub const fn stack_chips(&self) -> u64 {
        self.stack_chips.get()
    }

    pub const fn small_blind(&self) -> u64 {
        self.small_blind.get()
    }

    pub const fn big_blind(&self) -> u64 {
        self.big_blind.get()
    }

    pub const fn ante(&self) -> u64 {
        self.ante.get()
    }

    pub const fn rake(&self) -> u64 {
        self.rake.get()
    }

    pub const fn fingerprint(&self) -> RulesFingerprint {
        self.fingerprint
    }
}
