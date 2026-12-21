//! Independent frozen reference visits and exact weighted drift metrics.
use std::collections::BTreeMap;

use crate::{PathEdge, policy::LookupCategory, simulate::FrozenLineupVisit};

use super::*;

const MAGIC: &[u8] = b"RINNEGAN-DRIFT-PROBES-V1\0";
const NODE_CHARGE: usize = 1024;

#[derive(Clone, Debug, Serialize)]
pub struct ProbeReceipt {
    pub path: PathBuf,
    pub identity: RunIdentity,
    pub reference_boundary: u64,
    pub reference_policy_digest: String,
    pub seed: u64,
    pub first_block: u64,
    pub blocks: u64,
    pub unique_rows: u64,
    pub forced: [u64; 4],
    pub bytes: u64,
    pub checksum: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub retained_collection_bytes: Option<usize>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct ProbeHeader {
    identity: RunIdentity,
    boundary: u64,
    buckets: [u16; 3],
    policy_digest: [u8; 32],
    seed: u64,
    first_block: u64,
    blocks: u64,
    rows: u64,
    forced: [u64; 4],
}

impl ProbeHeader {
    fn write(self, writer: &mut impl Write) -> Result<(), DriftError> {
        writer.write_all(MAGIC)?;
        write_identity(writer, &self.identity)?;
        writer.write_all(&self.policy_digest)?;
        for count in [
            self.boundary,
            self.seed,
            self.first_block,
            self.blocks,
            self.rows,
        ] {
            write_u64(writer, count)?;
        }
        for count in self.forced {
            write_u64(writer, count)?;
        }
        for count in self.buckets {
            writer.write_all(&count.to_le_bytes())?;
        }
        Ok(())
    }

    fn read(reader: &mut impl Read) -> Result<Self, DriftError> {
        if read_array::<{ MAGIC.len() }>(reader)? != MAGIC {
            return Err(DriftError::Invalid("probe sidecar magic"));
        }
        let identity = read_identity(reader)?;
        let policy_digest = read_array(reader)?;
        let boundary = read_u64(reader)?;
        let seed = read_u64(reader)?;
        let first_block = read_u64(reader)?;
        let blocks = read_u64(reader)?;
        let rows = read_u64(reader)?;
        let forced = [
            read_u64(reader)?,
            read_u64(reader)?,
            read_u64(reader)?,
            read_u64(reader)?,
        ];
        let buckets = [
            u16::from_le_bytes(read_array(reader)?),
            u16::from_le_bytes(read_array(reader)?),
            u16::from_le_bytes(read_array(reader)?),
        ];
        if boundary > identity.stop_after_passes
            || blocks == 0
            || first_block.checked_add(blocks).is_none()
            || buckets.iter().any(|count| !(1..=256).contains(count))
        {
            return Err(DriftError::Invalid("probe identity or block bounds"));
        }
        Ok(Self {
            identity,
            boundary,
            buckets,
            policy_digest,
            seed,
            first_block,
            blocks,
            rows,
            forced,
        })
    }

