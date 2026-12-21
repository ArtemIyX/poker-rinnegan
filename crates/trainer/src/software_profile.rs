//! Supplemental opt-in worker profile. No global allocator hooks, no learning state,
//! and no code from this module in ordinary release builds.
use std::{cell::RefCell, time::Instant};

#[derive(Clone, Copy, Debug)]
pub(crate) enum Timer {
    Settlement,
    Terminal,
    DeltaEmission,
    DeltaLookup,
    ChunkConversion,
}

#[derive(Clone, Copy, Debug)]
pub(crate) enum Allocation {
    Path,
    ActionValues,
    ActionTokens,
    DeltaRows,
    ChunkPrefixes,
    ChunkVisits,
}

#[derive(Default, Debug)]
struct Growth {
    requests: u64,
    requested_bytes: u64,
    capacity_growth_bytes: u64,
}

#[derive(Default, Debug)]
struct Components {
    settlement_nanos: u64,
    terminal_nanos: u64,
    delta_emission_nanos: u64,
    delta_lookup_nanos: u64,
    chunk_conversion_nanos: u64,
    path: Growth,
    action_values: Growth,
    action_tokens: Growth,
    delta_rows: Growth,
    chunk_prefixes: Growth,
    chunk_visits: Growth,
}

thread_local! {
    static ACTIVE: RefCell<Option<Components>> = const { RefCell::new(None) };
}

/// Each successful chunk finishes its own thread-local record. An error or
/// panic discards partial telemetry before that OS thread runs another chunk.
pub(crate) struct Scope;

impl Scope {
    pub(crate) fn enter(enabled: bool) -> Self {
        ACTIVE.with(|active| {
            let _ = active.replace(enabled.then(Components::default));
        });
        Self
    }

    fn take(&self) -> Option<Components> {
        ACTIVE.with(|active| active.borrow_mut().take())
    }

    pub(crate) fn complete(self, first_pass: u64, chunk: usize, worker: usize) {
        if let Some(c) = self.take() {
            eprintln!(
                "WORKER_COMPONENTS {first_pass} {chunk} {worker} settlement_nanos={} terminal_nanos={} delta_emission_nanos={} delta_lookup_nanos={} chunk_conversion_nanos={} path_requests={} path_requested_bytes={} path_capacity_growth_bytes={} action_values_requests={} action_values_requested_bytes={} action_values_capacity_growth_bytes={} action_tokens_requests={} action_tokens_requested_bytes={} action_tokens_capacity_growth_bytes={} delta_rows_requests={} delta_rows_requested_bytes={} delta_rows_capacity_growth_bytes={} chunk_prefixes_requests={} chunk_prefixes_requested_bytes={} chunk_prefixes_capacity_growth_bytes={} chunk_visits_requests={} chunk_visits_requested_bytes={} chunk_visits_capacity_growth_bytes={}",
                c.settlement_nanos,
                c.terminal_nanos,
                c.delta_emission_nanos,
                c.delta_lookup_nanos,
                c.chunk_conversion_nanos,
                c.path.requests,
                c.path.requested_bytes,
                c.path.capacity_growth_bytes,
                c.action_values.requests,
                c.action_values.requested_bytes,
                c.action_values.capacity_growth_bytes,
                c.action_tokens.requests,
                c.action_tokens.requested_bytes,
                c.action_tokens.capacity_growth_bytes,
                c.delta_rows.requests,
                c.delta_rows.requested_bytes,
                c.delta_rows.capacity_growth_bytes,
                c.chunk_prefixes.requests,
                c.chunk_prefixes.requested_bytes,
                c.chunk_prefixes.capacity_growth_bytes,
                c.chunk_visits.requests,
                c.chunk_visits.requested_bytes,
                c.chunk_visits.capacity_growth_bytes,
            );
        }
    }
}

impl Drop for Scope {
    fn drop(&mut self) {
        ACTIVE.with(|active| {
            let _ = active.borrow_mut().take();
        });
    }
}

