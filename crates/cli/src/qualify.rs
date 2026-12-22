//! Independent qualification of the frozen release contract.

use rinnegan_arena::{
    Blueprint, ReaderLimits,
    bootstrap::{GroupUtility, analyze},
    lineup::GroupRecord,
    probes::CoverageAccumulator,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs::File,
    io::{BufRead, BufReader},
    path::Path,
};

use crate::{
    evidence::{
        EvidenceError, GIB, INITIAL_PASSES, Measurement, RecoveryDrill, Result, SCHEDULE_CEILING,
        TARGETS, is_digest, read_json, require,
    },
    verify::{VerifiedBundle, load},
};

const ARCHIVE_SCHEDULE: &str = "ad27c3452e2b0922151124ff1810a5f95ab133240cbf910d6d69bf6bb18c1eaf";

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Verdict {
    VerifiedFeasibility,
    Pending,
    Rejected,
    Unsupported,
}

#[derive(Clone, Debug, Serialize)]
pub struct Claim {
    pub verdict: Verdict,
    pub detail: String,
}

type Claims = BTreeMap<String, Claim>;

fn claim(claims: &mut Claims, id: &str, verdict: Verdict, detail: impl Into<String>) {
    claims.insert(
        id.to_owned(),
        Claim {
            verdict,
            detail: detail.into(),
        },
    );
}

fn measured(claims: &mut Claims, id: &str, detail: impl Into<String>) {
    claim(claims, id, Verdict::VerifiedFeasibility, detail);
}

fn number(value: &Value, pointer: &str) -> Result<u64> {
    value
        .pointer(pointer)
        .and_then(Value::as_u64)
        .ok_or_else(|| {
            EvidenceError::Invalid(format!("missing or invalid measured integer: {pointer}"))
        })
}

fn same(value: &Value, pointer: &str, expected: Value) -> Result<()> {
    require(
        value.pointer(pointer) == Some(&expected),
        format!("measured evidence mismatch: {pointer}"),
    )
}

fn close(value: &Value, pointer: &str, expected: f64) -> Result<()> {
    require(
        value
            .pointer(pointer)
            .and_then(Value::as_f64)
            .is_some_and(|actual| (actual - expected).abs() <= 1e-8),
        format!("measured statistical mismatch: {pointer}"),
    )
}

/// Compare recalculated reports structurally. Integer measurements and field
/// identities remain exact; independently serialized floats admit a bounded
/// rounding difference after arithmetic and JSON number round trips.
fn compare_measured(actual: &Value, expected: &Value, pointer: &str) -> Result<()> {
    match (actual, expected) {
        (Value::Object(actual), Value::Object(expected)) => {
            require(
                actual.len() == expected.len(),
                format!("measured field count mismatch: {pointer}"),
            )?;
            for (key, value) in expected {
                let child = format!("{pointer}/{key}");
                let observed = actual.get(key).ok_or_else(|| {
                    EvidenceError::Invalid(format!("missing measured field: {child}"))
                })?;
                compare_measured(observed, value, &child)?;
            }
        }
        (Value::Array(actual), Value::Array(expected)) => {
            require(
                actual.len() == expected.len(),
                format!("measured array length mismatch: {pointer}"),
            )?;
            for (index, (observed, value)) in actual.iter().zip(expected).enumerate() {
                compare_measured(observed, value, &format!("{pointer}/{index}"))?;
            }
        }
        (Value::Number(actual), Value::Number(expected))
            if actual.is_f64() && expected.is_f64() =>
        {
            let actual = actual.as_f64().expect("float");
            let expected = expected.as_f64().expect("float");
            require(
                (actual - expected).abs() <= 1e-12 * expected.abs().max(1.0),
                format!("measured floating-point mismatch: {pointer}"),
            )?;
        }
        _ => require(
            actual == expected,
            format!("measured evidence mismatch: {pointer}"),
        )?,
    }
    Ok(())
}

fn digest(value: &Value, pointer: &str) -> Result<()> {
    require(
        value
            .pointer(pointer)
            .and_then(Value::as_str)
            .is_some_and(is_digest),
        format!("missing measured digest: {pointer}"),
    )
}

fn command_receipt(command: &Value, expected: i64) -> Result<()> {
    same(command, "/exit", json!(expected))?;
    require(
        command["elapsed_seconds"]
            .as_f64()
            .is_some_and(|seconds| (0.0..=14_400.0).contains(&seconds)),
        "invalid or excessive command elapsed time",
    )?;
    Ok(())
}

fn enforce_environment(command: &Value) -> Result<()> {
    if command["job_verified"] == true {
        same(command, "/job_limit_bytes", json!(48 * GIB))?;
        let peak = number(command, "/peak_job_memory_bytes")?;
        require(
            peak > 0 && peak <= 48 * GIB,
            "missing or excessive enforced environment peak",
        )?;
    } else {
        require(
            command["job_limit_bytes"].is_null(),
            "inconsistent enforced environment receipt",
        )?;
    }
    Ok(())
}

fn verify_admission(bundle: &VerifiedBundle, doctor: &str, command: &str) -> Result<bool> {
    let report: Value = bundle.json(doctor)?;
    let command: Value = bundle.json(command)?;
    enforce_environment(&command)?;
    if report["code"] == "HOST_LIMIT" || report["status"] == "HOST_LIMIT" {
        command_receipt(&command, 3)?;
        return Ok(false);
    }
    command_receipt(&command, 0)?;
    same(&report, "/status", json!("ok"))?;
    same(&report, "/profile", json!("local12"))?;
    same(&report, "/seed", json!(17))?;
    same(&report, "/run_id", json!(bundle.manifest.identity.run_id))?;
    same(
        &report,
        "/learning_fingerprint",
        json!(bundle.manifest.identity.schedule),
    )?;
    same(
        &report,
        "/artifact/digest",
        json!(bundle.manifest.identity.model),
    )?;
    require(
        matches!(
            report["artifact"]["status"].as_str(),
            Some("verified" | "present-unverified")
        ),
        "doctor artifact identity is missing",
    )?;
    same(&report, "/game/rules", json!("sixmax-v1"))?;
    same(&report, "/menu", json!("M-small-v1"))?;
    same(&report, "/buckets", json!([12, 12, 12]))?;
    for (field, expected) in [
        ("variant", json!("R1")),
        ("regret", json!("f64")),
        ("policy", json!("current-v1")),
        ("workers", json!(16)),
        ("logical_chunk", json!(6)),
        ("epoch_passes", json!(96)),
        ("stop_after_passes", json!(SCHEDULE_CEILING)),
    ] {
        same(&report, &format!("/training/{field}"), expected)?;
    }
    for (field, expected) in [
        ("payload_slots", json!(79_421_440)),
        ("prefix_nodes", json!(45_105_152)),
        ("prefix_slots", json!(90_210_304)),
        ("slots_per_shard", json!(262_400)),
        ("action_layout", json!("occupied")),
        ("certified", json!(true)),
    ] {
        same(&report, &format!("/resident_geometry/{field}"), expected)?;
    }
    same(&report, "/storage/checkpoint_every_epochs", json!(250))?;
    same(&report, "/storage/keep_generations", json!(2))?;
    require(
        command["job_verified"] == true || number(&report, "/host/environment_bytes")? == 48 * GIB,
        "certified admission environment absent",
    )?;
    Ok(true)
}

fn boundary(value: &Value, passes: u64) -> Result<()> {
    same(value, "/status", json!("ok"))?;
    for field in ["next_pass", "last_committed_pass", "last_durable_pass"] {
        same(value, &format!("/{field}"), json!(passes))?;
    }
    same(value, "/seat_passes", json!([passes / 6; 6].to_vec()))?;
    same(value, "/potential_lost_passes", json!(0))?;
    digest(value, "/logical_digest")?;
    Ok(())
}

fn lines(path: &Path) -> Result<impl Iterator<Item = Result<Value>>> {
    let file =
        File::open(path).map_err(|error| EvidenceError::Io(path.display().to_string(), error))?;
    let label = path.display().to_string();
    Ok(BufReader::new(file).lines().map(move |line| {
        let line = line.map_err(|error| EvidenceError::Io(label.clone(), error))?;
        require(
            line.len() <= 16 * 1024 * 1024,
            format!("oversized JSONL row: {label}"),
        )?;
        serde_json::from_str(&line).map_err(|error| EvidenceError::Json(label.clone(), error))
    }))
}

struct Training {
    start: u64,
    end: u64,
    seconds: f64,
    writes: u64,
}