    fn receipt(
        self,
        path: &Path,
        bytes: u64,
        hash: blake3::Hash,
        retained: Option<usize>,
    ) -> ProbeReceipt {
        ProbeReceipt {
            path: path.into(),
            identity: self.identity,
            reference_boundary: self.boundary,
            reference_policy_digest: blake3::Hash::from(self.policy_digest).to_hex().to_string(),
            seed: self.seed,
            first_block: self.first_block,
            blocks: self.blocks,
            unique_rows: self.rows,
            forced: self.forced,
            bytes,
            checksum: hash.to_hex().to_string(),
            retained_collection_bytes: retained,
        }
    }
}

struct Probe {
    actions: [Action; MAX_MENU_WIDTH],
    width: usize,
    category: LookupCategory,
    visits: u64,
}

impl Probe {
    fn actions(&self) -> &[Action] {
        &self.actions[..self.width]
    }
}

fn category_id(category: LookupCategory) -> Result<usize, DriftError> {
    Ok(match category {
        LookupCategory::Exact => 0,
        LookupCategory::UnseenHistory => 1,
        LookupCategory::UnseenBucket => 2,
        LookupCategory::Forced => 3,
        LookupCategory::UndefinedAverage => {
            return Err(DriftError::Invalid(
                "regret drift probes require current-policy coverage",
            ));
        }
    })
}

/// Accumulate focal-seat visit frequencies on a frozen f64 reference arm.
/// A conservative per-key map-node charge includes action storage and
/// allocator/node slack; key path capacity is charged separately. Collection
/// fails when the caller's independent analysis grant is exhausted.
pub struct ProbeCollector {
    header: ProbeHeader,
    entries: BTreeMap<DecisionKey, Probe>,
    charged: usize,
    budget: usize,
}

impl ProbeCollector {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        identity: RunIdentity,
        boundary: u64,
        buckets: [u16; 3],
        reference_policy_digest: &str,
        seed: u64,
        first_block: u64,
        blocks: u64,
        scratch_bytes: usize,
    ) -> Result<Self, DriftError> {
        let policy_digest = blake3::Hash::from_hex(reference_policy_digest)
            .map_err(|_| DriftError::Invalid("reference policy digest"))?;
        if scratch_bytes < FIXED_SCRATCH
            || blocks == 0
            || first_block.checked_add(blocks).is_none()
            || boundary > identity.stop_after_passes
            || buckets.iter().any(|count| !(1..=256).contains(count))
        {
            return Err(DriftError::Invalid(
                "probe collector identity, blocks or budget",
            ));
        }
        Ok(Self {
            header: ProbeHeader {
                identity,
                boundary,
                buckets,
                policy_digest: *policy_digest.as_bytes(),
                seed,
                first_block,
                blocks,
                rows: 0,
                forced: [0; 4],
            },
            entries: BTreeMap::new(),
            charged: FIXED_SCRATCH,
            budget: scratch_bytes,
        })
    }

    pub fn observe(&mut self, visit: &FrozenLineupVisit<'_>) -> Result<(), DriftError> {
        if visit.block < self.header.first_block
            || visit.block - self.header.first_block >= self.header.blocks
        {
            return Err(DriftError::Invalid("visit outside declared probe blocks"));
        }
        if visit.actor != visit.focal_seat {
            return Ok(());
        }
        let lookup = visit.lookup;
        if lookup.policy_digest
            != blake3::Hash::from(self.header.policy_digest)
                .to_hex()
                .as_str()
        {
            return Err(DriftError::Invalid("probe policy changed"));
        }
        if lookup.category == LookupCategory::Forced {
            let count = &mut self.header.forced[street_index(visit.street)];
            *count = count.checked_add(1).ok_or(DriftError::Capacity)?;
            return Ok(());
        }
        category_id(lookup.category)?;
        let key = lookup
            .key
            .as_ref()
            .ok_or(DriftError::Invalid("nonforced probe lacks semantic key"))?;
        crate::adapter::validate_key_with_buckets(
            key,
            RunLimits::default().max_path,
            self.header.buckets,
        )?;
        if key.actor != visit.actor
            || key.street != visit.street
            || !(2..=MAX_MENU_WIDTH).contains(&lookup.actions.len())
        {
            return Err(DriftError::Invalid("probe actor, street or layout"));
        }
        if let Some(record) = self.entries.get_mut(key) {
            if record.actions() != lookup.actions || record.category != lookup.category {
                return Err(DriftError::Invalid(
                    "frozen probe key changed layout or coverage",
                ));
            }
            record.visits = record.visits.checked_add(1).ok_or(DriftError::Capacity)?;
            return Ok(());
        }
        let charge = NODE_CHARGE
            .checked_add(
                key.path
                    .len()
                    .checked_mul(size_of::<PathEdge>())
                    .ok_or(DriftError::Capacity)?,
            )
            .ok_or(DriftError::Capacity)?;
        self.charged = self
            .charged
            .checked_add(charge)
            .filter(|charged| *charged <= self.budget)
            .ok_or(DriftError::Capacity)?;
        let mut actions = [Action::Fold; MAX_MENU_WIDTH];
        actions[..lookup.actions.len()].copy_from_slice(&lookup.actions);
        self.entries.insert(
            key.clone(),
            Probe {
                actions,
                width: lookup.actions.len(),
                category: lookup.category,
                visits: 1,
            },
        );
        Ok(())
    }

