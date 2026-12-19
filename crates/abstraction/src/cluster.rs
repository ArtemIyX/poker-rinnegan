//! Stable Euclidean fitting for normalized postflop feature vectors.

use thiserror::Error;

pub const RESTARTS: usize = 3;
pub const MAX_ITERATIONS: usize = 50;
pub const CLUSTER_STREAM_VERSION: &str = "blake3-counter-rejection-v1";

#[derive(Debug, Error)]
pub enum ClusterError {
    #[error("invalid or inconsistent feature dimensions or values")]
    InvalidFeatures,
    #[error("bucket count {0} is unattainable")]
    Unattainable(usize),
}

#[derive(Clone, Debug)]
pub struct RestartTrace {
    pub seed: u64,
    pub objectives: Vec<f64>,
}

#[derive(Debug)]
pub struct Fit {
    pub centers: Vec<Vec<f64>>,
    pub objective: f64,
    pub seed: u64,
    pub traces: Vec<RestartTrace>,
}

/// Squared Euclidean distance, reduced in stored coordinate order.
pub fn squared_distance(left: &[f64], right: &[f64]) -> f64 {
    left.iter()
        .zip(right)
        .map(|(left, right)| (left - right).powi(2))
        .sum()
}

pub(crate) fn valid_vector(vector: &[f64], dimension: usize) -> bool {
    dimension != 0
        && vector.len() == dimension
        && vector.iter().all(|value| (0.0..=1.0).contains(value))
}

/// Closest and second-closest squared distances. Iteration order resolves ties
/// to the lowest center index. A one-center model has a zero distance gap.
pub(crate) fn nearest(vector: &[f64], centers: &[Vec<f64>]) -> (usize, f64, f64) {
    let mut best_index = 0;
    let mut best = f64::INFINITY;
    let mut second = f64::INFINITY;
    for (index, center) in centers.iter().enumerate() {
        let distance = squared_distance(vector, center);
        if distance < best {
            second = best;
            best = distance;
            best_index = index;
        } else if distance < second {
            second = distance;
        }
    }
    (
        best_index,
        best,
        if second.is_finite() { second } else { best },
    )
}

struct SeedStream {
    seed: u64,
    counter: u64,
}

impl SeedStream {
    fn bounded(&mut self, bound: usize) -> usize {
        let bound = bound as u64;
        let threshold = bound.wrapping_neg() % bound;
        loop {
            let mut hasher = blake3::Hasher::new();
            hasher.update(CLUSTER_STREAM_VERSION.as_bytes());
            hasher.update(&self.seed.to_le_bytes());
            hasher.update(&self.counter.to_le_bytes());
            self.counter = self.counter.wrapping_add(1);
            let digest = hasher.finalize();
            let mut bytes = [0; 8];
            bytes.copy_from_slice(&digest.as_bytes()[..8]);
            let draw = u64::from_le_bytes(bytes);
            if draw >= threshold {
                return (draw % bound) as usize;
            }
        }
    }
}

fn initial_centers(
    training: &[Vec<f64>],
    buckets: usize,
    seed: u64,
) -> Result<Vec<Vec<f64>>, ClusterError> {
    let mut order: Vec<_> = (0..training.len()).collect();
    let mut stream = SeedStream { seed, counter: 0 };
    let mut centers = Vec::with_capacity(buckets);
    // Stable partial Fisher-Yates order, keeping the first occurrence of each
    // distinct vector. Duplicates cannot initialize multiple centers.
    for index in 0..order.len() {
        let selected = index + stream.bounded(order.len() - index);
        order.swap(index, selected);
        let point = &training[order[index]];
        if !centers.contains(point) {
            centers.push(point.clone());
            if centers.len() == buckets {
                return Ok(centers);
            }
        }
    }
    Err(ClusterError::Unattainable(buckets))
}

fn iterate(
    training: &[Vec<f64>],
    centers: &[Vec<f64>],
    labels: &mut [usize],
    distances: &mut [f64],
    counts: &mut [usize],
) -> f64 {
    counts.fill(0);
    let mut objective = 0.0;
    for ((point, label), distance) in training.iter().zip(labels).zip(distances) {
        let (index, squared, _) = nearest(point, centers);
        *label = index;
        *distance = squared;
        counts[index] += 1;
        objective += squared;
    }
    objective
}