fn generation_evidence(bundle: &VerifiedBundle, directory: &str, event: &Value) -> Result<()> {
    use rinnegan_store::codec::{Manifest, read_manifest, verify_integrity};
    let generation = number(event, "/receipt/identity/generation")?;
    let passes = number(event, "/next_pass")?;
    let name = format!("{directory}/generation-receipt-{generation:06}.json");
    let receipt: Value = bundle.json(&name)?;
    same(&receipt, "/schema", json!("resident-generation-receipt-v1"))?;
    same(&receipt, "/identity", event["receipt"]["identity"].clone())?;
    same(&receipt, "/manifest/next_pass", json!(passes))?;
    same(&receipt, "/manifest/generation", json!(generation))?;
    same(
        &receipt,
        "/manifest/logical_digest",
        event["logical_digest"].clone(),
    )?;
    same(&receipt, "/store/next_pass", json!(passes))?;
    same(&receipt, "/store/generation", json!(passes / 96))?;
    let manifest: Manifest =
        serde_json::from_value(receipt["manifest"].clone()).map_err(|error| {
            EvidenceError::Invalid(format!("immutable generation manifest: {error}"))
        })?;
    manifest.validate().map_err(|error| {
        EvidenceError::Invalid(format!("immutable generation manifest: {error}"))
    })?;
    let mut bytes = serde_json::to_vec(&manifest).expect("serializable checkpoint manifest");
    bytes.push(b'\n');
    require(
        receipt["identity"]["manifest_digest"] == blake3::hash(&bytes).to_hex().as_str(),
        "immutable generation manifest digest mismatch",
    )?;
    if let Some(parent) = &manifest.parent {
        let previous: Value = bundle.json(&format!(
            "{directory}/generation-receipt-{:06}.json",
            parent.generation
        ))?;
        same(
            &previous,
            "/identity/manifest_digest",
            json!(parent.manifest_digest),
        )?;
        require(
            number(&previous, "/manifest/next_pass")? < passes,
            "checkpoint generation lineage not increasing",
        )?;
    } else {
        require(generation == 1, "missing immutable generation parent")?;
    }
    require(
        number(&receipt, "/free_before")? >= 50 * GIB,
        "checkpoint used disk below frozen floor",
    )?;
    require(
        number(&receipt, "/bytes_written")? > 0,
        "missing checkpoint write measurement",
    )?;
    let streets = receipt["street_measurements"].as_array().ok_or_else(|| {
        EvidenceError::Invalid("per-street generation measurement missing".into())
    })?;
    require(streets.len() == 4, "invalid street measurement cardinality")?;
    let (mut rows, mut prefixes, mut slots) = (0u64, 0u64, 0u64);
    for street in streets {
        let street_rows = number(street, "/rows")?;
        let widths = street["action_widths"]
            .as_array()
            .ok_or_else(|| EvidenceError::Invalid("street action widths missing".into()))?;
        require(widths.len() == 6, "invalid action width histogram")?;
        let mut counted = 0u64;
        for (width, count) in widths.iter().enumerate() {
            let count = count
                .as_u64()
                .ok_or_else(|| EvidenceError::Invalid("invalid action width count".into()))?;
            require(count <= 79_421_440, "action width count exceeds capacity")?;
            counted += count;
            slots += count * width as u64;
        }
        require(
            street_rows == counted && widths[0] == 0 && widths[1] == 0,
            "street row/width reconciliation failed",
        )?;
        rows += street_rows;
        let count = number(street, "/prefixes")?;
        require(count <= 45_105_152, "street prefix count exceeds capacity")?;
        prefixes += count;
    }
    same(&receipt, "/store/rows", json!(rows))?;
    same(&receipt, "/store/prefix_count", json!(prefixes))?;
    same(&receipt, "/store/payload_slots", json!(slots))?;
    require(
        rows <= 256 * 209_920 && prefixes <= 45_105_152 && slots <= 79_421_440,
        "generation exceeds certified geometry",
    )?;
    let occupancy = receipt["store"]["occupancy"]
        .as_array()
        .ok_or_else(|| EvidenceError::Invalid("generation shard occupancy missing".into()))?;
    require(occupancy.len() == 256, "invalid shard count")?;
    let mut shard_rows = 0u64;
    for shard in occupancy {
        let occupied = shard
            .as_u64()
            .ok_or_else(|| EvidenceError::Invalid("invalid shard occupancy".into()))?;
        require(
            occupied <= 209_920,
            "generation shard exceeds 80% load limit",
        )?;
        shard_rows += occupied;
    }
    require(
        shard_rows == rows,
        "generation row and shard occupancy mismatch",
    )?;
    // The final retained pair includes all actual payloads. Validate retained
    // native generations directly; historical generations have immutable
    // pre-retention receipts with their exact checked segment identities.
    let native_path = format!("{directory}/checkpoints/gen-{generation:06}/manifest.json");
    if bundle.identity(&native_path).is_ok() {
        let path = bundle.file(&native_path)?;
        let directory = path.parent().expect("manifest directory");
        let (actual, digest) = read_manifest(directory)
            .map_err(|error| EvidenceError::Invalid(format!("retained generation: {error}")))?;
        require(
            receipt["identity"]["manifest_digest"] == digest,
            "retained generation digest differs from immutable receipt",
        )?;
        verify_integrity(directory, &actual).map_err(|error| {
            EvidenceError::Invalid(format!("retained generation checksum: {error}"))
        })?;
    }
    Ok(())
}

fn retained_boundary(bundle: &VerifiedBundle, directory: &str, passes: u64) -> Result<()> {
    use rinnegan_store::codec::read_manifest;
    let pointer = bundle.file(&format!("{directory}/checkpoints/CURRENT"))?;
    let text = std::fs::read_to_string(pointer)
        .map_err(|error| EvidenceError::Io("retained CURRENT".into(), error))?;
    let lines: Vec<_> = text.lines().collect();
    require(
        lines.len() == 3 && lines[0] == "resident-current-v1" && is_digest(lines[2]),
        "retained checkpoint pointer invalid",
    )?;
    let current = bundle.file(&format!(
        "{directory}/checkpoints/{}/manifest.json",
        lines[1]
    ))?;
    let (manifest, digest) = read_manifest(current.parent().expect("manifest directory"))
        .map_err(|error| EvidenceError::Invalid(format!("retained checkpoint: {error}")))?;
    require(
        manifest.next_pass == passes && digest == lines[2],
        "retained final checkpoint boundary or identity mismatch",
    )?;
    let parent = manifest
        .parent
        .ok_or_else(|| EvidenceError::Invalid("retained predecessor generation missing".into()))?;
    let previous = bundle.file(&format!(
        "{directory}/checkpoints/gen-{:06}/manifest.json",
        parent.generation
    ))?;
    let (previous, previous_digest) = read_manifest(previous.parent().expect("manifest directory"))
        .map_err(|error| {
            EvidenceError::Invalid(format!("retained previous checkpoint: {error}"))
        })?;
    require(
        previous_digest == parent.manifest_digest && previous.next_pass < passes,
        "retained checkpoint pair has incompatible ancestry",
    )?;
    if passes == INITIAL_PASSES {
        require(
            previous.next_pass == 96_000,
            "control final pair does not preserve the 96,000-pass predecessor",
        )?;
    }
    require(
        bundle
            .files_under(&format!("{directory}/checkpoints"))
            .filter(|file| file.path.ends_with("/manifest.json"))
            .count()
            == 2,
        "retained checkpoint inventory must contain exactly two eligible generations",
    )?;
    Ok(())
}

fn validate_training(
    bundle: &VerifiedBundle,
    state: &str,
    command: &str,
    events: &str,
    telemetry: &str,
) -> Result<Training> {
    let state: Value = bundle.json(state)?;
    let command: Value = bundle.json(command)?;
    command_receipt(&command, 0)?;
    enforce_environment(&command)?;
    let end = number(&state, "/last_durable_pass")?;
    require(
        end > 0 && end <= SCHEDULE_CEILING && end.is_multiple_of(96),
        "invalid training boundary",
    )?;
    boundary(&state, end)?;
    let passes = number(&state, "/passes_this_invocation")?;
    require(
        passes > 0 && passes <= end && passes.is_multiple_of(96),
        "invalid committed invocation size",
    )?;
    let start = end - passes;
    require(
        (start == 0 && end == INITIAL_PASSES) || (start >= INITIAL_PASSES && passes <= 24_000),
        "training segment violates frozen control or extension limit",
    )?;
    for field in ["missing_passes", "duplicate_passes", "dropped_updates"] {
        same(&state, &format!("/{field}"), json!(0))?;
    }
    same(&state, "/certified_profile", json!(true))?;
    same(
        &state,
        "/learning_fingerprint",
        json!(bundle.manifest.identity.schedule),
    )?;
    same(&state, "/worker_variant", json!("W0"))?;
    same(&state, "/configured_workers", json!(16))?;
    same(&state, "/checkpoint_every_epochs", json!(250))?;
    same(&state, "/host_monitor/failure", Value::Null)?;
    same(
        &state,
        "/host_monitor/first/environment_cap_bytes",
        json!(48 * GIB),
    )?;
    let peak = number(&state, "/host_monitor/maximum_environment_charge_bytes")?;
    require(
        peak > 0 && peak <= 48 * GIB,
        "missing or excessive trainer environment peak",
    )?;
    let mut total = 0u64;
    for (category, limit) in [
        ("payload", 16),
        ("index", 10),
        ("history", 4),
        ("average", 2),
        ("cards", 2),
        ("workers", 2),
        ("merge", 2),
        ("other", 2),
    ] {
        let charge = number(&state, &format!("/peak_category_charge/{category}"))?;
        require(
            charge <= limit * GIB,
            format!("category budget exceeded: {category}"),
        )?;
        total += charge;
    }
    require(total <= 40 * GIB, "internal memory budget exceeded")?;
    let mut boundaries = Vec::new();
    for event in lines(&bundle.file(events)?)? {
        let event = event?;
        if event["event"] != "checkpoint" {
            continue;
        }
        let next = number(&event, "/next_pass")?;
        if next <= start {
            continue;
        }
        same(&event, "/last_durable_pass", json!(next))?;
        same(&event, "/trainer_generation", json!(next / 96))?;
        digest(&event, "/logical_digest")?;
        digest(&event, "/receipt/identity/manifest_digest")?;
        let directory = if start == 0 {
            "candidate/final-pair"
        } else {
            "candidate/highest-verified-run"
        };
        generation_evidence(bundle, directory, &event)?;
        if next == end {
            same(&event, "/logical_digest", state["logical_digest"].clone())?;
        }
        boundaries.push(next);
    }
    if start == 0 {
        require(
            boundaries == [24_000, 48_000, 72_000, 96_000, INITIAL_PASSES],
            "missing, duplicate or wrong control checkpoint boundaries",
        )?;
    } else {
        require(
            boundaries.last() == Some(&end) && boundaries.windows(2).all(|pair| pair[0] < pair[1]),
            "missing or unordered extension checkpoint receipts",
        )?;
        same(&state, "/forecast/admitted", json!(true))?;
    }
    let mut last_time = 0;
    let mut sampled_peak = 0;
    let mut sampled_writes = 0;
    let mut process = None;
    for row in lines(&bundle.file(telemetry)?)? {
        let row = row?;
        let sample = &row["sample"];
        let timestamp = number(sample, "/unix_millis")?;
        require(timestamp >= last_time, "unordered telemetry timestamps")?;
        last_time = timestamp;
        let id = number(sample, "/process_id")?;
        require(
            process.is_none_or(|old| old == id),
            "cross-process telemetry",
        )?;
        process = Some(id);
        same(sample, "/environment_cap_bytes", json!(48 * GIB))?;
        let peak = number(sample, "/environment_peak_bytes")?;
        require(
            peak > 0 && peak <= 48 * GIB,
            "missing or excessive telemetry environment peak",
        )?;
        sampled_peak = sampled_peak.max(peak);
        let writes = sample["process_write_bytes"]
            .as_u64()
            .or_else(|| sample["process_storage_write_bytes"].as_u64())
            .ok_or_else(|| {
                EvidenceError::Invalid("missing application write measurement".into())
            })?;
        sampled_writes = sampled_writes.max(writes);
    }
    require(
        process.is_some() && sampled_peak > 0,
        "missing resource telemetry",
    )?;
    let finish_writes = process_writes(&state["host_monitor"]["latest"]).unwrap_or(0);
    sampled_writes = sampled_writes.max(finish_writes);
    // Older launchers read the wrong Windows Job Object information class and
    // recorded zero for nonzero I/O. Use the actual process counters instead.
    let aggregate = command["application_write_bytes"].as_u64().unwrap_or(0);
    let writes = if aggregate == 0 {
        sampled_writes
    } else {
        aggregate
    };
    require(
        writes >= sampled_writes && writes <= 150 * GIB,
        "application write measurement inconsistent or over budget",
    )?;
    Ok(Training {
        start,
        end,
        seconds: command["elapsed_seconds"]
            .as_f64()
            .expect("checked elapsed"),
        writes,
    })
}