    pub fn publish(mut self, path: &Path, max_file_bytes: u64) -> Result<ProbeReceipt, DriftError> {
        self.header.rows = self.entries.len() as u64;
        let parent = path
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or_else(|| Path::new("."));
        let mut temporary = tempfile::NamedTempFile::new_in(parent)?;
        let checksum = {
            let mut writer = BoundedWriter {
                inner: BufWriter::with_capacity(BUFFER_BYTES, temporary.as_file_mut()),
                hasher: blake3::Hasher::new(),
                bytes: 0,
                maximum: max_file_bytes.checked_sub(32).ok_or(DriftError::Capacity)?,
            };
            self.header.write(&mut writer)?;
            for (key, probe) in self.entries {
                write_key(&mut writer, &key)?;
                write_actions(&mut writer, probe.actions())?;
                writer.write_all(&[category_id(probe.category)? as u8])?;
                write_u64(&mut writer, probe.visits)?;
            }
            let checksum = writer.hasher.finalize();
            writer.inner.write_all(checksum.as_bytes())?;
            writer.flush()?;
            checksum
        };
        temporary.as_file().sync_all()?;
        let bytes = temporary.as_file().metadata()?.len();
        let mut reader = ProbeReader::open(temporary.path())?;
        if reader.header != self.header {
            return Err(DriftError::Invalid("staged probe identity mismatch"));
        }
        while reader.next()?.is_some() {}
        if reader.finish()? != checksum {
            return Err(DriftError::Invalid("staged probe checksum mismatch"));
        }
        temporary
            .persist_noclobber(path)
            .map_err(|error| error.error)?;
        Ok(self
            .header
            .receipt(path, bytes, checksum, Some(self.charged)))
    }
}

struct ProbeReader {
    reader: HashReader<BufReader<File>>,
    header: ProbeHeader,
    remaining: u64,
    previous: Option<DecisionKey>,
    file_bytes: u64,
}

impl ProbeReader {
    fn open(path: &Path) -> Result<Self, DriftError> {
        let file = File::open(path)?;
        let metadata = file.metadata()?;
        if !metadata.is_file() {
            return Err(DriftError::Invalid("probe sidecar is not a regular file"));
        }
        let mut reader = HashReader {
            inner: BufReader::with_capacity(BUFFER_BYTES, file),
            hasher: blake3::Hasher::new(),
        };
        let header = ProbeHeader::read(&mut reader)?;
        if header.rows > metadata.len() / 34 {
            return Err(DriftError::Invalid("probe count exceeds file length"));
        }
        Ok(Self {
            reader,
            header,
            remaining: header.rows,
            previous: None,
            file_bytes: metadata.len(),
        })
    }

    fn next(&mut self) -> Result<Option<(DecisionKey, Probe)>, DriftError> {
        if self.remaining == 0 {
            return Ok(None);
        }
        let key =
            read_key_with_buckets(&mut self.reader, &RunLimits::default(), self.header.buckets)?;
        if self
            .previous
            .as_ref()
            .is_some_and(|previous| previous >= &key)
        {
            return Err(DriftError::Invalid("probe rows not strictly ordered"));
        }
        self.previous = Some(key.clone());
        let layout = read_actions(&mut self.reader)?;
        for (index, action) in layout.iter().enumerate() {
            if layout[..index].contains(action) {
                return Err(DriftError::Invalid("duplicate probe action"));
            }
        }
        let mut actions = [Action::Fold; MAX_MENU_WIDTH];
        actions[..layout.len()].copy_from_slice(&layout);
        let category = match read_array::<1>(&mut self.reader)?[0] {
            0 => LookupCategory::Exact,
            1 => LookupCategory::UnseenHistory,
            2 => LookupCategory::UnseenBucket,
            _ => return Err(DriftError::Invalid("probe lookup category")),
        };
        let visits = read_u64(&mut self.reader)?;
        if visits == 0 {
            return Err(DriftError::Invalid("empty probe weight"));
        }
        self.remaining -= 1;
        Ok(Some((
            key,
            Probe {
                actions,
                width: layout.len(),
                category,
                visits,
            },
        )))
    }

