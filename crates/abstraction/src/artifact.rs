//! Deterministic fitted card models with content-addressed publication.

use std::{
    fs::{self, File},
    io::{self, Read, Write},
    mem::size_of,
    path::Path,
};

use rinnegan_game::Street;
use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::{
    CardInput,
    canonical::CARD_ENCODING_VERSION,
    cluster::{self, ClusterError, Fit},
    corpus::{self, CorpusError, CorpusSample, build_corpus},
    features::{self, FeatureError},
};

pub const ARTIFACT_SCHEMA: u32 = 1;
pub const DISTANCE_RULE: &str = "squared-euclidean-lowest-id-v1";
pub const PREPROCESSING: &str = "identity-normalized-features-v1";
pub const CENTER_ENCODING: &str = "ieee754-binary64-bits-json-v1";
const STREETS: [Street; 3] = [Street::Flop, Street::Turn, Street::River];
const SCRATCH_BYTES: usize = 64 * 1024;
const WORKER_STACK_BYTES: usize = 512 * 1024;
const MAX_MANIFEST_BYTES: usize = 256 * 1024;
const CONVERGENCE_SAMPLES: usize = 8;

#[derive(Clone, Copy, Debug)]
pub struct ArtifactSpec {
    pub seed: u64,
    pub buckets: [u16; 3],
    pub training_count: usize,
    pub held_out_count: usize,
    pub card_budget_bytes: usize,
}

