//! Offline, bounded replay of already-reduced R1 epoch aggregates.
use super::*;
use rinnegan_store::{
    ActionToken, AggregateTrace, LogicalKey, ProbeStats, RegretFormat, RegretView, ResidentStore,
    Update,
};
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use std::io::BufWriter;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Epoch {
    first_pass: u64,
    next_pass: u64,
    generation: u64,
    records: Vec<AggregateTrace>,
}

#[derive(Serialize)]
struct ActionRecord<'a> {
    key: &'a LogicalKey,
    action: ActionToken,
    generation: u64,
    first_pass: u64,
    multiplicity: usize,
    prior_bits: u64,
    delta_bits: u64,
    candidate_bits: u64,
    next_bits: u64,
}

fn trace_error(error: impl ToString, boundary: Boundary) -> ResidentFailure {
    ResidentFailure::new("TRACE", 2, error, boundary)
}

fn vector_bytes<T>(values: &Vec<T>, boundary: Boundary) -> Result<usize, ResidentFailure> {
    values
        .capacity()
        .checked_mul(size_of::<T>())
        .ok_or_else(|| numeric(boundary))
}

fn row_bits(
    store: &ResidentStore,
    record: &AggregateTrace,
    boundary: Boundary,
) -> Result<Vec<u64>, ResidentFailure> {
    let view = store
        .read_typed(&record.key, &record.actions)
        .map_err(|error| ResidentFailure::store(error, boundary))?;
    Ok(match view {
        None => vec![0; record.actions.len()],
        Some(RegretView::F64(values)) => values.iter().map(|value| value.to_bits()).collect(),
        Some(RegretView::F32(values)) => values
            .iter()
            .map(|value| u64::from(value.to_bits()))
            .collect(),
        Some(RegretView::I32 { .. } | RegretView::DiscountedF64 { .. }) => {
            return Err(trace_error(
                "replay requires ordinary floating R1 regrets",
                boundary,
            ));
        }
    })
}