    fn finish(mut self) -> Result<blake3::Hash, DriftError> {
        if self.remaining != 0 {
            return Err(DriftError::Invalid("incomplete probe sidecar"));
        }
        let checksum = self.reader.hasher.finalize();
        if read_array::<32>(&mut self.reader.inner)? != *checksum.as_bytes()
            || self.reader.inner.read(&mut [0u8; 1])? != 0
        {
            return Err(DriftError::Invalid("probe checksum or length"));
        }
        Ok(checksum)
    }
}

fn same_history(a: &DecisionKey, b: &DecisionKey) -> bool {
    a.path == b.path && a.street == b.street && a.actor == b.actor
}

/// Canonical streaming lookup for keys from the independently sorted probe
/// file. Both neighboring keys are sufficient to classify a missing bucket.
struct ProbeLookup {
    category: LookupCategory,
    probabilities: Vec<f64>,
    regrets: Option<[f64; MAX_MENU_WIDTH]>,
}

struct Cursor {
    reader: SidecarReader,
    current: Option<SidecarRow>,
    previous: Option<SidecarRow>,
}

impl Cursor {
    fn open(path: &Path) -> Result<Self, DriftError> {
        let mut reader = SidecarReader::open(path)?;
        let current = reader.next()?;
        Ok(Self {
            reader,
            current,
            previous: None,
        })
    }

    fn lookup(&mut self, key: &DecisionKey, actions: &[Action]) -> Result<ProbeLookup, DriftError> {
        while self.current.as_ref().is_some_and(|row| row.key < *key) {
            self.previous = self.current.take();
            self.current = self.reader.next()?;
        }
        if let Some(row) = &self.current
            && row.key == *key
        {
            if row.actions != actions {
                return Err(DriftError::Invalid(
                    "probe and resident action layouts differ",
                ));
            }
            return Ok(ProbeLookup {
                category: LookupCategory::Exact,
                probabilities: rinnegan_cfr::full::regret_matching(&row.regrets[..actions.len()])?,
                regrets: Some(row.regrets),
            });
        }
        let mut category = LookupCategory::UnseenHistory;
        for neighbor in [self.current.as_ref(), self.previous.as_ref()]
            .into_iter()
            .flatten()
        {
            if same_history(key, &neighbor.key) {
                if neighbor.actions != actions {
                    return Err(DriftError::Invalid(
                        "probe and resident history action layouts differ",
                    ));
                }
                category = LookupCategory::UnseenBucket;
            }
        }
        Ok(ProbeLookup {
            category,
            probabilities: vec![1.0 / actions.len() as f64; actions.len()],
            regrets: None,
        })
    }

    fn finish(mut self) -> Result<blake3::Hash, DriftError> {
        while self.reader.next()?.is_some() {}
        self.reader.finish()
    }
}

#[derive(Debug, Serialize)]
pub struct WeightedDistribution {
    /// Number of sampled semantic rows (row/action pairs for action errors).
    pub unique_rows: usize,
    pub visits: u64,
    pub mean: f64,
    pub p50: f64,
    pub p95: f64,
    pub p99: f64,
    pub max: f64,
    pub equal_sample_mean: f64,
    pub equal_sample_p50: f64,
    pub equal_sample_p95: f64,
    pub equal_sample_p99: f64,
}