fn verify_recovery(
    bundle: &VerifiedBundle,
    drill: RecoveryDrill,
    before: &str,
    after: &str,
    command: &str,
    expected_lost: u64,
    intermediate: Option<&str>,
) -> Result<()> {
    let before: Value = bundle.json(before)?;
    let after: Value = bundle.json(after)?;
    let command: Value = bundle.json(command)?;
    if drill == RecoveryDrill::BothInvalid {
        require(
            command["exit"].as_i64().is_some_and(|exit| exit != 0),
            "both-invalid drill did not fail closed",
        )?;
        require(
            after["status"] != "ok" && after["checkpoint_published"] != true,
            "both-invalid drill published state",
        )?;
        require(
            expected_lost == 0,
            "both-invalid recovery cannot disclose a selected boundary",
        )?;
        return Ok(());
    }
    command_receipt(&command, 0)?;
    let target = number(&before, "/last_durable_pass")?;
    boundary(&before, target)?;
    let restored = number(&after, "/last_durable_pass")?;
    boundary(&after, restored)?;
    // Every successful recovery operation must use the same compatible run.
    if drill != RecoveryDrill::Predecessor {
        same(
            &before,
            "/learning_fingerprint",
            json!(bundle.manifest.identity.schedule),
        )?;
        same(
            &after,
            "/learning_fingerprint",
            json!(bundle.manifest.identity.schedule),
        )?;
    } else {
        require(bundle.predecessor.is_some(), "predecessor inventory absent")?;
        same(&before, "/learning_fingerprint", json!(ARCHIVE_SCHEDULE))?;
        same(&after, "/learning_fingerprint", json!(ARCHIVE_SCHEDULE))?;
    }
    let expected = match drill {
        RecoveryDrill::ZeroWork | RecoveryDrill::Predecessor => {
            require(restored == target, "zero-work restore boundary changed")?;
            same(
                &after,
                "/selected_generation",
                before["selected_generation"].clone(),
            )?;
            same(&after, "/passes_this_invocation", json!(0))?;
            same(&after, "/checkpoint_published", json!(false))?;
            0
        }
        RecoveryDrill::DeterministicContinuation => {
            require(
                target == INITIAL_PASSES && restored == target,
                "deterministic continuation endpoint mismatch",
            )?;
            same(&after, "/passes_this_invocation", json!(4_032))?;
            0
        }
        RecoveryDrill::CorruptCurrent | RecoveryDrill::CorruptNewest => {
            same(&after, "/recovery/fallback", json!(true))?;
            let lost = &after["recovery"]["lost_pass_range"];
            let loss = if lost.is_null() {
                0
            } else {
                let first = number(lost, "/0")?;
                let last = number(lost, "/1")?;
                require(first <= last, "invalid lost-work range")?;
                last - first
            };
            if drill == RecoveryDrill::CorruptNewest {
                require(
                    loss == 4_032 && restored == INITIAL_PASSES,
                    "newest-generation replay/lost-work mismatch",
                )?;
                same(&after, "/passes_this_invocation", json!(4_032))?;
            }
            loss
        }
        RecoveryDrill::ControlledShutdown => {
            let path = intermediate.ok_or_else(|| {
                EvidenceError::Invalid("controlled stop intermediate receipt missing".into())
            })?;
            let stopped: Value = bundle.json(path)?;
            let stopped_pass = number(&stopped, "/last_durable_pass")?;
            boundary(&stopped, stopped_pass)?;
            require(
                stopped_pass > 0 && stopped_pass.is_multiple_of(96) && stopped_pass < target,
                "controlled stop did not publish an intermediate epoch",
            )?;
            same(&stopped, "/cooperative_stop", json!(true))?;
            same(&stopped, "/checkpoint_published", json!(true))?;
            same(
                &stopped,
                "/learning_fingerprint",
                json!(bundle.manifest.identity.schedule),
            )?;
            same(
                &after,
                "/passes_this_invocation",
                json!(target - stopped_pass),
            )?;
            same(&after, "/recovery/next_pass", json!(stopped_pass))?;
            0
        }
        RecoveryDrill::BothInvalid => unreachable!(),
    };
    require(
        expected == expected_lost,
        "lost-work disclosure does not match recovery range",
    )?;
    require(
        restored == target,
        "recovery did not reach the control boundary",
    )?;
    for field in [
        "logical_digest",
        "native_state_digest",
        "counters",
        "seat_passes",
        "next_deal",
    ] {
        require(
            before.get(field).is_some() && before[field] == after[field],
            format!("recovery semantic mismatch: {field}"),
        )?;
    }
    Ok(())
}

fn verify_archive(
    bundle: &VerifiedBundle,
    analysis: &str,
    groups: &str,
    python: &str,
    replay: &str,
) -> Result<()> {
    let analysis: Value = bundle.json(analysis)?;
    let python: Value = bundle.json(python)?;
    let replay: Value = bundle.json(replay)?;
    same(
        &analysis,
        "/study_hash",
        json!("6ce6c143878947e2d6fe03ff4c8dc6d915eaa0fbf0a2ec09a8606f82b9fd156a"),
    )?;
    let study_hash = analysis["study_hash"].as_str().expect("validated digest");
    let group_paths = bundle.group_files(groups)?;
    require(group_paths.len() == 8_192, "primary group count mismatch")?;
    let directory = crate::evidence::secure_path(&bundle.root, groups)?;
    let mut utilities = Vec::with_capacity(8_192);
    let mut coverage = CoverageAccumulator::default();
    for index in 0..8_192 {
        let name = format!("{groups}/group-{index:020}.json");
        bundle.file(&name)?;
        let record = GroupRecord::load(&directory, study_hash, index).map_err(|error| {
            EvidenceError::Invalid(format!("group checksum or semantics {index}: {error}"))
        })?;
        utilities.push(
            GroupUtility::from_record(&record)
                .map_err(|error| EvidenceError::Invalid(error.to_string()))?,
        );
        for pair in &record.pairs {
            for entry in pair
                .candidate
                .coverage
                .iter()
                .chain(&pair.incumbent.coverage)
            {
                coverage
                    .record(entry)
                    .map_err(|error| EvidenceError::Invalid(error.to_string()))?;
            }
        }
    }
    let recomputed = analyze("primary", &utilities, 23_004, None)
        .map_err(|error| EvidenceError::Invalid(error.to_string()))?;
    require(
        recomputed.paired_net_chips == -89_828,
        "forged or changed primary chip total",
    )?;
    let statistics = serde_json::to_value(&recomputed).expect("serializable analysis");
    compare_measured(&analysis["statistics"], &statistics, "/statistics")?;
    close(&analysis, "/statistics/lower_bb_per_hand", -0.699393016)?;
    close(&analysis, "/statistics/upper_bb_per_hand", 0.655736664)?;
    same(&analysis, "/statistics/superiority", json!("inconclusive"))?;
    let coverage = serde_json::to_value(coverage.finish()).expect("serializable coverage");
    compare_measured(&analysis["coverage"], &coverage, "/coverage")?;
    same(&analysis, "/coverage/actual_gate", json!(false))?;
    same(&python, "/study_id", json!("primary"))?;
    same(&python, "/groups", json!(8192))?;
    same(&python, "/resamples", json!(10000))?;
    same(&python, "/status", json!("pass"))?;
    same(&replay, "/schema", json!("release-offline-v1"))?;
    same(&replay, "/status", json!("pass"))?;
    same(&replay, "/archived_only", json!(true))?;
    same(&replay, "/completed_comparisons", json!(20))?;
    same(&replay, "/open_progression_studies", json!(10))?;
    compare_measured(
        &replay["primary"]["statistics"],
        &analysis["statistics"],
        "/primary/statistics",
    )?;
    same(&replay, "/primary/actual_coverage_gate", json!(false))?;
    compare_measured(
        &replay["primary"]["coverage"],
        &analysis["coverage"]["actual_by_arm_street"],
        "/primary/coverage",
    )?;
    same(&replay, "/primary/promotion/promoted", json!(false))?;
    same(&replay, "/primary/promotion/statistical_gate", json!(false))?;
    same(
        &replay,
        "/primary/promotion/shared_corpus_coverage_gate",
        json!(false),
    )?;
    same(&replay, "/rust_checksum_groups", json!(15104))?;
    let studies = replay["studies"]
        .as_object()
        .ok_or_else(|| EvidenceError::Invalid("missing archived study inventory".into()))?;
    let (mut complete, mut open, mut pilot) = (0, 0, 0);
    for (name, study) in studies {
        match study["status"].as_str() {
            Some("complete") => {
                require(
                    study["promoted"] == false,
                    format!("changed archived promotion: {name}"),
                )?;
                complete += 1;
            }
            Some("open") => {
                require(
                    study["promoted"].is_null(),
                    format!("changed open progression study: {name}"),
                )?;
                open += 1;
            }
            Some("pilot") => {
                require(
                    name == "primary-pilot" && study["promoted"].is_null(),
                    "changed pilot decision",
                )?;
                pilot += 1;
            }
            _ => {
                return Err(EvidenceError::Invalid(format!(
                    "invalid study status: {name}"
                )));
            }
        }
    }
    require(
        (complete, open, pilot) == (20, 10, 1),
        "archived study inventory totals mismatch",
    )?;
    same(&replay, "/detached/groups", json!([0, 1, 8191]))?;
    same(&replay, "/detached/hands", json!([17, 29, 43]))?;
    Ok(())
}

