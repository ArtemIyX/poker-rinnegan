use std::{fs, path::Path};

use rinnegan_abstraction::MenuId;
use rinnegan_arena::{
    codec::{Blueprint, Encoding, ReaderLimits},
    export::{ExportOptions, audit, export},
};
use rinnegan_cards::deal;
use rinnegan_game::{HandContext, PublicState, Street};
use rinnegan_store::policy::{
    CONTRACT, DecisionKey, MAGIC, RunIdentity, reference_rules, write_actions, write_identity,
    write_key,
};

fn source(path: &Path) {
    let rules = reference_rules().unwrap();
    let context = HandContext::new("source fixture", deal(17, 0)).unwrap();
    let state = PublicState::with_context(&rules, &context).unwrap();
    let actor = state.snapshot().phase.actor().unwrap();
    let menu = MenuId::SmallV1.generate(&state, actor).unwrap();
    let mut bytes = MAGIC.to_vec();
    bytes.extend_from_slice(CONTRACT);
    write_identity(
        &mut bytes,
        &RunIdentity {
            experiment: [1; 32],
            rules: *rules.fingerprint().as_bytes(),
            menu: *MenuId::SmallV1.digest().as_bytes(),
            artifact: [2; 32],
            seed: 17,
            stop_after_passes: 96,
        },
    )
    .unwrap();
    for count in [96_u64, 1, 1, 0, 0, 0] {
        bytes.extend_from_slice(&count.to_le_bytes());
    }
    write_key(
        &mut bytes,
        &DecisionKey {
            path: vec![],
            street: Street::Preflop,
            actor,
            bucket: 0,
        },
    )
    .unwrap();
    write_actions(&mut bytes, menu.actions()).unwrap();
    for index in 0..menu.actions().len() {
        let probability = match index {
            0 => 1.0_f32,
            1 => f32::MIN_POSITIVE,
            _ => 0.0,
        };
        bytes.extend_from_slice(&probability.to_le_bytes());
    }
    let digest = blake3::hash(&bytes);
    bytes.extend_from_slice(digest.as_bytes());
    fs::write(path, bytes).unwrap();
}

fn options(encoding: Encoding) -> ExportOptions {
    ExportOptions {
        limits: ReaderLimits::default(),
        buckets: [4; 3],
        variant: "R1".into(),
        variant_fingerprint: "01".repeat(32),
        generation: "synthetic-96".into(),
        encoding,
        expected_source_digest: None,
        buffer_bytes: 4096,
    }
}

#[test]
fn rejects_corruption_capacity_incompatibility_and_interrupted_publication() {
    let tmp = tempfile::tempdir().unwrap();
    let source_path = tmp.path().join("source");
    let path = tmp.path().join("blueprint");
    let bad_path = tmp.path().join("corrupt");
    source(&source_path);
    let options = options(Encoding::F32);
    let receipt = export(&source_path, &path, &options).unwrap();
    let original = fs::read(&path).unwrap();

    let mut failed = options.clone();
    failed.expected_source_digest = Some("00".repeat(32));
    assert!(export(&source_path, &path, &failed).is_err());
    assert_eq!(fs::read(&path).unwrap(), original);
    failed.expected_source_digest = None;
    failed.variant = "unknown".into();
    assert!(export(&source_path, &path, &failed).is_err());
    assert_eq!(fs::read(&path).unwrap(), original);
    let mut limits = options.limits;
    limits.index_bytes = 0;
    assert!(Blueprint::open(&path, limits).is_err());
    limits = options.limits;
    limits.max_file_bytes = receipt.file_bytes - 1;
    assert!(Blueprint::open(&path, limits).is_err());

    let mut corrupt = original.clone();
    corrupt[8] ^= 1;
    fs::write(&bad_path, &corrupt).unwrap();
    assert!(Blueprint::open(&bad_path, options.limits).is_err());
    fs::write(&bad_path, &original[..original.len() - 1]).unwrap();
    assert!(Blueprint::open(&bad_path, options.limits).is_err());

    // Forge valid checksums around a wrong namespace. Compatibility still fails.
    let footer = original.len() - 72;
    let length = u64::from_le_bytes(original[footer..footer + 8].try_into().unwrap()) as usize;
    let metadata_start = footer - length;
    let mut metadata: serde_json::Value =
        serde_json::from_slice(&original[metadata_start..footer]).unwrap();
    metadata["namespace"] = "wrong".into();
    let json = serde_json::to_vec(&metadata).unwrap();
    let mut forged = original[..metadata_start].to_vec();
    forged.extend_from_slice(&json);
    forged.extend_from_slice(&(json.len() as u64).to_le_bytes());
    forged.extend_from_slice(&original[footer + 8..footer + 40]);
    forged.extend_from_slice(blake3::hash(&json).as_bytes());
    fs::write(&bad_path, forged).unwrap();
    assert!(Blueprint::open(&bad_path, options.limits).is_err());

    // Swap the first two valid passive actions and repair the section checksum.
    // Replayed menu order is an independent compatibility requirement.
    let mut reordered = original.clone();
    reordered.swap(8 + 6 + 1, 8 + 6 + 1 + 9);
    let digest = blake3::hash(&reordered[8..metadata_start]);
    reordered[footer + 8..footer + 40].copy_from_slice(digest.as_bytes());
    fs::write(&bad_path, reordered).unwrap();
    assert!(Blueprint::open(&bad_path, options.limits).is_err());

    // A row altered after initial verification cannot return changed policy data.
    let opened = Blueprint::open(&path, options.limits).unwrap();
    fs::write(&path, corrupt).unwrap();
    assert!(opened.row_at(0).is_err());
}

#[test]
fn complete_parity_and_support_audit() {
    let tmp = tempfile::tempdir().unwrap();
    let source_path = tmp.path().join("source");
    let f32_path = tmp.path().join("f32");
    let u8_path = tmp.path().join("u8");
    source(&source_path);
    let f32_receipt = export(&source_path, &f32_path, &options(Encoding::F32)).unwrap();
    let u8_receipt = export(&source_path, &u8_path, &options(Encoding::U8)).unwrap();
    let reference = Blueprint::open(&f32_path, ReaderLimits::default()).unwrap();
    let compressed = Blueprint::open(&u8_path, ReaderLimits::default()).unwrap();
    let parity = audit(&source_path, &reference).unwrap();
    let support = audit(&source_path, &compressed).unwrap();
    assert_eq!(parity.max_absolute_error, 0.0);
    assert_eq!(support.streets[0].rows_losing_support, 1);
    assert_eq!(support.streets[0].actions_losing_support, 1);
    assert!(support.streets[0].removed_probability_mass > 0.0);
    // F32 and byte metadata differ by one character, as well as payload savings.
    assert!(u8_receipt.file_bytes < f32_receipt.file_bytes);
    let original = fs::read(&f32_path).unwrap();
    assert!(export(&source_path, &f32_path, &options(Encoding::U8)).is_err());
    assert_eq!(fs::read(&f32_path).unwrap(), original);

    let mut repeat = options(Encoding::F32);
    repeat.buffer_bytes = 65536;
    let repeated = export(&source_path, &f32_path, &repeat).unwrap();
    assert_eq!(repeated.digest, f32_receipt.digest);
}