#[derive(Debug, Error)]
pub enum ArtifactError {
    #[error(transparent)]
    Io(#[from] io::Error),
    #[error(transparent)]
    Json(#[from] serde_json::Error),
    #[error(transparent)]
    Corpus(#[from] CorpusError),
    #[error(transparent)]
    Feature(#[from] FeatureError),
    #[error(transparent)]
    Cluster(#[from] ClusterError),
    #[error("invalid artifact: {0}")]
    Invalid(&'static str),
    #[error("card memory budget exceeded")]
    Budget,
    #[error("card feature worker failed")]
    Worker,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Manifest {
    pub schema: u32,
    pub card_encoding_version: u8,
    pub feature_version: String,
    pub feature_definition: String,
    pub feature_digest: String,
    pub feature_stream_version: String,
    pub corpus_stream_version: String,
    pub corpus_weighting: String,
    pub cluster_stream_version: String,
    pub preprocessing: String,
    pub center_encoding: String,
    pub distance_rule: String,
    pub seed: u64,
    pub restarts: usize,
    pub max_iterations: usize,
    pub streets: [StreetManifest; 3],
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StreetManifest {
    pub street: Street,
    pub buckets: u16,
    pub dimension: usize,
    pub training_count: usize,
    pub held_out_count: usize,
    pub training_digest: String,
    pub held_out_digest: String,
    pub physical_draws: u64,
    pub held_out_assignment_digest: String,
    pub component: String,
    pub component_hash: String,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct CenterComponent {
    schema: u32,
    street: Street,
    centers_bits: Vec<Vec<u64>>,
    selected_seed: u64,
    training_objective: f64,
    traces: Vec<Trace>,
    training: Quality,
    held_out: Quality,
    convergence: Vec<Convergence>,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Trace {
    seed: u64,
    objectives: Vec<f64>,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Quality {
    occupancy: Vec<usize>,
    occupancy_quantiles: [usize; 5],
    empty_buckets: usize,
    mean_squared_distance: f64,
    mean_next_squared_distance: f64,
    mean_distance_gap: f64,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Convergence {
    canonical: Vec<u8>,
    squared_deviation: f64,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Assignment {
    pub bucket: u16,
    pub distance: f64,
    pub next_distance: f64,
}

#[derive(Debug)]
pub struct VerifiedArtifact {
    manifest: Manifest,
    identity: [u8; 32],
    centers: [Vec<Vec<f64>>; 3],
    model_bytes: usize,
}

impl ArtifactSpec {
    fn validate(self) -> Result<(), ArtifactError> {
        let total = self
            .training_count
            .checked_add(self.held_out_count)
            .filter(|&n| n <= corpus::MAX_CORPUS_SIZE)
            .ok_or(ArtifactError::Invalid("invalid sample count"))?;
        if self.training_count == 0
            || self.held_out_count == 0
            || self
                .buckets
                .iter()
                .any(|&k| k == 0 || usize::from(k) > self.training_count)
        {
            return Err(ArtifactError::Invalid("invalid sample or bucket count"));
        }
        // Conservative bound for one street: corpus hash table, feature vectors,
        // k-means scratch, candidate centers, component JSON, and staged model.
        let required = total
            .checked_mul(1024)
            .and_then(|n| n.checked_add(usize::from(*self.buckets.iter().max()?) * 4096))
            .and_then(|n| n.checked_add(MAX_MANIFEST_BYTES + 2 * SCRATCH_BYTES))
            .ok_or(ArtifactError::Budget)?;
        if required > self.card_budget_bytes {
            return Err(ArtifactError::Budget);
        }
        Ok(())
    }

    fn worker_count(self) -> usize {
        if self.training_count <= 128 {
            return 1;
        }
        let base = (self.training_count + self.held_out_count) * 1024
            + usize::from(*self.buckets.iter().max().expect("three streets")) * 4096
            + MAX_MANIFEST_BYTES
            + 2 * SCRATCH_BYTES;
        let remaining = self.card_budget_bytes - base;
        std::thread::available_parallelism()
            .map_or(1, std::num::NonZeroUsize::get)
            .min(16)
            .min(remaining / (WORKER_STACK_BYTES + SCRATCH_BYTES))
            .max(1)
    }
}

fn street_index(street: Street) -> Result<usize, ArtifactError> {
    match street {
        Street::Flop => Ok(0),
        Street::Turn => Ok(1),
        Street::River => Ok(2),
        Street::Preflop => Err(ArtifactError::Invalid("preflop has no fitted center")),
    }
}

fn digest(bytes: &[u8]) -> String {
    blake3::hash(bytes).to_hex().to_string()
}

fn valid_digest(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

pub fn assignment_digest(ids: &[u16]) -> String {
    let mut hash = blake3::Hasher::new();
    hash.update(b"rinnegan-assignment-v1\0");
    hash.update(&(ids.len() as u64).to_le_bytes());
    for id in ids {
        hash.update(&id.to_le_bytes());
    }
    hash.finalize().to_hex().to_string()
}

fn encode<T: Serialize>(value: &T) -> Result<Vec<u8>, ArtifactError> {
    let mut bytes = serde_json::to_vec(value)?;
    bytes.push(b'\n');
    Ok(bytes)
}

fn read_bounded(path: &Path, limit: usize) -> Result<Vec<u8>, ArtifactError> {
    let file = File::open(path)?;
    if file.metadata()?.len() > limit as u64 {
        return Err(ArtifactError::Budget);
    }
    let mut bytes = Vec::new();
    file.take(limit as u64 + 1).read_to_end(&mut bytes)?;
    if bytes.len() > limit {
        return Err(ArtifactError::Budget);
    }
    Ok(bytes)
}

fn component_limit(buckets: u16) -> usize {
    // Decimal encoding of each binary64 bit pattern fits in 20 digits.
    usize::from(buckets) * 1024 + 16 * 1024
}

fn valid_feature(street: Street, vector: &[f64]) -> bool {
    cluster::valid_vector(vector, features::dimension(street))
        && (street == Street::River || (vector.iter().sum::<f64>() - 1.0).abs() <= 1e-12)
}

fn finite_nonnegative(value: f64) -> bool {
    value.is_finite() && value >= 0.0
}

fn quantiles(occupancy: &[usize]) -> [usize; 5] {
    let mut sorted = occupancy.to_vec();
    sorted.sort_unstable();
    [0, 25, 50, 75, 100].map(|p| sorted[(sorted.len() - 1) * p / 100])
}

fn validate_quality(quality: &Quality, buckets: usize, samples: usize) -> bool {
    quality.occupancy.len() == buckets
        && quality
            .occupancy
            .iter()
            .try_fold(0usize, |total, &count| total.checked_add(count))
            == Some(samples)
        && quality.occupancy_quantiles == quantiles(&quality.occupancy)
        && quality.empty_buckets == quality.occupancy.iter().filter(|&&n| n == 0).count()
        && finite_nonnegative(quality.mean_squared_distance)
        && finite_nonnegative(quality.mean_next_squared_distance)
        && finite_nonnegative(quality.mean_distance_gap)
}

impl VerifiedArtifact {
    /// Validate every manifest field and referenced component before admitting lookup.
    pub fn load(path: &Path, spec: ArtifactSpec) -> Result<Self, ArtifactError> {
        spec.validate()?;
        let bytes = read_bounded(path, MAX_MANIFEST_BYTES)?;
        let manifest: Manifest = serde_json::from_slice(&bytes)?;
        let identity = *blake3::hash(&bytes).as_bytes();
        if manifest.schema != ARTIFACT_SCHEMA
            || manifest.card_encoding_version != CARD_ENCODING_VERSION
            || manifest.feature_version != features::FEATURE_VERSION
            || manifest.feature_definition != features::FEATURE_DEFINITION
            || manifest.feature_digest != features::feature_digest()
            || manifest.feature_stream_version != features::FEATURE_STREAM_VERSION
            || manifest.corpus_stream_version != corpus::CORPUS_STREAM_VERSION
            || manifest.corpus_weighting != corpus::CORPUS_WEIGHTING
            || manifest.cluster_stream_version != cluster::CLUSTER_STREAM_VERSION
            || manifest.preprocessing != PREPROCESSING
            || manifest.center_encoding != CENTER_ENCODING
            || manifest.distance_rule != DISTANCE_RULE
            || manifest.seed != spec.seed
            || manifest.restarts != cluster::RESTARTS
            || manifest.max_iterations != cluster::MAX_ITERATIONS
        {
            return Err(ArtifactError::Invalid(
                "manifest version, feature digest or profile mismatch",
            ));
        }
        let mut centers = [Vec::new(), Vec::new(), Vec::new()];
        let directory = path.parent().unwrap_or_else(|| Path::new("."));
        let mut model_bytes = bytes.len() * 4 + size_of::<Self>();
        for (index, row) in manifest.streets.iter().enumerate() {
            if row.street != STREETS[index]
                || row.buckets != spec.buckets[index]
                || row.dimension != features::dimension(row.street)
                || row.training_count != spec.training_count
                || row.held_out_count != spec.held_out_count
                || !(row.training_count + row.held_out_count
                    ..=(row.training_count + row.held_out_count) * 16)
                    .contains(&(usize::try_from(row.physical_draws).unwrap_or(usize::MAX)))
                || !valid_digest(&row.training_digest)
                || !valid_digest(&row.held_out_digest)
                || !valid_digest(&row.held_out_assignment_digest)
                || !valid_digest(&row.component_hash)
                || row.component != format!("centers-{}.json", row.component_hash)
            {
                return Err(ArtifactError::Invalid("street metadata mismatch"));
            }
            let corpus = build_corpus(
                row.street,
                spec.seed,
                row.training_count,
                row.held_out_count,
            )?;
            if corpus.training_digest != row.training_digest
                || corpus.held_out_digest != row.held_out_digest
                || corpus.physical_draws != row.physical_draws
            {
                return Err(ArtifactError::Invalid("corpus split digest mismatch"));
            }
            let component_bytes = read_bounded(
                &directory.join(&row.component),
                component_limit(row.buckets),
            )?;
            if digest(&component_bytes) != row.component_hash {
                return Err(ArtifactError::Invalid("center component hash mismatch"));
            }
            let component: CenterComponent = serde_json::from_slice(&component_bytes)?;
            let bucket_count = usize::from(row.buckets);
            if component.schema != ARTIFACT_SCHEMA
                || component.street != row.street
                || component.centers_bits.len() != bucket_count
                || !finite_nonnegative(component.training_objective)
                || component.traces.len() != cluster::RESTARTS
                || !component
                    .traces
                    .iter()
                    .any(|trace| trace.seed == component.selected_seed)
                || component.traces.iter().any(|trace| {
                    trace.objectives.is_empty()
                        || trace.objectives.len() > cluster::MAX_ITERATIONS
                        || trace
                            .objectives
                            .iter()
                            .any(|&bits| !finite_nonnegative(bits))
                })
                || !validate_quality(&component.training, bucket_count, row.training_count)
                || component.training.empty_buckets != 0
                || !validate_quality(&component.held_out, bucket_count, row.held_out_count)
                || component.convergence.len() != CONVERGENCE_SAMPLES.min(row.held_out_count)
                || component
                    .convergence
                    .iter()
                    .zip(&corpus.held_out)
                    .any(|(sample, expected)| {
                        !finite_nonnegative(sample.squared_deviation)
                            || sample.canonical != expected.key.as_bytes()
                    })
            {
                return Err(ArtifactError::Invalid("invalid center component metadata"));
            }
            for encoded in component.centers_bits {
                let center: Vec<_> = encoded.into_iter().map(f64::from_bits).collect();
                if !valid_feature(row.street, &center) {
                    return Err(ArtifactError::Invalid(
                        "invalid center dimensions or coordinates",
                    ));
                }
                model_bytes = model_bytes
                    .checked_add(center.capacity() * size_of::<f64>() + size_of::<Vec<f64>>())
                    .ok_or(ArtifactError::Budget)?;
                centers[index].push(center);
            }
        }
        if model_bytes
            .checked_add(SCRATCH_BYTES)
            .is_none_or(|n| n > spec.card_budget_bytes)
        {
            return Err(ArtifactError::Budget);
        }
        Ok(Self {
            manifest,
            identity,
            centers,
            model_bytes,
        })
    }

    pub fn manifest(&self) -> &Manifest {
        &self.manifest
    }
    pub fn identity(&self) -> [u8; 32] {
        self.identity
    }
    pub fn seed(&self) -> u64 {
        self.manifest.seed
    }
    pub fn model_bytes(&self) -> usize {
        self.model_bytes
    }
    pub fn scratch_bytes(&self) -> usize {
        SCRATCH_BYTES
    }

    pub fn assign_features(
        &self,
        street: Street,
        values: &[f64],
    ) -> Result<Assignment, ArtifactError> {
        let index = street_index(street)?;
        if !valid_feature(street, values) {
            return Err(ArtifactError::Invalid("invalid assignment feature"));
        }
        let (bucket, distance, next_distance) = cluster::nearest(values, &self.centers[index]);
        Ok(Assignment {
            bucket: bucket as u16,
            distance,
            next_distance,
        })
    }

    pub(crate) fn assign_profiled(
        &self,
        input: &CardInput,
    ) -> Result<(Assignment, u64, u64), ArtifactError> {
        if input.street() == Street::Preflop {
            return Ok((self.assign(input)?, 0, 0));
        }
        let start = std::time::Instant::now();
        let values = features::feature_input(input, self.seed())?;
        let feature = u64::try_from(start.elapsed().as_nanos()).unwrap_or(u64::MAX);
        let start = std::time::Instant::now();
        let assignment = self.assign_features(input.street(), &values)?;
        let center = u64::try_from(start.elapsed().as_nanos()).unwrap_or(u64::MAX);
        Ok((assignment, feature, center))
    }

    pub fn assign(&self, input: &CardInput) -> Result<Assignment, ArtifactError> {
        if input.street() == Street::Preflop {
            return Ok(Assignment {
                bucket: u16::from(input.preflop_class().id()),
                distance: 0.0,
                next_distance: 0.0,
            });
        }
        self.assign_features(
            input.street(),
            &features::feature_input(input, self.seed())?,
        )
    }
}

fn sample_features(
    samples: &[CorpusSample],
    spec: ArtifactSpec,
) -> Result<Vec<Vec<f64>>, ArtifactError> {
    let workers = spec.worker_count();
    if workers == 1 {
        return samples
            .iter()
            .map(|sample| Ok(features::feature(sample.key, spec.seed)?))
            .collect();
    }
    let chunk_size = samples.len().div_ceil(workers);
    std::thread::scope(|scope| {
        let handles = samples
            .chunks(chunk_size)
            .map(|chunk| {
                std::thread::Builder::new()
                    .stack_size(WORKER_STACK_BYTES)
                    .spawn_scoped(scope, move || {
                        chunk
                            .iter()
                            .map(|sample| features::feature(sample.key, spec.seed))
                            .collect::<Result<Vec<_>, _>>()
                    })
            })
            .collect::<Result<Vec<_>, _>>()?;
        let mut output = Vec::with_capacity(samples.len());
        for handle in handles {
            output.extend(handle.join().map_err(|_| ArtifactError::Worker)??);
        }
        Ok(output)
    })
}

fn quality(points: &[Vec<f64>], centers: &[Vec<f64>]) -> (Quality, Vec<u16>) {
    let mut occupancy = vec![0; centers.len()];
    let mut ids = Vec::with_capacity(points.len());
    let mut sum = 0.0;
    let mut competing = 0.0;
    let mut gap = 0.0;
    for point in points {
        let (index, squared, next) = cluster::nearest(point, centers);
        occupancy[index] += 1;
        ids.push(index as u16);
        sum += squared;
        competing += next;
        gap += next - squared;
    }
    let count = points.len() as f64;
    (
        Quality {
            occupancy_quantiles: quantiles(&occupancy),
            empty_buckets: occupancy.iter().filter(|&&n| n == 0).count(),
            occupancy,
            mean_squared_distance: sum / count,
            mean_next_squared_distance: competing / count,
            mean_distance_gap: gap / count,
        },
        ids,
    )
}

fn fit_street(
    street: Street,
    buckets: u16,
    spec: ArtifactSpec,
    staged: &Path,
) -> Result<StreetManifest, ArtifactError> {
    let corpus = build_corpus(street, spec.seed, spec.training_count, spec.held_out_count)?;
    let training = sample_features(&corpus.training, spec)?;
    let held_out = sample_features(&corpus.held_out, spec)?;
    let dimension = features::dimension(street);
    if training
        .iter()
        .chain(&held_out)
        .any(|vector| !valid_feature(street, vector))
    {
        return Err(ArtifactError::Invalid("invalid generated feature"));
    }
    // Domain-separate the cluster restart stream by street.
    let mut hash = blake3::Hasher::new();
    hash.update(b"rinnegan-clustering-seed-v1\0");
    hash.update(&spec.seed.to_le_bytes());
    hash.update(&[street.visible_count() as u8]);
    let seed = u64::from_le_bytes(
        hash.finalize().as_bytes()[..8]
            .try_into()
            .expect("eight bytes"),
    );
    let Fit {
        centers,
        objective,
        seed,
        traces,
    } = cluster::fit(&training, usize::from(buckets), seed)?;
    let (training_quality, _) = quality(&training, &centers);
    let (held_out_quality, ids) = quality(&held_out, &centers);
    let convergence = corpus
        .held_out
        .iter()
        .zip(&held_out)
        .take(CONVERGENCE_SAMPLES)
        .map(|(sample, values)| {
            let larger = features::feature_large(sample.key, spec.seed)?;
            if !valid_feature(street, &larger) {
                return Err(ArtifactError::Invalid("invalid large-sample feature"));
            }
            Ok(Convergence {
                canonical: sample.key.as_bytes().to_vec(),
                squared_deviation: cluster::squared_distance(values, &larger),
            })
        })
        .collect::<Result<Vec<_>, ArtifactError>>()?;
    let component = CenterComponent {
        schema: ARTIFACT_SCHEMA,
        street,
        centers_bits: centers
            .iter()
            .map(|center| center.iter().map(|x| x.to_bits()).collect())
            .collect(),
        selected_seed: seed,
        training_objective: objective,
        traces: traces
            .into_iter()
            .map(|trace| Trace {
                seed: trace.seed,
                objectives: trace.objectives,
            })
            .collect(),
        training: training_quality,
        held_out: held_out_quality,
        convergence,
    };
    let bytes = encode(&component)?;
    let component_hash = digest(&bytes);
    let component = format!("centers-{component_hash}.json");
    fs::write(staged.join(&component), &bytes)?;
    Ok(StreetManifest {
        street,
        buckets,
        dimension,
        training_count: spec.training_count,
        held_out_count: spec.held_out_count,
        training_digest: corpus.training_digest,
        held_out_digest: corpus.held_out_digest,
        physical_draws: corpus.physical_draws,
        held_out_assignment_digest: assignment_digest(&ids),
        component,
        component_hash,
    })
}

fn publish_component(source: &Path, destination: &Path, limit: usize) -> Result<(), ArtifactError> {
    let bytes = read_bounded(source, limit)?;
    let mut file =
        tempfile::NamedTempFile::new_in(destination.parent().unwrap_or_else(|| Path::new(".")))?;
    file.write_all(&bytes)?;
    file.as_file().sync_all()?;
    match file.persist_noclobber(destination) {
        Ok(_) => Ok(()),
        Err(error) if error.error.kind() == io::ErrorKind::AlreadyExists => {
            if read_bounded(destination, limit)? != bytes {
                return Err(ArtifactError::Invalid("immutable component hash mismatch"));
            }
            Ok(())
        }
        Err(error) => Err(error.error.into()),
    }
}

/// Fit in a disposable sibling directory, validate, then publish immutable
/// components before atomically replacing the manifest. Failed builds leave the
/// prior manifest and components readable.
pub fn build_artifact(path: &Path, spec: ArtifactSpec) -> Result<VerifiedArtifact, ArtifactError> {
    spec.validate()?;
    let parent = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    fs::create_dir_all(parent)?;
    let staged = tempfile::tempdir_in(parent)?;
    let streets = [
        fit_street(Street::Flop, spec.buckets[0], spec, staged.path())?,
        fit_street(Street::Turn, spec.buckets[1], spec, staged.path())?,
        fit_street(Street::River, spec.buckets[2], spec, staged.path())?,
    ];
    let manifest = Manifest {
        schema: ARTIFACT_SCHEMA,
        card_encoding_version: CARD_ENCODING_VERSION,
        feature_version: features::FEATURE_VERSION.into(),
        feature_definition: features::FEATURE_DEFINITION.into(),
        feature_digest: features::feature_digest(),
        feature_stream_version: features::FEATURE_STREAM_VERSION.into(),
        corpus_stream_version: corpus::CORPUS_STREAM_VERSION.into(),
        corpus_weighting: corpus::CORPUS_WEIGHTING.into(),
        cluster_stream_version: cluster::CLUSTER_STREAM_VERSION.into(),
        preprocessing: PREPROCESSING.into(),
        center_encoding: CENTER_ENCODING.into(),
        distance_rule: DISTANCE_RULE.into(),
        seed: spec.seed,
        restarts: cluster::RESTARTS,
        max_iterations: cluster::MAX_ITERATIONS,
        streets,
    };
    let manifest_bytes = encode(&manifest)?;
    let staged_manifest = staged.path().join("manifest.json");
    fs::write(&staged_manifest, &manifest_bytes)?;
    let model = VerifiedArtifact::load(&staged_manifest, spec)?;
    for street in &manifest.streets {
        publish_component(
            &staged.path().join(&street.component),
            &parent.join(&street.component),
            component_limit(street.buckets),
        )?;
    }
    let mut file = tempfile::NamedTempFile::new_in(parent)?;
    file.write_all(&manifest_bytes)?;
    file.as_file().sync_all()?;
    file.persist(path).map_err(|error| error.error)?;
    Ok(model)
}

#[cfg(test)]
mod tests {
    use super::*;

    const SPEC: ArtifactSpec = ArtifactSpec {
        seed: 17,
        buckets: [2; 3],
        training_count: 16,
        held_out_count: 4,
        card_budget_bytes: 8 * 1024 * 1024,
    };

    #[test]
    fn failed_publication_keeps_previous_model_readable() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("manifest.json");
        let previous = build_artifact(&path, SPEC).unwrap();
        let original_manifest = fs::read(&path).unwrap();

        let next_spec = ArtifactSpec { seed: 18, ..SPEC };
        let next_directory = tempfile::tempdir().unwrap();
        let next = build_artifact(&next_directory.path().join("manifest.json"), next_spec).unwrap();
        let component = &next.manifest().streets[1].component;
        // A conflicting immutable name is rejected even after earlier new
        // components have been published. The old manifest is still valid.
        fs::write(directory.path().join(component), b"conflicting component").unwrap();
        assert!(matches!(
            build_artifact(&path, next_spec),
            Err(ArtifactError::Invalid("immutable component hash mismatch"))
        ));
        assert_eq!(fs::read(&path).unwrap(), original_manifest);
        assert_eq!(
            VerifiedArtifact::load(&path, SPEC).unwrap().identity(),
            previous.identity()
        );

        fs::remove_file(
            directory
                .path()
                .join(&previous.manifest().streets[0].component),
        )
        .unwrap();
        assert!(matches!(
            VerifiedArtifact::load(&path, SPEC),
            Err(ArtifactError::Io(_))
        ));
    }
}