fn verify_policy(
    bundle: &VerifiedBundle,
    report: &str,
    reference: &str,
    candidate: &str,
    restored: &str,
) -> Result<()> {
    let report: Value = bundle.json(report)?;
    same(&report, "/schema", json!("f32-policy-equivalence-v1"))?;
    same(&report, "/equivalent", json!(true))?;
    let open = |path| -> Result<Blueprint> {
        Blueprint::open(&bundle.file(path)?, ReaderLimits::default())
            .map_err(|error| EvidenceError::Invalid(error.to_string()))
    };
    let reference = open(reference)?;
    let candidate = open(candidate)?;
    let restored = open(restored)?;
    same(&report, "/reference_digest", json!(reference.digest()))?;
    same(&report, "/candidate_digest", json!(candidate.digest()))?;
    same(&report, "/rows", json!(reference.row_count()))?;
    let reference_id = &reference.metadata().source.identity;
    let candidate_id = &candidate.metadata().source.identity;
    require(
        blake3::Hash::from_bytes(reference_id.experiment)
            .to_hex()
            .as_str()
            == ARCHIVE_SCHEDULE,
        "wrong archived policy schedule",
    )?;
    require(
        blake3::Hash::from_bytes(candidate_id.experiment)
            .to_hex()
            .as_str()
            == bundle.manifest.identity.schedule,
        "wrong candidate policy schedule",
    )?;
    require(
        candidate_id.stop_after_passes == SCHEDULE_CEILING
            && reference_id.stop_after_passes != SCHEDULE_CEILING
            && blake3::Hash::from_bytes(candidate_id.artifact)
                .to_hex()
                .as_str()
                == bundle.manifest.identity.model
            && candidate.metadata().source.source_boundary == INITIAL_PASSES,
        "wrong candidate policy boundary",
    )?;
    require(
        candidate.metadata() == restored.metadata() && candidate.digest() == restored.digest(),
        "restored policy identity changed",
    )?;
    reference
        .compare_f32_policy(&candidate)
        .map_err(|error| EvidenceError::Invalid(error.to_string()))?;
    candidate
        .compare_f32_policy(&restored)
        .map_err(|error| EvidenceError::Invalid(error.to_string()))?;
    Ok(())
}

fn platform_stage(
    bundle: &VerifiedBundle,
    base: &str,
    stage: &str,
    expected: &Value,
) -> Result<String> {
    let receipt: Value = bundle.json(&format!("{base}/{stage}-complete.json"))?;
    require(
        receipt["result"] == *expected,
        format!("platform stage result mismatch: {stage}"),
    )?;
    let evidence = receipt["evidence"].as_str().ok_or_else(|| {
        EvidenceError::Invalid(format!("platform evidence location missing: {stage}"))
    })?;
    require(
        !evidence.contains('/') && evidence.starts_with(&format!("{stage}-")),
        "invalid platform stage evidence directory",
    )?;
    let directory = format!("{base}/{evidence}");
    let inventory = receipt["inventory"]
        .as_object()
        .ok_or_else(|| EvidenceError::Invalid(format!("platform inventory missing: {stage}")))?;
    require(
        !inventory.is_empty() && inventory.len() == bundle.files_under(&directory).count(),
        format!("platform stage inventory incomplete: {stage}"),
    )?;
    for (name, expected) in inventory {
        let path = format!("{directory}/{name}");
        require(
            bundle.sha256(&path)? == *expected,
            format!("platform stage SHA-256 mismatch: {path}"),
        )?;
    }
    Ok(directory)
}

fn platform_log(bundle: &VerifiedBundle, directory: &str, name: &str) -> Result<String> {
    let path = format!("{directory}/{name}.log");
    std::fs::read_to_string(bundle.file(&path)?).map_err(|error| EvidenceError::Io(path, error))
}

fn platform_command(bundle: &VerifiedBundle, directory: &str, name: &str) -> Result<Value> {
    let receipt: Value = bundle.json(&format!("{directory}/{name}.json"))?;
    same(&receipt, "/exit", json!(0))?;
    same(&receipt, "/expected_exit", json!(0))?;
    require(
        receipt["argv"]
            .as_array()
            .is_some_and(|argv| !argv.is_empty()),
        format!("missing measured platform command argv: {name}"),
    )?;
    platform_log(bundle, directory, name)?;
    Ok(receipt)
}

fn workspace_test_counts(log: &str) -> Result<Value> {
    let mut totals = [0u64; 3];
    let mut suites = 0u64;
    for line in log.lines().filter(|line| line.starts_with("test result:")) {
        require(
            line.starts_with("test result: ok."),
            "workspace test suite failure",
        )?;
        let words: Vec<_> = line.split_whitespace().collect();
        for (index, label) in ["passed;", "failed;", "ignored;"].iter().enumerate() {
            let position = words
                .iter()
                .position(|word| word == label)
                .ok_or_else(|| EvidenceError::Invalid("invalid test result count".into()))?;
            let count = words
                .get(position.wrapping_sub(1))
                .and_then(|word| word.parse::<u64>().ok())
                .ok_or_else(|| EvidenceError::Invalid("invalid test result integer".into()))?;
            totals[index] = totals[index]
                .checked_add(count)
                .ok_or_else(|| EvidenceError::Invalid("test count overflow".into()))?;
        }
        suites += 1;
    }
    require(suites > 0, "missing measured workspace test suites")?;
    for name in ["missing_evidence", "recovery_drill", "claim_boundary"] {
        require(
            log.lines()
                .any(|line| line.contains(name) && line.trim_end().ends_with("... ok")),
            format!("missing Phase 24 scenario: {name}"),
        )?;
    }
    Ok(json!({"passed":totals[0], "failed":totals[1], "ignored":totals[2], "suites":suites}))
}