pub(crate) fn start() -> Option<Instant> {
    ACTIVE
        .with(|active| active.borrow().is_some())
        .then(Instant::now)
}

/// Record an elapsed subcomponent. Excluded time is independently measured
/// nested work, so it is counted only in its own component.
pub(crate) fn finish(started: Option<Instant>, timer: Timer, excluded_nanos: u64) -> u64 {
    let Some(started) = started else {
        return 0;
    };
    let elapsed = u64::try_from(started.elapsed().as_nanos()).unwrap_or(u64::MAX);
    let elapsed = elapsed.saturating_sub(excluded_nanos);
    ACTIVE.with(|active| {
        if let Some(profile) = active.borrow_mut().as_mut() {
            let field = match timer {
                Timer::Settlement => &mut profile.settlement_nanos,
                Timer::Terminal => &mut profile.terminal_nanos,
                Timer::DeltaEmission => &mut profile.delta_emission_nanos,
                Timer::DeltaLookup => &mut profile.delta_lookup_nanos,
                Timer::ChunkConversion => &mut profile.chunk_conversion_nanos,
            };
            *field = field.saturating_add(elapsed);
        }
    });
    elapsed
}

/// Count explicit capacity requests at instrumented sites. Returned capacity
/// growth is an owned-Vec accounting measurement, not an allocator call count.
/// Internal collections and allocation-free compiler optimizations remain
/// outside this telemetry.
pub(crate) fn growth<T>(site: Allocation, requested: usize, previous: usize, returned: usize) {
    if requested == 0 {
        return;
    }
    let bytes =
        |count: usize| u64::try_from(count.saturating_mul(size_of::<T>())).unwrap_or(u64::MAX);
    ACTIVE.with(|active| {
        if let Some(profile) = active.borrow_mut().as_mut() {
            let field = match site {
                Allocation::Path => &mut profile.path,
                Allocation::ActionValues => &mut profile.action_values,
                Allocation::ActionTokens => &mut profile.action_tokens,
                Allocation::DeltaRows => &mut profile.delta_rows,
                Allocation::ChunkPrefixes => &mut profile.chunk_prefixes,
                Allocation::ChunkVisits => &mut profile.chunk_visits,
            };
            field.requests = field.requests.saturating_add(1);
            field.requested_bytes = field.requested_bytes.saturating_add(bytes(requested));
            field.capacity_growth_bytes = field
                .capacity_growth_bytes
                .saturating_add(bytes(returned.saturating_sub(previous)));
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn supplemental_profile_is_scoped_and_excludes_nested_work() {
        let inactive = Scope::enter(false);
        assert!(start().is_none());
        growth::<u64>(Allocation::Path, 2, 0, 2);
        assert!(inactive.take().is_none());
        drop(inactive);

        let scope = Scope::enter(true);
        assert!(start().is_some());
        let delta = finish(
            Some(Instant::now() - Duration::from_millis(1)),
            Timer::DeltaEmission,
            1_000_000,
        );
        let lookup = finish(
            Some(Instant::now() - Duration::from_millis(1)),
            Timer::DeltaLookup,
            0,
        );
        growth::<u32>(Allocation::ChunkPrefixes, 1, 0, 4);
        growth::<u32>(Allocation::ChunkPrefixes, 1, 4, 8);
        let stats = scope.take().unwrap();
        assert_eq!(stats.delta_emission_nanos, delta);
        assert_eq!(stats.delta_lookup_nanos, lookup);
        assert!(lookup >= 1_000_000);
        assert_eq!(stats.chunk_prefixes.requests, 2);
        assert_eq!(stats.chunk_prefixes.requested_bytes, 8);
        assert_eq!(stats.chunk_prefixes.capacity_growth_bytes, 32);
        assert!(std::thread::spawn(|| start().is_none()).join().unwrap());
        drop(scope);
        assert!(start().is_none());
    }
}