fn weighted_distribution(
    mut samples: Vec<(f64, u64)>,
) -> Result<Option<WeightedDistribution>, DriftError> {
    if samples.is_empty() {
        return Ok(None);
    }
    let visits = samples
        .iter()
        .try_fold(0u64, |sum, &(_, count)| sum.checked_add(count))
        .ok_or(DriftError::Capacity)?;
    let mut mean = 0.0;
    let mut cumulative = 0.0;
    let mut equal_mean = 0.0;
    for (index, &(value, weight)) in samples.iter().enumerate() {
        cumulative += weight as f64;
        mean += (value - mean) * (weight as f64 / cumulative);
        equal_mean += (value - equal_mean) / (index + 1) as f64;
    }
    samples.sort_unstable_by(|a, b| a.0.total_cmp(&b.0));
    let percentile = |p: u128| {
        let target = (u128::from(visits) * p).div_ceil(100);
        let mut cumulative = 0u128;
        for &(value, count) in &samples {
            cumulative += u128::from(count);
            if cumulative >= target {
                return value;
            }
        }
        unreachable!("nonzero visit weights")
    };
    let equal_percentile = |p: u128| {
        let rank = (samples.len() as u128 * p).div_ceil(100) as usize;
        samples[rank - 1].0
    };
    Ok(Some(WeightedDistribution {
        unique_rows: samples.len(),
        visits,
        mean,
        p50: percentile(50),
        p95: percentile(95),
        p99: percentile(99),
        max: samples.last().expect("nonempty").0,
        equal_sample_mean: equal_mean,
        equal_sample_p50: equal_percentile(50),
        equal_sample_p95: equal_percentile(95),
        equal_sample_p99: equal_percentile(99),
    }))
}

#[derive(Debug, Serialize)]
pub struct ProbeGroupReport {
    pub street: usize,
    pub action_width: Option<usize>,
    /// Frequency groups: 1, 2–7, 8–31, >=32 reference focal visits per key.
    pub visit_frequency_group: Option<usize>,
    /// Exact, unseen history, unseen bucket, forced counts by format.
    pub reference_coverage: [u64; 4],
    pub candidate_coverage: [u64; 4],
    pub matched_weighted_tv: Option<WeightedDistribution>,
    pub all_probe_weighted_tv: Option<WeightedDistribution>,
    pub matched_weighted_absolute_regret_action_error_chips: Option<WeightedDistribution>,
    pub all_probe_weighted_max_probability_error: Option<WeightedDistribution>,
    pub matched_weighted_signed_regret_mean_chips: Option<f64>,
    pub weighted_sign_transitions: [[u64; 3]; 3],
    pub weighted_support_lost: u64,
    pub weighted_support_gained: u64,
    pub weighted_reference_mass_on_lost_actions: f64,
    pub weighted_reference_uniform_only: u64,
    pub weighted_candidate_uniform_only: u64,
    pub weighted_both_uniform: u64,
    pub weighted_top_action_changes: u64,
    pub adequately_sampled: bool,
}

#[derive(Debug, Serialize)]
pub struct ProbeReport {
    pub source: ProbeReceipt,
    pub groups: Vec<ProbeGroupReport>,
}

#[derive(Default)]
struct ProbeGroup {
    reference: [u64; 4],
    candidate: [u64; 4],
    matched: Vec<(f64, u64)>,
    all: Vec<(f64, u64)>,
    absolute: Vec<(f64, u64)>,
    max_probability: Vec<(f64, u64)>,
    signs: [[u64; 3]; 3],
    lost: u64,
    gained: u64,
    lost_mass: f64,
    reference_uniform: u64,
    candidate_uniform: u64,
    both_uniform: u64,
    top_changes: u64,
    signed_mean: f64,
    signed_count: u64,
}

struct ProbeDifference {
    reference: LookupCategory,
    candidate: LookupCategory,
    weight: u64,
    width: usize,
    tv: f64,
    max_probability: f64,
    top_changed: bool,
    matched: Option<Differences>,
}

fn add_weight(target: &mut u64, count: u64, weight: u64) -> Result<(), DriftError> {
    let increment = count.checked_mul(weight).ok_or(DriftError::Capacity)?;
    *target = target.checked_add(increment).ok_or(DriftError::Capacity)?;
    Ok(())
}