fn verify_platform(bundle: &VerifiedBundle, report_path: &str) -> Result<()> {
    let report: Value = bundle.json(report_path)?;
    let base = report_path
        .rsplit_once('/')
        .map(|(base, _)| base)
        .ok_or_else(|| {
            EvidenceError::Invalid("platform report requires evidence directory".into())
        })?;
    let request: Value = bundle.json(&format!("{base}/request.json"))?;
    for (field, value) in request
        .as_object()
        .ok_or_else(|| EvidenceError::Invalid("invalid platform request".into()))?
    {
        require(
            report.get(field) == Some(value),
            format!("stale platform request identity: {field}"),
        )?;
    }
    let windows = platform_stage(bundle, base, "native", &report["windows"])?;
    let linux = platform_stage(bundle, base, "linux", &report["linux"])?;
    for (stage, claim) in [
        ("checkpoint", "checkpoint_interchange"),
        ("blueprint", "blueprint_interchange"),
        ("groups", "group_interchange"),
    ] {
        platform_stage(bundle, base, stage, &report[claim])?;
    }
    for name in [
        "toolchain",
        "fmt",
        "clippy",
        "phase16",
        "phase22",
        "phase23",
        "phase24",
        "build",
        "arena-tree",
        "workspace-release",
        "python",
        "statistical-golden",
    ] {
        platform_command(bundle, &windows, &format!("windows-{name}"))?;
    }
    platform_command(bundle, &windows, "python-statistical-cross-check")?;
    let linux_command = platform_command(bundle, &linux, "linux-pinned-builder")?;
    let argv = linux_command["argv"].as_array().expect("checked argv");
    require(
        argv.iter().any(|value| value == &report["pinned_linux"]),
        "Linux builder image identity not measured",
    )?;
    let script = argv
        .last()
        .and_then(Value::as_str)
        .ok_or_else(|| EvidenceError::Invalid("missing pinned Linux builder script".into()))?;
    for operation in [
        "cargo fmt --all -- --check",
        "cargo clippy --workspace --all-targets --locked -- -D warnings",
        "cargo test --release --locked --workspace",
        "--test phase_16",
        "--test phase_22",
        "--test phase_23",
        "--test phase_24",
    ] {
        require(
            script.contains(operation),
            format!("missing locked Linux verification command: {operation}"),
        )?;
    }
    for name in [
        "toolchain",
        "fmt",
        "clippy",
        "phase16",
        "phase22",
        "phase23",
        "phase24",
        "build",
        "arena-tree",
    ] {
        platform_log(bundle, &linux, &format!("linux-{name}"))?;
    }
    for (platform, directory) in [("windows", &windows), ("linux", &linux)] {
        let log = platform_log(bundle, directory, &format!("{platform}-workspace-release"))?;
        require(
            workspace_test_counts(&log)? == report[platform]["tests"],
            format!("forged {platform} workspace test totals"),
        )?;
        for binary in ["rinnegan", "rinnegan-arena"] {
            let identity = &report[platform]["executables"][binary];
            let name = identity["name"]
                .as_str()
                .ok_or_else(|| EvidenceError::Invalid("platform executable name missing".into()))?;
            require(!name.contains('/'), "unsafe platform executable name")?;
            require(
                bundle.sha256(&format!("{directory}/{name}"))? == identity["sha256"],
                "platform executable digest mismatch",
            )?;
            if platform == "windows" {
                require(
                    bundle.sha256(&format!("candidate/{binary}.exe"))? == identity["sha256"],
                    "platform-tested executable differs from candidate build",
                )?;
            }
        }
    }
    let python = platform_log(bundle, &windows, "windows-python")?;
    let count = python
        .lines()
        .find_map(|line| {
            line.strip_prefix("Ran ")
                .and_then(|line| line.split_whitespace().next())
                .and_then(|count| count.parse::<u64>().ok())
        })
        .ok_or_else(|| EvidenceError::Invalid("missing Python test count in raw log".into()))?;
    require(
        python.lines().any(|line| line.trim() == "OK")
            && report["windows"]["python_tests"] == count,
        "Python test total or result mismatch",
    )?;
    require(
        report["windows"]["tests"] == report["linux"]["tests"],
        "platform test totals differ",
    )?;
    same(&report, "/status", json!("pass"))?;
    for platform in ["windows", "linux"] {
        let prefix = format!("/{platform}/tests");
        require(
            number(&report, &format!("{prefix}/passed"))? >= 246,
            "native test baseline not met",
        )?;
        same(&report, &format!("{prefix}/failed"), json!(0))?;
        same(&report, &format!("{prefix}/ignored"), json!(1))?;
    }
    require(
        number(&report, "/windows/python_tests")? >= 76,
        "Python baseline not met",
    )?;
    same(&report, "/schema", json!("release-platform-v1"))?;
    same(
        &report,
        "/contract_sha256",
        json!("2bd1060c87936bebd29f6ace6d97142a01af644b63a570c9d5c53945a551f155"),
    )?;
    for pointer in [
        "/workspace_sha256",
        "/lock_sha256",
        "/windows/executables/rinnegan/sha256",
        "/linux/executables/rinnegan/sha256",
    ] {
        digest(&report, pointer)?;
    }
    let scripts = report["script_sha256"].as_object().ok_or_else(|| {
        EvidenceError::Invalid("platform verification script identities missing".into())
    })?;
    require(
        !scripts.is_empty()
            && scripts
                .values()
                .all(|value| value.as_str().is_some_and(is_digest)),
        "invalid platform script digest inventory",
    )?;
    same(&report, "/checkpoint_interchange/status", json!("pass"))?;
    same(&report, "/checkpoint_interchange/profile", json!("micro"))?;
    same(
        &report,
        "/checkpoint_interchange/durable_boundary",
        json!(48),
    )?;
    same(
        &report,
        "/checkpoint_interchange/continuation_boundary",
        json!(120),
    )?;
    same(
        &report,
        "/checkpoint_interchange/bidirectional",
        json!(true),
    )?;
    for (platform, peer) in [("windows", "linux"), ("linux", "windows")] {
        let prefix = format!("/checkpoint_interchange/results/{platform}");
        same(&report, &format!("{prefix}/peer"), json!(peer))?;
        same(&report, &format!("{prefix}/boundary/next_pass"), json!(120))?;
        same(
            &report,
            &format!("{prefix}/boundary/seat_passes"),
            json!([20, 20, 20, 20, 20, 20]),
        )?;
        digest(&report, &format!("{prefix}/policy_sha256"))?;
    }
    require(
        report["checkpoint_interchange"]["results"]["windows"]["policy_sha256"]
            == report["checkpoint_interchange"]["results"]["linux"]["policy_sha256"]
            && report["checkpoint_interchange"]["results"]["windows"]["boundary"]
                == report["checkpoint_interchange"]["results"]["linux"]["boundary"],
        "cross-platform checkpoint state or policy digest mismatch",
    )?;
    digest(&report, "/blueprint_interchange/corpus_sha256")?;
    require(
        number(&report, "/blueprint_interchange/corpus_queries")? > 0,
        "missing blueprint interchange corpus",
    )?;
    for encoding in ["f32", "u8"] {
        let prefix = format!("/blueprint_interchange/{encoding}");
        digest(&report, &format!("{prefix}/sha256"))?;
        require(
            number(&report, &format!("{prefix}/bytes"))? > 0,
            "zero blueprint interchange bytes",
        )?;
        for field in [
            "bidirectional_audits",
            "cpu_docker",
            "cross_platform_coverage",
        ] {
            same(&report, &format!("{prefix}/{field}"), json!(true))?;
        }
        same(
            &report,
            &format!("{prefix}/detached_seeds"),
            json!([29, 43]),
        )?;
        same(&report, &format!("{prefix}/fixed_query_matches"), json!(4))?;
    }
    same(&report, "/group_interchange/groups", json!(2))?;
    same(&report, "/group_interchange/hands_per_platform", json!(24))?;
    for field in [
        "bidirectional",
        "restricted_docker",
        "official_pilot_bytes_match",
    ] {
        same(&report, &format!("/group_interchange/{field}"), json!(true))?;
    }
    Ok(())
}

fn process_writes(sample: &Value) -> Option<u64> {
    sample["process_write_bytes"]
        .as_u64()
        .or_else(|| sample["process_storage_write_bytes"].as_u64())
}

#[derive(Default)]
struct CommandAccounting {
    receipts: Vec<Value>,
    seconds: f64,
    writes: u64,
    aggregate_commands: usize,
    telemetry_commands: usize,
    bounded_file_commands: usize,
    unmeasured_commands: Vec<String>,
}

fn write_accounting(
    bundle: &VerifiedBundle,
    path: &str,
    receipt: &Value,
    operation: &str,
    arena: bool,
    predecessor: bool,
) -> Result<(Option<u64>, &'static str)> {
    let log_path = path.replace(".receipt.json", ".log");
    let log_bytes = bundle.identity(&log_path)?.bytes;
    let telemetry_path = path.replace(".receipt.json", ".telemetry.jsonl");
    let mut process = process_writes(&receipt["state"]["host_monitor"]["latest"]);
    let mut telemetry_bytes = 0u64;
    if let Ok(file) = bundle.identity(&telemetry_path) {
        telemetry_bytes = file.bytes;
        let mut process_id = None;
        for row in lines(&bundle.file(&telemetry_path)?)? {
            let row = row?;
            let sample = &row["sample"];
            let id = number(sample, "/process_id")?;
            require(
                process_id.is_none_or(|old| old == id),
                "mixed process identities in command telemetry",
            )?;
            process_id = Some(id);
            if let Some(writes) = process_writes(sample) {
                process = Some(process.unwrap_or(0).max(writes));
            }
        }
        if let Some(id) = receipt
            .pointer("/state/host_monitor/latest/process_id")
            .and_then(Value::as_u64)
        {
            require(
                process_id == Some(id),
                "telemetry process differs from final measured state",
            )?;
        }
    }
    let aggregate = receipt["command"]["application_write_bytes"]
        .as_u64()
        .unwrap_or(0);
    if aggregate > 0 {
        require(
            process.is_none_or(|writes| writes <= aggregate),
            "aggregate application write count below measured process counter",
        )?;
        return Ok((Some(aggregate), "aggregate"));
    }
    if let Some(writes) = process {
        // Final process sample precedes stdout report serialization and the
        // final telemetry flush. Add complete retained file lengths as a
        // conservative allowance for those trailing application writes.
        let bytes = writes
            .checked_add(log_bytes)
            .and_then(|bytes| bytes.checked_add(telemetry_bytes))
            .ok_or_else(|| EvidenceError::Invalid("process write-accounting overflow".into()))?;
        return Ok((Some(bytes), "telemetry"));
    }
    if arena && matches!(operation, "audit" | "compare-policy") {
        // Both admitted arena commands are read-only and emit stdout only.
        return Ok((Some(log_bytes), "bounded_files"));
    }
    if predecessor
        && operation == "resume"
        && receipt["state"]["checkpoint_published"] == false
        && receipt["state"]["passes_this_invocation"] == 0
        && receipt["command"]["exit"] == 0
    {
        let inventory = receipt["run_inventory"]
            .as_object()
            .ok_or_else(|| EvidenceError::Invalid("rollback zero-work inventory missing".into()))?;
        require(
            inventory.len() == bundle.files_under("predecessor/run").count(),
            "rollback zero-work inventory count mismatch",
        )?;
        for (name, expected) in inventory {
            require(
                bundle.sha256(&format!("predecessor/run/{name}"))? == *expected,
                "rollback zero-work wrote or changed checkpoint artifacts",
            )?;
        }
        return Ok((Some(log_bytes), "bounded_files"));
    }
    if (arena || predecessor) && operation == "export" && receipt["command"]["exit"] == 0 {
        let output = receipt["output_file"]
            .as_str()
            .ok_or_else(|| EvidenceError::Invalid("bounded export output path missing".into()))?;
        let filename = output
            .rsplit(['/', '\\'])
            .next()
            .expect("split yields one value");
        let target = if predecessor {
            bundle
                .predecessor
                .as_ref()
                .expect("verified predecessor")
                .roles
                .source
                .clone()
        } else {
            format!("candidate/{filename}")
        };
        let sha = bundle.sha256(&target)?;
        require(
            receipt["output_sha256"] == sha,
            "bounded export file digest mismatch",
        )?;
        let output_bytes = bundle.identity(&target)?.bytes;
        if arena {
            same(&receipt["state"], "/file_bytes", json!(output_bytes))?;
        }
        let total = output_bytes
            .checked_add(log_bytes)
            .ok_or_else(|| EvidenceError::Invalid("bounded export writes overflow".into()))?;
        return Ok((Some(total), "bounded_files"));
    }
    // A missing measurement must not be interpreted as zero bytes.
    Ok((None, "unmeasured"))
}