pub(crate) fn run(
    config_path: &Path,
    trace_directory: &Path,
    durable_pass: u64,
    output: &Path,
) -> Result<Value, ResidentFailure> {
    let started = Instant::now();
    let mut boundary = Boundary::default();
    let config = resident_training_config(config_path)
        .map_err(|error| ResidentFailure::config(error, boundary))?;
    let format = config.regret_format();
    let passes = config.spec.training.epoch_passes;
    if !config.is_r1()
        || config.learning_variant() != rinnegan_trainer::variant::LearningVariant::R1
        || !matches!(format, RegretFormat::F64 | RegretFormat::F32)
        || config.spec.training.diagnostic_source.is_some()
        || durable_pass == 0
        || !durable_pass.is_multiple_of(passes)
        || durable_pass > config.spec.training.stop_after_passes
    {
        return Err(invalid(
            "replay requires a floating R1 configuration and a whole durable epoch boundary",
            boundary,
        ));
    }
    let limits = make_limits(&config, &ResidentOptions::default(), boundary)?;
    let parent = output
        .parent()
        .filter(|path| !path.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    check_floor(parent, config.spec.storage.min_free_bytes, boundary)?;
    let mut peak = Peak::new(&config, boundary)?;
    peak.sample_host("before-replay-allocation", boundary)?;
    let namespace = namespace_with_buckets(config.identity, config.buckets())
        .map_err(|error| ResidentFailure::trainer(error, boundary))?;
    let mut store = ResidentStore::new_with_format(namespace, limits, format)
        .map_err(|error| ResidentFailure::store(error, boundary))?;

    // Names embed the first pass, and the fixed-width pass component makes
    // lexicographic replay ordering independent of filesystem enumeration.
    let mut files = Vec::new();
    let inventory_limit = (limits.ledger.merge / 1024).min(65_536);
    let mut path_bytes = 0usize;
    for entry in fs::read_dir(trace_directory).map_err(|error| io_failure(error, boundary))? {
        let entry = entry.map_err(|error| io_failure(error, boundary))?;
        let name = entry.file_name();
        let name = name
            .to_str()
            .ok_or_else(|| trace_error("non-UTF8 trace name", boundary))?;
        let Some(pass) = name
            .strip_prefix("pass-")
            .and_then(|name| name.strip_suffix(".json"))
            .and_then(|name| name.split_once('-'))
            .and_then(|(first, timestamp)| {
                (first.len() == 12
                    && timestamp.len() == 32
                    && timestamp.bytes().all(|byte| byte.is_ascii_digit()))
                .then(|| first.parse::<u64>().ok())
                .flatten()
            })
        else {
            continue;
        };
        if pass >= durable_pass {
            continue;
        }
        if !entry
            .file_type()
            .map_err(|error| io_failure(error, boundary))?
            .is_file()
            || files.len() == inventory_limit
        {
            return Err(trace_error(
                "trace inventory exceeds its bound or contains a non-file",
                boundary,
            ));
        }
        let path = entry.path();
        path_bytes = checked_sum(
            &[
                path_bytes,
                path.as_os_str()
                    .len()
                    .checked_mul(2)
                    .ok_or_else(|| numeric(boundary))?,
            ],
            boundary,
        )?;
        let next_capacity = (files.len() + 1)
            .checked_mul(size_of::<(u64, PathBuf)>())
            .ok_or_else(|| numeric(boundary))?;
        admit_category(
            "merge",
            checked_sum(&[path_bytes, next_capacity], boundary)?,
            limits.ledger.merge,
            boundary,
        )?;
        files
            .try_reserve_exact(1)
            .map_err(|_| ResidentFailure::store(StoreError::Allocation, boundary))?;
        files.push((pass, path));
    }
    files.sort_unstable();
    let inventory_bytes = checked_sum(&[vector_bytes(&files, boundary)?, path_bytes], boundary)?;
    admit_category("merge", inventory_bytes, limits.ledger.merge, boundary)?;

    let temp =
        tempfile::NamedTempFile::new_in(parent).map_err(|error| io_failure(error, boundary))?;
    let mut writer = BufWriter::new(temp);
    let mut previous = None;
    let mut action_count = 0u64;
    let mut duplicate_epochs = 0u64;
    let mut merge_peak = inventory_bytes;
    for (pass, path) in &files {
        boundary.attempted_pass = Some(*pass);
        peak.sample_host("replay-epoch", boundary)?;
        // Account for geometric read capacity, serde-owned data, cloned updates,
        // duplicate-key table, prior arrays and writer buffer before parsing.
        let file_limit =
            (limits.ledger.merge.saturating_sub(inventory_bytes + 8192) / 16).min(64 << 20);
        let contents = read_bounded(path, file_limit)
            .map_err(|error| ResidentFailure::config(error, boundary))?;
        let digest = blake3::hash(&contents);
        if let Some((prior_pass, prior_digest)) = previous
            && prior_pass == *pass
        {
            if prior_digest != digest {
                return Err(trace_error("conflicting duplicate epoch", boundary));
            }
            duplicate_epochs += 1;
            continue;
        }
        if *pass != boundary.committed {
            return Err(trace_error("gap in durable trace", boundary));
        }
        let input_bound = checked_sum(
            &[
                inventory_bytes,
                contents
                    .capacity()
                    .checked_mul(8)
                    .ok_or_else(|| numeric(boundary))?,
                8192,
            ],
            boundary,
        )?;
        admit_category("merge", input_bound, limits.ledger.merge, boundary)?;
        let epoch: Epoch =
            serde_json::from_slice(&contents).map_err(|error| trace_error(error, boundary))?;
        let generation = *pass / passes + 1;
        if epoch.first_pass != *pass
            || epoch.next_pass != *pass + passes
            || epoch.generation != generation
        {
            return Err(trace_error("trace generation or pass mismatch", boundary));
        }
        let output_allowance = (contents.len() as u64)
            .checked_mul(16)
            .and_then(|value| value.checked_add(config.spec.storage.min_free_bytes))
            .ok_or_else(|| numeric(boundary))?;
        check_floor(parent, output_allowance, boundary)?;
        let mut keys = HashSet::new();
        let mut rows = Vec::with_capacity(epoch.records.len());
        let mut priors = Vec::with_capacity(epoch.records.len());
        for record in &epoch.records {
            if record.generation != generation
                || record.next_pass != *pass
                || record.pass_count != passes
                || record.multiplicity == 0
                || record.actions.len() != record.aggregate_bits.len()
                || (!record.contribution_bits.is_empty()
                    && record.multiplicity.checked_mul(record.actions.len())
                        != Some(record.contribution_bits.len()))
                || !keys.insert(
                    serde_json::to_vec(&record.key)
                        .map_err(|error| trace_error(error, boundary))?,
                )
            {
                return Err(trace_error("invalid or duplicate reduced row", boundary));
            }
            priors.push(row_bits(&store, record, boundary)?);
            rows.push(Update {
                key: record.key.clone(),
                actions: record.actions.clone(),
                deltas: record
                    .aggregate_bits
                    .iter()
                    .map(|&bits| f64::from_bits(bits))
                    .collect(),
            });
        }
        let mut actual = checked_sum(
            &[
                inventory_bytes,
                contents.capacity(),
                8192,
                vector_bytes(&epoch.records, boundary)?,
                vector_bytes(&rows, boundary)?,
                vector_bytes(&priors, boundary)?,
                keys.capacity() * 2 * (size_of::<Vec<u8>>() + 1),
            ],
            boundary,
        )?;
        for ((record, row), prior) in epoch.records.iter().zip(&rows).zip(&priors) {
            actual = checked_sum(
                &[
                    actual,
                    vector_bytes(&record.key.path, boundary)?,
                    vector_bytes(&record.actions, boundary)?,
                    vector_bytes(&record.aggregate_bits, boundary)?,
                    vector_bytes(&record.contribution_bits, boundary)?,
                    vector_bytes(&row.key.path, boundary)?,
                    vector_bytes(&row.actions, boundary)?,
                    vector_bytes(&row.deltas, boundary)?,
                    vector_bytes(prior, boundary)?,
                ],
                boundary,
            )?;
        }
        for key in &keys {
            actual = checked_sum(&[actual, vector_bytes(key, boundary)?], boundary)?;
        }
        let prepared = store
            .prepare_epoch(
                &rows,
                generation - 1,
                *pass,
                passes,
                ProbeStats::default(),
                actual.max(input_bound),
            )
            .map_err(|error| ResidentFailure::store(error, boundary))?;
        store
            .commit(prepared)
            .map_err(|error| ResidentFailure::store(error, boundary))?;
        merge_peak = merge_peak.max(store.report_light().peak_merge);
        for (record, prior) in epoch.records.iter().zip(priors) {
            let next = row_bits(&store, record, boundary)?;
            for (index, &action) in record.actions.iter().enumerate() {
                let prior_bits = prior[index];
                let old = match format {
                    RegretFormat::F32 => f64::from(f32::from_bits(prior_bits as u32)),
                    RegretFormat::F64 => f64::from_bits(prior_bits),
                    RegretFormat::I32 { .. } | RegretFormat::DiscountedF64 => {
                        unreachable!("checked replay format")
                    }
                };
                let delta_bits = record.aggregate_bits[index];
                let candidate_bits = (old + f64::from_bits(delta_bits)).to_bits();
                serde_json::to_writer(
                    &mut writer,
                    &ActionRecord {
                        key: &record.key,
                        action,
                        generation,
                        first_pass: *pass,
                        multiplicity: record.multiplicity,
                        prior_bits,
                        delta_bits,
                        candidate_bits,
                        next_bits: next[index],
                    },
                )
                .map_err(|error| trace_error(error, boundary))?;
                writer
                    .write_all(b"\n")
                    .map_err(|error| io_failure(error, boundary))?;
                action_count = action_count
                    .checked_add(1)
                    .ok_or_else(|| numeric(boundary))?;
            }
        }
        boundary.committed = epoch.next_pass;
        previous = Some((*pass, digest));
    }
    if boundary.committed != durable_pass {
        return Err(trace_error(
            "trace does not reach durable boundary",
            boundary,
        ));
    }
    writer
        .flush()
        .map_err(|error| io_failure(error, boundary))?;
    let temp = writer
        .into_inner()
        .map_err(|error| io_failure(error.into_error(), boundary))?;
    temp.as_file()
        .sync_all()
        .map_err(|error| io_failure(error, boundary))?;
    check_floor(parent, config.spec.storage.min_free_bytes, boundary)?;
    peak.sample_host("after-replay", boundary)?;
    let report = store.report_light();
    let peak_charge = Ledger {
        cards: config.model.model_bytes(),
        merge: merge_peak,
        other: checked_sum(
            &[
                report.allocated.other,
                display_transient_allowance(limits.shard_count, boundary)?,
            ],
            boundary,
        )?,
        ..report.allocated
    };
    limits
        .ledger
        .check(peak_charge)
        .map_err(|error| ResidentFailure::store(error, boundary))?;
    let os_process_peak_bytes = process_peak().map_err(|error| io_failure(error, boundary))?;
    let host_monitor = peak
        .monitor
        .as_ref()
        .map(|monitor| monitor.receipt())
        .transpose()
        .map_err(|error| ResidentFailure::config(error, boundary))?;
    temp.persist_noclobber(output)
        .map_err(|error| io_failure(error.error, boundary))?;
    Ok(json!({
        "status": "ok", "format": config.spec.training.regret, "regret_format": format,
        "action_count": action_count, "next_pass": boundary.committed,
        "duplicate_epochs": duplicate_epochs, "store": report,
        "merge_peak_bytes": merge_peak, "output": output,
        "peak_category_charge": peak_charge, "qualification": config.spec.host,
        "os_process_peak_bytes": os_process_peak_bytes,
        "host_monitor": host_monitor, "host_end_sample": peak.host_sample,
        "elapsed_nanos": started.elapsed().as_nanos().to_string(),
    }))
}
