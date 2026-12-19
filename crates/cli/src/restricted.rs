//! Independent restricted sizing fixture. No production menu or card expansion.
use std::collections::BTreeMap;

use serde::Serialize;

use crate::counts::{Count, CountError};

const STACK: u128 = 10_000;
const SEATS: usize = 6;
const GIB: f64 = 1_073_741_824.0;

fn add(a: u128, b: u128) -> Result<u128, CountError> {
    a.checked_add(b).ok_or(CountError::Overflow)
}

fn mul(a: u128, b: u128) -> Result<u128, CountError> {
    a.checked_mul(b).ok_or(CountError::Overflow)
}

fn choose(n: usize, k: usize) -> Result<u128, CountError> {
    let mut result = 1;
    for i in 0..k {
        result = mul(result, (n - i) as u128)? / (i + 1) as u128;
    }
    Ok(result)
}

fn binary_slots(others: usize) -> Result<u128, CountError> {
    let leaves = 1_u128
        .checked_shl(others as u32)
        .ok_or(CountError::Overflow)?;
    mul(2, leaves - 1)
}

#[derive(Default)]
struct Fixture {
    memo: BTreeMap<(usize, usize, u128, u128), u128>,
}

impl Fixture {
    fn street(
        &mut self,
        round: usize,
        live: usize,
        pot: u128,
        stack: u128,
    ) -> Result<u128, CountError> {
        if round == 3 || live < 2 || stack == 0 {
            return Ok(0);
        }
        let key = (round, live, pot, stack);
        if let Some(&cached) = self.memo.get(&key) {
            return Ok(cached);
        }
        let mut bets = [pot.div_ceil(2), pot, stack];
        bets.sort_unstable();
        let mut legal_bets = [0; 3];
        let mut width = 0;
        for bet in bets {
            if bet <= stack && (width == 0 || legal_bets[width - 1] != bet) {
                legal_bets[width] = bet;
                width += 1;
            }
        }
        // Every possible first bettor has a check and each distinct size.
        // Exactly one history checks through to the next street.
        let mut slots = add(
            mul(live as u128, (width + 1) as u128)?,
            self.street(round + 1, live, pot, stack)?,
        )?;
        for bet in legal_bets.into_iter().take(width) {
            let response = self.respond(round, stack, live - 1, 1, add(pot, bet)?, bet)?;
            slots = add(slots, mul(live as u128, response)?)?;
        }
        self.memo.insert(key, slots);
        Ok(slots)
    }

    fn respond(
        &mut self,
        round: usize,
        stack: u128,
        remaining: usize,
        paid: usize,
        pot: u128,
        bet: u128,
    ) -> Result<u128, CountError> {
        if remaining == 0 {
            return self.street(round + 1, paid, pot, stack - bet);
        }
        let fold = self.respond(round, stack, remaining - 1, paid, pot, bet)?;
        let call = self.respond(round, stack, remaining - 1, paid + 1, add(pot, bet)?, bet)?;
        let mut slots = add(2, add(fold, call)?)?;
        let others = paid + remaining - 1;
        let raise_slots = add(1, binary_slots(others)?)?;
        if bet < stack {
            // Jam terminates further betting after all fold/call responses.
            slots = add(slots, raise_slots)?;
        }
        let raise_to = add(pot, mul(2, bet)?)?;
        if raise_to < stack {
            slots = add(slots, raise_slots)?;
            // Each subsequent subset of callers reaches an equal-stack state.
            // Count all subsets, grouped by the two payment classes.
            for a in 0..=paid {
                for b in 0..remaining {
                    let next_pot = add(
                        add(pot, raise_to)?,
                        add(mul(a as u128, raise_to - bet)?, mul(b as u128, raise_to)?)?,
                    )?;
                    let ways = mul(choose(paid, a)?, choose(remaining - 1, b)?)?;
                    let suffix = self.street(round + 1, 1 + a + b, next_pot, stack - raise_to)?;
                    slots = add(slots, mul(ways, suffix)?)?;
                }
            }
        }
        Ok(slots)
    }