fn interrupted_accounting(
    bundle: &VerifiedBundle,
    accounting: &mut CommandAccounting,
) -> Result<()> {
    let directory = "training/interrupted-command-evidence";
    let paths: Vec<_> = bundle.files_under(directory).collect();
    if paths.is_empty() {
        return Ok(());
    }
    let guard: Value = bundle.json("training/external-budget-guard-result.json")?;
    let stop: Value = bundle.json("training/external-target-stop.json")?;
    same(&guard, "/decision", json!("driver-exited"))?;
    same(&guard, "/driver_exit_code", json!(125))?;
    same(&stop, "/driver_pid", guard["driver_pid"].clone())?;
    same(
        &stop,
        "/highest_verified_pass",
        guard["highest_verified_pass"].clone(),
    )?;
    require(
        number(&guard, "/disk_free_bytes")? >= 50 * GIB
            && number(&guard, "/evidence_bytes")? <= 200 * GIB,
        "external resource guard disk/staging budget violated",
    )?;
    let names = guard["inflight"].as_array().ok_or_else(|| {
        EvidenceError::Invalid("external guard interrupted command list absent".into())
    })?;
    same(&stop, "/inflight_before_stop", guard["inflight"].clone())?;
    let mut observed = 0u64;
    let mut allowances = 0u64;
    for name in names {
        let name = name
            .as_str()
            .ok_or_else(|| EvidenceError::Invalid("invalid interrupted command name".into()))?;
        require(
            !name.contains('/') && name.ends_with(".started.json"),
            "unsafe interrupted command filename",
        )?;
        let path = format!("{directory}/{name}");
        let started: Value = bundle.json(&path)?;
        same(&started, "/budgeted", json!(true))?;
        same(&started, "/argv/1", json!("resume"))?;
        same(
            &started,
            "/executable_sha256",
            json!(bundle.sha256("candidate/rinnegan.exe")?),
        )?;
        same(
            &started,
            "/config_sha256",
            json!(bundle.sha256("candidate/configs/local12-release.toml")?),
        )?;
        let telemetry = path.replace(".started.json", ".telemetry.jsonl");
        let log = path.replace(".started.json", ".log");
        let mut maximum = 0;
        let mut samples = 0;
        for row in lines(&bundle.file(&telemetry)?)? {
            let row = row?;
            // No restore-complete, active epoch or checkpoint stage was
            // reached. The only possible application output is the retained
            // telemetry and log during read-only checkpoint startup.
            require(
                matches!(
                    row["stage"].as_str(),
                    Some("start" | "before-restore" | "periodic")
                ),
                "interrupted operation advanced beyond bounded startup",
            )?;
            same(&row["sample"], "/environment_cap_bytes", json!(48 * GIB))?;
            require(
                number(&row["sample"], "/environment_peak_bytes")? <= 48 * GIB,
                "interrupted process exceeded enforced environment",
            )?;
            maximum = maximum.max(process_writes(&row["sample"]).ok_or_else(|| {
                EvidenceError::Invalid("interrupted write counter missing".into())
            })?);
            samples += 1;
        }
        require(samples > 0, "missing interrupted startup telemetry")?;
        observed = observed
            .checked_add(maximum)
            .ok_or_else(|| EvidenceError::Invalid("interrupted write overflow".into()))?;
        allowances = allowances
            .checked_add(bundle.identity(&telemetry)?.bytes)
            .and_then(|bytes| bytes.checked_add(bundle.identity(&log).ok()?.bytes))
            .ok_or_else(|| EvidenceError::Invalid("interrupted output extent overflow".into()))?;
        accounting.bounded_file_commands += 1;
    }
    same(&guard, "/observed_inflight_writes", json!(observed))?;
    accounting.writes = accounting
        .writes
        .checked_add(observed)
        .and_then(|bytes| bytes.checked_add(allowances))
        .ok_or_else(|| EvidenceError::Invalid("interrupted cumulative write overflow".into()))?;
    let cutoff = number(&guard, "/unix_ns")?;
    let mut elapsed = guard["elapsed_seconds"]
        .as_f64()
        .ok_or_else(|| EvidenceError::Invalid("missing external guarded elapsed time".into()))?;
    require(
        elapsed >= 0.0 && elapsed.is_finite(),
        "invalid guarded elapsed time",
    )?;
    for receipt in &accounting.receipts {
        if number(receipt, "/completed_ns")? > cutoff
            && (receipt["budgeted"] == true
                || matches!(
                    receipt.pointer("/argv/1").and_then(Value::as_str),
                    Some("resident" | "resume" | "export" | "audit" | "compare-policy")
                ))
        {
            elapsed += receipt["command"]["elapsed_seconds"]
                .as_f64()
                .expect("verified elapsed");
        }
    }
    accounting.seconds = accounting.seconds.max(elapsed);
    require(
        accounting.seconds <= 14_400.0 && accounting.writes <= 150 * GIB,
        "external interruption exceeds cumulative qualification budget",
    )
}

fn measured_commands(bundle: &VerifiedBundle) -> Result<CommandAccounting> {
    let files: Vec<_> = bundle.files_under("training/commands").collect();
    if files.is_empty() {
        return Ok(CommandAccounting::default());
    }
    let cfg = bundle.sha256("candidate/configs/local12-release.toml")?;
    let candidate = bundle.sha256("candidate/rinnegan.exe")?;
    let arena = bundle.sha256("candidate/rinnegan-arena.exe")?;
    let predecessor = bundle
        .predecessor
        .as_ref()
        .map(|predecessor| bundle.sha256(&predecessor.roles.executable))
        .transpose()?;
    let mut accounting = CommandAccounting::default();
    let mut digests = BTreeSet::new();
    for file in files
        .iter()
        .filter(|file| file.path.ends_with(".started.json"))
    {
        let finish = file.path.replace(".started.json", ".receipt.json");
        bundle.identity(&finish).map_err(|_| {
            EvidenceError::Invalid(format!("interrupted command publication: {}", file.path))
        })?;
    }
    for file in files
        .iter()
        .filter(|file| file.path.ends_with(".receipt.json"))
    {
        require(
            digests.insert(file.blake3.as_str()),
            "duplicate measured command receipt content",
        )?;
        let receipt: Value = bundle.json(&file.path)?;
        let started: Value = bundle.json(&file.path.replace(".receipt.json", ".started.json"))?;
        for field in ["argv", "executable_sha256", "config_sha256", "budgeted"] {
            require(
                started.get(field).is_some() && started[field] == receipt[field],
                format!("command start/finish identity mismatch: {field}"),
            )?;
        }
        same(&receipt, "/config_sha256", json!(cfg))?;
        let executable = receipt["executable_sha256"]
            .as_str()
            .ok_or_else(|| EvidenceError::Invalid("missing measured executable identity".into()))?;
        require(
            executable == candidate
                || executable == arena
                || predecessor.as_deref() == Some(executable),
            "unbound measured executable identity",
        )?;
        let command = &receipt["command"];
        require(
            receipt["argv"] == command["argv"],
            "measured command argv mismatch",
        )?;
        let operation = receipt
            .pointer("/argv/1")
            .and_then(Value::as_str)
            .ok_or_else(|| EvidenceError::Invalid("measured command operation missing".into()))?;
        if executable != arena && matches!(operation, "resident" | "resume" | "export") {
            let doctor_path = file.path.replace(".receipt.json", "-doctor.receipt.json");
            let doctor: Value = bundle.json(&doctor_path)?;
            same(&doctor, "/command/exit", json!(0))?;
            same(&doctor, "/executable_sha256", json!(executable))?;
            same(&doctor, "/state/status", json!("ok"))?;
            same(&doctor, "/state/resident_geometry/certified", json!(true))?;
            same(&doctor, "/state/ledger/internal_bytes", json!(40 * GIB))?;
            let schedule = if predecessor.as_deref() == Some(executable) {
                ARCHIVE_SCHEDULE
            } else {
                &bundle.manifest.identity.schedule
            };
            same(&doctor, "/state/learning_fingerprint", json!(schedule))?;
            enforce_environment(&doctor["command"])?;
            require(
                number(&doctor, "/completed_ns")? <= number(&receipt, "/completed_ns")?,
                "certified doctor preflight did not precede measured workload",
            )?;
        }
        let log = file.path.replace(".receipt.json", ".log");
        same(&receipt, "/log_sha256", json!(bundle.sha256(&log)?))?;
        let log = std::fs::read(bundle.file(&log)?)
            .map_err(|error| EvidenceError::Io("measured command log".into(), error))?;
        let log = String::from_utf8_lossy(&log);
        if let Some(value) = log
            .find('{')
            .and_then(|offset| serde_json::from_str::<Value>(&log[offset..]).ok())
        {
            compare_measured(&value, &receipt["state"], "/raw_command_state")?;
        } else {
            require(
                receipt["state"]["status"] == "rejected"
                    && receipt["state"]["message"] == log.trim(),
                "missing or mismatched raw command state",
            )?;
        }
        require(
            command["elapsed_seconds"]
                .as_f64()
                .is_some_and(|seconds| seconds >= 0.0 && seconds.is_finite()),
            "measured command time absent",
        )?;
        enforce_environment(command)?;
        if receipt["budgeted"] == true
            || matches!(
                operation,
                "resident" | "resume" | "export" | "audit" | "compare-policy"
            )
        {
            accounting.seconds += command["elapsed_seconds"]
                .as_f64()
                .expect("checked elapsed");
            let (bytes, method) = write_accounting(
                bundle,
                &file.path,
                &receipt,
                operation,
                executable == arena,
                predecessor.as_deref() == Some(executable),
            )?;
            if let Some(bytes) = bytes {
                accounting.writes = accounting
                    .writes
                    .checked_add(bytes)
                    .ok_or_else(|| EvidenceError::Invalid("cumulative write overflow".into()))?;
            }
            match method {
                "aggregate" => accounting.aggregate_commands += 1,
                "telemetry" => accounting.telemetry_commands += 1,
                "bounded_files" => accounting.bounded_file_commands += 1,
                _ => accounting.unmeasured_commands.push(file.path.clone()),
            }
            require(
                accounting.seconds <= 14_400.0 && accounting.writes <= 150 * GIB,
                "training, recovery and export cumulative budget exceeded",
            )?;
        }
        accounting.receipts.push(receipt);
    }
    require(
        !accounting.receipts.is_empty(),
        "measured command inventory empty",
    )?;
    interrupted_accounting(bundle, &mut accounting)?;
    Ok(accounting)
}