impl ProbeGroup {
    fn record(&mut self, probe: &ProbeDifference, budget: &mut Budget) -> Result<(), DriftError> {
        let weight = probe.weight;
        add_weight(
            &mut self.reference[category_id(probe.reference)?],
            1,
            weight,
        )?;
        add_weight(
            &mut self.candidate[category_id(probe.candidate)?],
            1,
            weight,
        )?;
        add_weight(&mut self.top_changes, u64::from(probe.top_changed), weight)?;
        budget.push(&mut self.max_probability, (probe.max_probability, weight))?;
        if let Some(matched) = &probe.matched {
            budget.push(&mut self.matched, (probe.tv, weight))?;
            for (old, counts) in self.signs.iter_mut().zip(matched.signs) {
                for (count, value) in old.iter_mut().zip(counts) {
                    add_weight(count, value, weight)?;
                }
            }
            add_weight(&mut self.lost, matched.lost, weight)?;
            add_weight(&mut self.gained, matched.gained, weight)?;
            self.lost_mass += matched.lost_mass * weight as f64;
            match (matched.reference_uniform, matched.candidate_uniform) {
                (true, false) => add_weight(&mut self.reference_uniform, 1, weight)?,
                (false, true) => add_weight(&mut self.candidate_uniform, 1, weight)?,
                (true, true) => add_weight(&mut self.both_uniform, 1, weight)?,
                _ => {}
            }
            for &error in &matched.errors[..probe.width] {
                let old_count = self.signed_count;
                add_weight(&mut self.signed_count, 1, weight)?;
                let sum = self.signed_count as f64;
                self.signed_mean =
                    self.signed_mean * (old_count as f64 / sum) + error * (weight as f64 / sum);
                if !self.signed_mean.is_finite() {
                    return Err(DriftError::Invalid("nonfinite weighted regret error mean"));
                }
                budget.push(&mut self.absolute, (error.abs(), weight))?;
            }
        }
        budget.push(&mut self.all, (probe.tv, weight))
    }

    fn finish(
        self,
        street: usize,
        width: Option<usize>,
        frequency: Option<usize>,
    ) -> Result<ProbeGroupReport, DriftError> {
        let matched = weighted_distribution(self.matched)?;
        let adequately_sampled = matched
            .as_ref()
            .is_some_and(|stats| stats.unique_rows >= 1_000 && stats.visits >= 10_000);
        Ok(ProbeGroupReport {
            street,
            action_width: width,
            visit_frequency_group: frequency,
            reference_coverage: self.reference,
            candidate_coverage: self.candidate,
            adequately_sampled,
            matched_weighted_tv: matched,
            all_probe_weighted_tv: weighted_distribution(self.all)?,
            matched_weighted_absolute_regret_action_error_chips: weighted_distribution(
                self.absolute,
            )?,
            all_probe_weighted_max_probability_error: weighted_distribution(self.max_probability)?,
            matched_weighted_signed_regret_mean_chips: (self.signed_count != 0)
                .then_some(self.signed_mean),
            weighted_sign_transitions: self.signs,
            weighted_support_lost: self.lost,
            weighted_support_gained: self.gained,
            weighted_reference_mass_on_lost_actions: self.lost_mass,
            weighted_reference_uniform_only: self.reference_uniform,
            weighted_candidate_uniform_only: self.candidate_uniform,
            weighted_both_uniform: self.both_uniform,
            weighted_top_action_changes: self.top_changes,
        })
    }
}