    fn preflop(
        &mut self,
        paid: [Option<u128>; SEATS],
        queue: &[usize],
        target: u128,
        raises: usize,
        pot: u128,
        three_bet: bool,
    ) -> Result<u128, CountError> {
        let Some((&actor, rest)) = queue.split_first() else {
            return self.street(0, paid.iter().flatten().count(), pot, STACK - target);
        };
        let actor_paid = paid[actor].ok_or(CountError::Invariant("restricted inactive actor"))?;
        let call = target
            .checked_sub(actor_paid)
            .ok_or(CountError::Invariant("restricted target below paid"))?;
        let mut next_paid = paid;
        next_paid[actor] = Some(target);
        let mut slots =
            self.preflop(next_paid, rest, target, raises, add(pot, call)?, three_bet)?;
        if call > 0 {
            next_paid[actor] = None;
            slots = add(
                slots,
                self.preflop(next_paid, rest, target, raises, pot, three_bet)?,
            )?;
        }
        let sizes = if raises == 0 && actor != SEATS - 1 {
            [Some(250), Some(300)]
        } else if raises == 1 && three_bet {
            [Some(add(add(target, pot)?, call)?), None]
        } else {
            [None, None]
        };
        let mut next_queue = [0; SEATS - 1];
        let mut len = 0;
        for offset in 1..SEATS {
            let responder = (actor + offset) % SEATS;
            if paid[responder].is_some() {
                next_queue[len] = responder;
                len += 1;
            }
        }
        for size in sizes
            .into_iter()
            .flatten()
            .filter(|&size| size < STACK && len != 0)
        {
            next_paid[actor] = Some(size);
            let additional = size
                .checked_sub(actor_paid)
                .ok_or(CountError::Invariant("restricted raise below paid"))?;
            slots = add(
                slots,
                self.preflop(
                    next_paid,
                    &next_queue[..len],
                    size,
                    raises + 1,
                    add(pot, additional)?,
                    three_bet,
                )?,
            )?;
        }
        Ok(slots)
    }
}

#[derive(Debug, Serialize)]
pub struct RestrictedReport {
    pub status: &'static str,
    pub optional_three_bet: bool,
    pub action_pairs: Count,
    pub bytes_12_buckets_i32: Count,
    pub gib_12_buckets_i32: f64,
    pub bytes_50_buckets_i32: Count,
    pub gib_50_buckets_i32: f64,
    pub exclusions: &'static str,
}

/// Reproduce the two restricted cases with checked integer multiplicities.
pub fn restricted_reports() -> Result<Vec<RestrictedReport>, CountError> {
    let mut fixture = Fixture::default();
    let mut reports = Vec::with_capacity(2);
    for three_bet in [false, true] {
        let pairs = Count(fixture.preflop(
            [Some(0), Some(0), Some(0), Some(0), Some(50), Some(100)],
            &[0, 1, 2, 3, 4, 5],
            100,
            0,
            150,
            three_bet,
        )?);
        let bytes_12 = pairs.checked_mul(Count(12 * 4))?;
        let bytes_50 = pairs.checked_mul(Count(50 * 4))?;
        reports.push(RestrictedReport {
            status: "complete",
            optional_three_bet: three_bet,
            action_pairs: pairs,
            bytes_12_buckets_i32: bytes_12,
            gib_12_buckets_i32: bytes_12.0 as f64 / GIB,
            bytes_50_buckets_i32: bytes_50,
            gib_50_buckets_i32: bytes_50.0 as f64 / GIB,
            exclusions: "postflop action pairs only; no BB opens, preflop jams, four-bets or raises after one ordinary postflop re-raise; separate restricted sizes",
        });
    }
    Ok(reports)
}