fn bind_command(bundle: &VerifiedBundle, raw: &[Value], state: &str, command: &str) -> Result<()> {
    if bundle.manifest.identity_report.is_none() {
        return Ok(());
    }
    let state: Value = bundle.json(state)?;
    let command: Value = bundle.json(command)?;
    require(
        raw.iter()
            .any(|receipt| receipt["state"] == state && receipt["command"] == command),
        "summary command/state lacks matching raw measured receipt",
    )
}

fn highest_recovery(bundle: &VerifiedBundle, end: u64) -> Result<()> {
    let report: Value = bundle.json("training/highest-recovery.json")?;
    same(&report, "/status", json!("pass"))?;
    same(&report, "/boundary", json!(end))?;
    let control: Value = bundle.json(&format!("training/commands/scale-{end}.receipt.json"))?;
    let zero: Value = bundle.json("training/commands/highest-zero.receipt.json")?;
    let export: Value = bundle.json("training/commands/highest-export.receipt.json")?;
    let build: Value = bundle.json("training/commands/highest-export-blueprint.receipt.json")?;
    let audit: Value = bundle.json("training/commands/highest-export-audit.receipt.json")?;
    for receipt in [&zero, &export, &build, &audit] {
        command_receipt(&receipt["command"], 0)?;
    }
    boundary(&zero["state"], end)?;
    same(&zero["state"], "/passes_this_invocation", json!(0))?;
    same(&zero["state"], "/checkpoint_published", json!(false))?;
    for field in [
        "logical_digest",
        "native_state_digest",
        "counters",
        "seat_passes",
        "next_deal",
        "selected_generation",
    ] {
        require(
            control["state"].get(field).is_some()
                && zero["state"][field] == control["state"][field],
            format!("highest-boundary recovery state mismatch: {field}"),
        )?;
    }
    same(
        &report,
        "/generation",
        zero["state"]["selected_generation"].clone(),
    )?;
    same(
        &report,
        "/logical_digest",
        zero["state"]["logical_digest"].clone(),
    )?;
    same(&export["state"], "/next_pass", json!(end))?;
    let inventory = report["preserved_run"]
        .as_object()
        .ok_or_else(|| EvidenceError::Invalid("highest protected pair inventory missing".into()))?;
    require(
        inventory.len() == bundle.files_under("candidate/highest-verified-run").count(),
        "highest protected pair inventory count mismatch",
    )?;
    for (name, expected) in inventory {
        require(
            bundle.sha256(&format!("candidate/highest-verified-run/{name}"))? == *expected,
            "highest protected pair artifact identity mismatch",
        )?;
    }
    same(&zero, "/run_inventory", report["preserved_run"].clone())?;
    same(&export, "/run_inventory", report["preserved_run"].clone())?;
    let source = "candidate/highest-export.f32.bin";
    let blueprint = "candidate/highest-export.blueprint";
    same(&report, "/source_sha256", json!(bundle.sha256(source)?))?;
    same(
        &report,
        "/blueprint_sha256",
        json!(bundle.sha256(blueprint)?),
    )?;
    same(&export, "/output_sha256", report["source_sha256"].clone())?;
    same(&build, "/output_sha256", report["blueprint_sha256"].clone())?;
    let blueprint = Blueprint::open(&bundle.file(blueprint)?, ReaderLimits::default())
        .map_err(|error| EvidenceError::Invalid(format!("highest blueprint: {error}")))?;
    let metadata = blueprint.metadata();
    require(
        metadata.encoding == rinnegan_arena::Encoding::F32
            && metadata.source.source_boundary == end
            && blake3::Hash::from_bytes(metadata.source.identity.experiment)
                .to_hex()
                .as_str()
                == bundle.manifest.identity.schedule,
        "highest blueprint incompatible schedule or boundary",
    )?;
    let measured = rinnegan_arena::export::audit(&bundle.file(source)?, &blueprint)
        .map_err(|error| EvidenceError::Invalid(format!("highest blueprint audit: {error}")))?;
    require(
        measured.max_absolute_error == 0.0 && measured.rows == blueprint.row_count() as u64,
        "highest blueprint exact audit failed",
    )?;
    same(&audit["state"], "/rows", json!(measured.rows))?;
    close(&audit["state"], "/max_absolute_error", 0.0)?;
    Ok(())
}