/// Compare complete row domains and then independently generated probe keys.
/// The probe stream may contain unseen rows in either format; the comparison
/// uses uniform fallback and accounts for both miss classes explicitly.
pub fn compare_sidecars_weighted(
    reference: &Path,
    candidate: &Path,
    probes: &Path,
    scratch_bytes: usize,
) -> Result<DriftReport, DriftError> {
    let mut report = compare_sidecars(reference, candidate, scratch_bytes)?;
    let mut counts = [0; 4];
    for group in &report.by_street_and_width {
        if group.action_width.is_none() {
            counts[group.street] = group
                .coverage
                .intersection
                .checked_add(group.coverage.reference_only)
                .ok_or(DriftError::Capacity)?;
        }
    }
    let actual_digest =
        verified_reference_policy_digest(reference, &report.reference.checksum, counts)?;
    let mut budget = Budget::new(scratch_bytes)?;
    let mut a = Cursor::open(reference)?;
    let mut b = Cursor::open(candidate)?;
    let mut reader = ProbeReader::open(probes)?;
    let header = reader.header;
    if a.reader.header.format != RegretFormat::F64
        || header.identity != a.reader.header.identity
        || header.boundary != a.reader.header.next_pass
        || header.buckets != a.reader.header.buckets
    {
        return Err(DriftError::Invalid(
            "probe source does not identify reference sidecar",
        ));
    }
    if header.policy_digest != *actual_digest.as_bytes() {
        return Err(DriftError::Invalid(
            "probe source policy digest differs from reference sidecar policy",
        ));
    }
    // Per street: overall, four widths, four visit-frequency groups.
    let mut groups: [[ProbeGroup; 9]; 4] =
        std::array::from_fn(|_| std::array::from_fn(|_| ProbeGroup::default()));
    while let Some((key, probe)) = reader.next()? {
        let reference_lookup = a.lookup(&key, probe.actions())?;
        let candidate_lookup = b.lookup(&key, probe.actions())?;
        if probe.category != reference_lookup.category {
            return Err(DriftError::Invalid(
                "reference sidecar does not reproduce frozen probe lookup",
            ));
        }
        let p = &reference_lookup.probabilities;
        let q = &candidate_lookup.probabilities;
        let mut tv = 0.0;
        let mut max_probability: f64 = 0.0;
        for (&x, &y) in p.iter().zip(q) {
            let error = (x - y).abs();
            tv += error * 0.5;
            max_probability = max_probability.max(error);
        }
        let matched = match (reference_lookup.regrets, candidate_lookup.regrets) {
            (Some(reference), Some(candidate)) => Some(Differences::from_regrets(
                &reference[..probe.width],
                &candidate[..probe.width],
            )?),
            _ => None,
        };
        let difference = ProbeDifference {
            reference: reference_lookup.category,
            candidate: candidate_lookup.category,
            weight: probe.visits,
            width: probe.width,
            tv,
            max_probability,
            top_changed: top_action(p) != top_action(q),
            matched,
        };
        let frequency = match probe.visits {
            1 => 0,
            2..=7 => 1,
            8..=31 => 2,
            _ => 3,
        };
        let street = street_index(key.street);
        for group in [0, probe.width - 1, 5 + frequency] {
            groups[street][group].record(&difference, &mut budget)?;
        }
    }
    let bytes = reader.file_bytes;
    let checksum = reader.finish()?;
    // Ensure the two input sidecars were unchanged between comparison passes.
    if a.finish()?.to_hex().as_str() != report.reference.checksum
        || b.finish()?.to_hex().as_str() != report.candidate.checksum
    {
        return Err(DriftError::Invalid(
            "sidecar changed between comparison passes",
        ));
    }
    let mut summaries = Vec::with_capacity(36);
    for (street, group) in groups.into_iter().enumerate() {
        for (index, mut data) in group.into_iter().enumerate() {
            if index == 0 {
                data.reference[3] = header.forced[street];
                // The independent corpus has a fixed legal action layout.
                data.candidate[3] = header.forced[street];
            }
            summaries.push(data.finish(
                street,
                (1..=4).contains(&index).then_some(index + 1),
                (5..=8).contains(&index).then(|| index - 5),
            )?);
        }
    }
    report.reference_visit_weights_available = true;
    report.fixed_probe_corpus_available = true;
    report.analysis_peak_bytes = report.analysis_peak_bytes.max(budget.peak);
    report.probe = Some(ProbeReport {
        source: header.receipt(probes, bytes, checksum, None),
        groups: summaries,
    });
    Ok(report)
}