fn next_centers(
    training: &[Vec<f64>],
    labels: &mut [usize],
    distances: &[f64],
    counts: &mut [usize],
    dimension: usize,
) -> Result<Vec<Vec<f64>>, ClusterError> {
    // Split the point farthest from its assigned center out of a donor
    // containing two or more points. Lowest corpus index wins equal distances.
    for empty in 0..counts.len() {
        if counts[empty] == 0 {
            let mut farthest = None;
            let mut best = -1.0;
            for (index, &distance) in distances.iter().enumerate() {
                if counts[labels[index]] > 1 && distance > best {
                    farthest = Some(index);
                    best = distance;
                }
            }
            let index = farthest.ok_or(ClusterError::Unattainable(counts.len()))?;
            counts[labels[index]] -= 1;
            labels[index] = empty;
            counts[empty] += 1;
        }
    }

    let mut centers = vec![vec![0.0; dimension]; counts.len()];
    for (point, &label) in training.iter().zip(labels.iter()) {
        for (sum, &coordinate) in centers[label].iter_mut().zip(point) {
            *sum += coordinate;
        }
    }
    for (center, &count) in centers.iter_mut().zip(counts.iter()) {
        for coordinate in center {
            *coordinate /= count as f64;
        }
    }
    Ok(centers)
}

fn restart(
    training: &[Vec<f64>],
    buckets: usize,
    seed: u64,
) -> Result<(Vec<Vec<f64>>, f64, RestartTrace), ClusterError> {
    let mut centers = initial_centers(training, buckets, seed)?;
    let mut labels = vec![0; training.len()];
    let mut distances = vec![0.0; training.len()];
    let mut counts = vec![0; buckets];
    let mut trace = RestartTrace {
        seed,
        objectives: Vec::with_capacity(MAX_ITERATIONS),
    };
    // Initial centers are distinct actual points, hence occupy every cluster
    // under the nearest-center rule. Preserve the best valid candidate if an
    // empty-center repair at the iteration limit would leave an empty bucket.
    let mut best = None;
    for _ in 0..MAX_ITERATIONS {
        let objective = iterate(training, &centers, &mut labels, &mut distances, &mut counts);
        trace.objectives.push(objective);
        if !counts.contains(&0)
            && best
                .as_ref()
                .is_none_or(|(_, previous)| objective < *previous)
        {
            best = Some((centers.clone(), objective));
        }
        let updated = next_centers(
            training,
            &mut labels,
            &distances,
            &mut counts,
            training[0].len(),
        )?;
        if updated == centers {
            break;
        }
        centers = updated;
    }
    let (centers, objective) = best.ok_or(ClusterError::Unattainable(buckets))?;
    Ok((centers, objective, trace))
}

/// Fit using three deterministic restarts. Features have identity preprocessing:
/// histograms are already normalized and scalar equity is already in [0, 1].
pub fn fit(training: &[Vec<f64>], buckets: usize, seed: u64) -> Result<Fit, ClusterError> {
    let dimension = training.first().map_or(0, Vec::len);
    if training.is_empty()
        || training
            .iter()
            .any(|vector| !valid_vector(vector, dimension))
    {
        return Err(ClusterError::InvalidFeatures);
    }
    if buckets == 0 || buckets > training.len() {
        return Err(ClusterError::Unattainable(buckets));
    }

    let mut best = None;
    let mut traces = Vec::with_capacity(RESTARTS);
    for restart_index in 0..RESTARTS {
        let restart_seed = seed.wrapping_add(restart_index as u64);
        let (centers, objective, trace) = restart(training, buckets, restart_seed)?;
        traces.push(trace);
        if best.as_ref().is_none_or(|(_, previous, previous_seed)| {
            objective < *previous || (objective == *previous && restart_seed < *previous_seed)
        }) {
            best = Some((centers, objective, restart_seed));
        }
    }
    let (centers, objective, seed) = best.ok_or(ClusterError::Unattainable(buckets))?;
    Ok(Fit {
        centers,
        objective,
        seed,
        traces,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stable_ties_duplicates_and_dimensions() {
        let points = vec![vec![0.0], vec![0.0], vec![0.5], vec![1.0]];
        let model = fit(&points, 3, 17).expect("three distinct points");
        assert_eq!(model.objective, 0.0);
        assert_eq!(model.seed, 17);
        assert!(matches!(
            fit(&points, 4, 17),
            Err(ClusterError::Unattainable(4))
        ));
        assert!(matches!(
            fit(&[vec![0.0], vec![0.1, 0.2]], 2, 17),
            Err(ClusterError::InvalidFeatures)
        ));
        assert!(matches!(
            fit(&[vec![f64::NAN]], 1, 17),
            Err(ClusterError::InvalidFeatures)
        ));
        assert_eq!(nearest(&[0.5], &[vec![0.0], vec![1.0]]), (0, 0.25, 0.25));
    }

    #[test]
    fn empty_centers_split_farthest_donor_stably() {
        let points = vec![vec![0.0], vec![0.25], vec![0.75], vec![1.0]];
        let mut labels = vec![0; 4];
        let mut counts = vec![4, 0, 0];
        let distances = vec![0.25, 0.0625, 0.0625, 0.25];
        let updated =
            next_centers(&points, &mut labels, &distances, &mut counts, 1).expect("enough points");
        assert_eq!(labels, [1, 0, 0, 2]);
        assert_eq!(updated, [vec![0.5], vec![0.0], vec![1.0]]);
    }
}