pub fn assess(bundle: &VerifiedBundle) -> Result<Claims> {
    let accounting = measured_commands(bundle)?;
    let raw = &accounting.receipts;
    let mut claims = BTreeMap::new();
    for id in [
        "admission",
        "operator_recovery",
        "protected_predecessor",
        "archived_evaluation",
        "candidate_policy_equivalence",
        "candidate_inherited_evaluation",
        "platform_qualification",
        "application_write_budget",
        "highest_verified_boundary",
        "highest_boundary_recovery",
    ] {
        claim(
            &mut claims,
            id,
            Verdict::Pending,
            "required measured evidence missing",
        );
    }
    for target in TARGETS {
        claim(
            &mut claims,
            &format!("training_{target}"),
            Verdict::Pending,
            "verified durable target not reached",
        );
    }
    for id in [
        "strategic_superiority",
        "production_readiness",
        "solver_convergence",
        "full_scale_cross_platform_training",
    ] {
        claim(
            &mut claims,
            id,
            Verdict::Unsupported,
            "outside measured release feasibility",
        );
    }
    let mut singleton = BTreeSet::new();
    let mut drills = BTreeSet::new();
    let mut training = Vec::new();
    let mut admission = false;
    for receipt in &bundle.receipts {
        match &receipt.measurement {
            Measurement::Admission { doctor, command } => {
                require(
                    singleton.insert("admission"),
                    "duplicate admission evidence",
                )?;
                bind_command(bundle, raw, doctor, command)?;
                admission = verify_admission(bundle, doctor, command)?;
                if admission {
                    measured(
                        &mut claims,
                        "admission",
                        "certified doctor admitted the frozen profile",
                    );
                } else {
                    claim(
                        &mut claims,
                        "admission",
                        Verdict::Pending,
                        "HOST_LIMIT: certified trainer admission refused",
                    );
                }
            }
            Measurement::Training {
                state,
                command,
                events,
                telemetry,
            } => {
                bind_command(bundle, raw, state, command)?;
                training.push(validate_training(
                    bundle, state, command, events, telemetry,
                )?);
            }
            Measurement::Recovery {
                drill,
                before,
                after,
                command,
                expected_lost_passes,
                intermediate,
            } => {
                require(drills.insert(*drill), "duplicate recovery drill")?;
                bind_command(bundle, raw, after, command)?;
                verify_recovery(
                    bundle,
                    *drill,
                    before,
                    after,
                    command,
                    *expected_lost_passes,
                    intermediate.as_deref(),
                )?;
            }
            Measurement::ArchivedEvaluation {
                analysis,
                groups,
                python,
                replay,
            } => {
                require(
                    singleton.insert("archive"),
                    "duplicate archived evaluation evidence",
                )?;
                verify_archive(bundle, analysis, groups, python, replay)?;
                measured(
                    &mut claims,
                    "archived_evaluation",
                    "8,192 checked groups; frozen chips, uncertainty, coverage and original promotion decisions preserved",
                );
            }
            Measurement::PolicyEquivalence {
                report,
                reference,
                candidate,
                restored,
            } => {
                require(
                    singleton.insert("policy"),
                    "duplicate candidate policy evidence",
                )?;
                verify_policy(bundle, report, reference, candidate, restored)?;
                measured(
                    &mut claims,
                    "candidate_policy_equivalence",
                    "all semantic rows, actions and f32 bits matched across distinct schedule identities and restoration",
                );
            }
            Measurement::Platform { report } => {
                require(
                    singleton.insert("platform"),
                    "duplicate platform qualification evidence",
                )?;
                verify_platform(bundle, report)?;
                measured(
                    &mut claims,
                    "platform_qualification",
                    "bounded native qualification and platform interchange",
                );
            }
        }
    }
    if !training.is_empty() {
        let detail = format!(
            "training/recovery/export accounted {} bytes in {:.3} seconds; {} aggregate, {} process-telemetry plus retained log/journal allowances, {} bounded output/log file operations",
            accounting.writes,
            accounting.seconds,
            accounting.aggregate_commands,
            accounting.telemetry_commands,
            accounting.bounded_file_commands
        );
        if accounting.unmeasured_commands.is_empty() {
            measured(&mut claims, "application_write_budget", detail);
        } else {
            claim(
                &mut claims,
                "application_write_budget",
                Verdict::Pending,
                format!(
                    "{detail}; counters or bounded output absent for {}",
                    accounting.unmeasured_commands.join(", ")
                ),
            );
        }
        require(
            bundle.manifest.identity_report.is_some(),
            "training evidence lacks verified config identity report",
        )?;
        require(admission, "training evidence lacks certified admission")?;
        training.sort_by_key(|segment| segment.start);
        let mut end = 0;
        let mut seconds = 0.0;
        let mut writes = 0u64;
        for segment in training {
            require(
                segment.start == end,
                "cross-run, duplicate or noncontiguous training segment",
            )?;
            end = segment.end;
            seconds += segment.seconds;
            writes = writes
                .checked_add(segment.writes)
                .ok_or_else(|| EvidenceError::Invalid("application write total overflow".into()))?;
            require(
                seconds <= 14_400.0 && writes <= 150 * GIB,
                "cumulative training resources exceeded",
            )?;
            if TARGETS.contains(&end) {
                measured(
                    &mut claims,
                    &format!("training_{end}"),
                    format!("{end} committed and durable passes"),
                );
            }
        }
        retained_boundary(bundle, "candidate/final-pair", INITIAL_PASSES)?;
        if end > INITIAL_PASSES {
            retained_boundary(bundle, "candidate/highest-verified-run", end)?;
            if bundle.identity("training/highest-recovery.json").is_ok() {
                highest_recovery(bundle, end)?;
                measured(
                    &mut claims,
                    "highest_boundary_recovery",
                    format!(
                        "independent protected {end}-pass copy restored with zero work and its exact f32 policy exported and audited"
                    ),
                );
            }
            if bundle
                .identity("training/target-forecast-1000032-10000032.json")
                .is_ok()
            {
                let forecast: Value =
                    bundle.json("training/target-forecast-1000032-10000032.json")?;
                same(&forecast, "/schema", json!("release-target-forecast-v1"))?;
                same(&forecast, "/from_pass", json!(end))?;
                same(&forecast, "/growth_margin_percent", json!(20))?;
                same(&forecast, "/admitted", json!(false))?;
                let target = number(&forecast, "/target")?;
                require(
                    TARGETS.contains(&target) && target > end,
                    "incompatible forecast refusal target",
                )?;
                let seconds = forecast["projected_remaining_seconds"]
                    .as_f64()
                    .ok_or_else(|| {
                        EvidenceError::Invalid("forecast time projection missing".into())
                    })?;
                let writes = number(&forecast, "/projected_remaining_writes")?;
                require(
                    seconds + accounting.seconds >= 14_400.0
                        || writes.saturating_add(accounting.writes) >= 150 * GIB,
                    "future-target refusal does not exceed frozen measured budget",
                )?;
                claim(
                    &mut claims,
                    &format!("training_{target}"),
                    Verdict::Pending,
                    format!(
                        "extension refused at {end}: 20% growth-margin projection of {seconds:.3} further seconds and {writes} further write bytes exceeds remaining budget"
                    ),
                );
            }
        }
        measured(
            &mut claims,
            "highest_verified_boundary",
            format!("{end} committed and durable passes across contiguous measured segments"),
        );
    }
    let candidate_drills = [
        RecoveryDrill::ZeroWork,
        RecoveryDrill::DeterministicContinuation,
        RecoveryDrill::CorruptCurrent,
        RecoveryDrill::CorruptNewest,
        RecoveryDrill::ControlledShutdown,
        RecoveryDrill::BothInvalid,
    ];
    if candidate_drills.iter().all(|drill| drills.contains(drill)) {
        require(
            claims["training_100032"].verdict == Verdict::VerifiedFeasibility,
            "candidate recovery lacks the uninterrupted control",
        )?;
        measured(
            &mut claims,
            "operator_recovery",
            "six independently measured operator recovery drills",
        );
    }
    if claims["operator_recovery"].verdict == Verdict::VerifiedFeasibility
        && claims["highest_boundary_recovery"].verdict == Verdict::Pending
        && claims["highest_verified_boundary"].detail
            == format!(
                "{INITIAL_PASSES} committed and durable passes across contiguous measured segments"
            )
    {
        measured(
            &mut claims,
            "highest_boundary_recovery",
            "control boundary recovered and independently replayed",
        );
    }
    if bundle.predecessor.is_some() && drills.contains(&RecoveryDrill::Predecessor) {
        measured(
            &mut claims,
            "protected_predecessor",
            "verified protected predecessor rollback",
        );
    }
    if claims["candidate_policy_equivalence"].verdict == Verdict::VerifiedFeasibility
        && claims["archived_evaluation"].verdict == Verdict::VerifiedFeasibility
    {
        measured(
            &mut claims,
            "candidate_inherited_evaluation",
            "policy equivalence binds archived evaluation to candidate",
        );
    }
    let claims_path = bundle.root.join(crate::evidence::CLAIMS);
    if claims_path.exists() {
        let path = crate::evidence::secure_path(&bundle.root, crate::evidence::CLAIMS)?;
        let stored: Value = read_json(&path)?;
        same(&stored, "/schema", json!(1))?;
        same(
            &stored,
            "/candidate_id",
            json!(bundle.manifest.candidate_id),
        )?;
        same(&stored, "/manifest_blake3", json!(bundle.manifest_digest))?;
        same(
            &stored,
            "/claims",
            serde_json::to_value(&claims).expect("serializable claims"),
        )?;
        same(&stored, "/publication_eligible", json!(false))?;
        same(&stored, "/reviewer_approved", json!(false))?;
    }
    Ok(claims)
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Review {
    schema: u32,
    reviewer: String,
    manifest_blake3: String,
    decision: String,
    accepted_claims: BTreeSet<String>,
    exclusions: BTreeSet<String>,
    attestation: String,
}

#[derive(Debug, Serialize)]
pub struct Qualification {
    pub schema: u32,
    pub candidate_id: String,
    pub manifest_blake3: String,
    pub claims: Claims,
    pub reviewer_approved: bool,
    pub publication_eligible: bool,
    pub blockers: Vec<String>,
}

pub fn qualify(root: &Path, review: Option<&Path>) -> Result<Qualification> {
    let bundle = load(root)?;
    let claims = assess(&bundle)?;
    let mut blockers = Vec::new();
    for id in [
        "admission",
        "training_100032",
        "operator_recovery",
        "protected_predecessor",
        "archived_evaluation",
        "candidate_policy_equivalence",
        "candidate_inherited_evaluation",
        "platform_qualification",
        "application_write_budget",
        "highest_boundary_recovery",
    ] {
        if claims[id].verdict != Verdict::VerifiedFeasibility {
            blockers.push(format!("{id}: {}", claims[id].detail));
        }
    }
    let mut reviewer_approved = false;
    if let Some(path) = review {
        let review: Review = read_json(path)?;
        require(
            review.schema == 1 && review.manifest_blake3 == bundle.manifest_digest,
            "detached reviewer decision is stale or incompatible",
        )?;
        let accepted: BTreeSet<_> = claims
            .iter()
            .filter(|(_, claim)| claim.verdict == Verdict::VerifiedFeasibility)
            .map(|(id, _)| id.clone())
            .collect();
        let exclusions: BTreeSet<_> = claims
            .keys()
            .filter(|id| !accepted.contains(*id))
            .cloned()
            .collect();
        require(
            !review.reviewer.trim().is_empty()
                && !review.attestation.trim().is_empty()
                && review.accepted_claims == accepted
                && review.exclusions == exclusions,
            "review decision lacks personal attestation or exact claim scope",
        )?;
        require(
            matches!(review.decision.as_str(), "approve" | "reject"),
            "unrecognized review decision",
        )?;
        reviewer_approved = review.decision == "approve";
    }
    if !reviewer_approved {
        blockers.push("independent detached reviewer approval pending or rejected".into());
    }
    Ok(Qualification {
        schema: 1,
        candidate_id: bundle.manifest.candidate_id,
        manifest_blake3: bundle.manifest_digest,
        claims,
        reviewer_approved,
        publication_eligible: blockers.is_empty(),
        blockers,
    })
}
