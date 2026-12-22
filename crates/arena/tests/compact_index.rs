use std::{fs, path::Path};

use rinnegan_abstraction::MenuId;
use rinnegan_arena::{
    Blueprint, Encoding, IndexLayout, ReaderLimits, ReaderOptions,
    codec::{EncodedProbabilities, RowMatch},
    export::{ExportOptions, export},
};
use rinnegan_cards::deal;
use rinnegan_game::{HandContext, PublicState, Street, apply};
use rinnegan_store::policy::{
    CONTRACT, DecisionKey, MAGIC, PathEdge, RunIdentity, reference_rules, write_actions,
    write_identity, write_key,
};

fn fixture(source: &Path, destination: &Path, encoding: Encoding) -> usize {
    let rules = reference_rules().unwrap();
    let context = HandContext::new("compact fixture", deal(17, 0)).unwrap();
    let initial = PublicState::with_context(&rules, &context).unwrap();
    let actor = initial.snapshot().phase.actor().unwrap();
    let menu = MenuId::SmallV1.generate(&initial, actor).unwrap();
    let first_width = menu.actions().len();
    let mut decisions = vec![(Vec::new(), initial.clone())];
    for (ordinal, &action) in menu.actions().iter().enumerate() {
        let next = apply(&initial, actor, action).unwrap();
        if next.snapshot().phase.actor().is_some() {
            decisions.push((vec![PathEdge::ActionOrdinal(ordinal as u8)], next));
        }
    }
    let mut source_bytes = MAGIC.to_vec();
    source_bytes.extend_from_slice(CONTRACT);
    write_identity(
        &mut source_bytes,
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
    let rows = decisions.len() as u64 * 169;
    for value in [96, rows, rows, 0, 0, 0] {
        source_bytes.extend_from_slice(&value.to_le_bytes());
    }
    for (path, state) in decisions {
        let actor = state.snapshot().phase.actor().unwrap();
        let menu = MenuId::SmallV1.generate(&state, actor).unwrap();
        for bucket in 0..169 {
            write_key(
                &mut source_bytes,
                &DecisionKey {
                    path: path.clone(),
                    street: Street::Preflop,
                    actor,
                    bucket,
                },
            )
            .unwrap();
            write_actions(&mut source_bytes, menu.actions()).unwrap();
            for index in 0..menu.actions().len() {
                let p = if index == 0 {
                    1.0_f32
                } else if index == 1 {
                    f32::MIN_POSITIVE
                } else {
                    0.0
                };
                source_bytes.extend_from_slice(&p.to_le_bytes());
            }
        }
    }
    let digest = blake3::hash(&source_bytes);
    source_bytes.extend_from_slice(digest.as_bytes());
    fs::write(source, source_bytes).unwrap();
    export(
        source,
        destination,
        &ExportOptions {
            limits: ReaderLimits::default(),
            buckets: [4; 3],
            variant: "R1".into(),
            variant_fingerprint: "01".repeat(32),
            generation: "compact-96".into(),
            encoding,
            expected_source_digest: None,
            buffer_bytes: 4096,
        },
    )
    .unwrap();
    first_width
}

fn open(path: &Path, layout: IndexLayout, block_rows: usize, cache_mib: usize) -> Blueprint {
    Blueprint::open_with_options(
        path,
        ReaderLimits::default(),
        ReaderOptions {
            layout,
            block_rows,
            cache_mib,
        },
    )
    .unwrap()
}

#[test]
fn compact_index() {
    let directory = tempfile::tempdir().unwrap();
    let source = directory.path().join("source");
    let path = directory.path().join("blueprint");
    for encoding in [Encoding::F32, Encoding::U8] {
        let path = if encoding == Encoding::F32 {
            path.clone()
        } else {
            directory.path().join("blueprint-u8")
        };
        fixture(&source, &path, encoding);
        let reference = Blueprint::open(&path, ReaderLimits::default()).unwrap();
        assert!(reference.row_count() > 256);
        for layout in [
            IndexLayout::SharedChecksum,
            IndexLayout::Relative32,
            IndexLayout::Relative16,
        ] {
            for block_rows in [64, 256] {
                let reader = open(&path, layout, block_rows, 0);
                assert_eq!(reader.digest(), reference.digest());
                assert_eq!(reader.row_count(), reference.row_count());
                assert!(reader.index_bytes() * 4 < reference.index_bytes());
                let mut count = 0;
                reader
                    .scan_rows(|row| {
                        let expected = reference.row_at(count).unwrap();
                        assert_eq!(*row, expected);
                        if let (EncodedProbabilities::F32(a), EncodedProbabilities::F32(b)) =
                            (&row.probabilities, &expected.probabilities)
                        {
                            assert!(a.iter().zip(b).all(|(a, b)| a.to_bits() == b.to_bits()));
                        }
                        count += 1;
                    })
                    .unwrap();
                assert_eq!(count, reference.row_count());
                for index in [0, 63, 64, 255, 256, reference.row_count() - 1] {
                    let row = reference.row_at(index).unwrap();
                    assert_eq!(reader.row_at(index).unwrap(), row);
                    assert_eq!(reader.find(&row.key).unwrap(), RowMatch::Exact(row.clone()));
                    assert!(reader.contains_prefix(&row.key.path).unwrap());
                    assert_eq!(
                        reader.sibling_buckets(&row.key).unwrap(),
                        reference.sibling_buckets(&row.key).unwrap()
                    );
                }
                assert!(reader.row_at(reader.row_count()).is_err());
                assert_eq!(reader.memory_usage().unwrap().cache_bytes, 0);
            }
        }
    }
    let limits = ReaderLimits {
        index_bytes: 0,
        ..ReaderLimits::default()
    };
    assert!(
        Blueprint::open_with_options(
            &path,
            limits,
            ReaderOptions {
                layout: IndexLayout::Relative16,
                block_rows: 64,
                cache_mib: 0
            }
        )
        .is_err()
    );
    assert!(
        Blueprint::open_with_options(
            &path,
            ReaderLimits::default(),
            ReaderOptions {
                layout: IndexLayout::Relative16,
                block_rows: 128,
                cache_mib: 0
            }
        )
        .is_err()
    );
}

#[test]
fn verified_cache() {
    let directory = tempfile::tempdir().unwrap();
    let source = directory.path().join("source");
    let path = directory.path().join("blueprint");
    let width = fixture(&source, &path, Encoding::F32);
    let original = fs::read(&path).unwrap();
    let uncached = open(&path, IndexLayout::Relative16, 64, 0);
    let cached = open(&path, IndexLayout::SharedChecksum, 64, 4);
    let expected = cached.row_at(0).unwrap();
    std::thread::scope(|scope| {
        for _ in 0..8 {
            let expected = &expected;
            let cached = &cached;
            scope.spawn(move || {
                for _ in 0..8 {
                    assert_eq!(&cached.row_at(0).unwrap(), expected);
                }
            });
        }
    });
    let stats = cached.read_statistics().unwrap();
    assert_eq!(stats.block_checks, 1);
    assert_eq!(stats.cache_hits, 64);
    assert!(cached.memory_usage().unwrap().cache_bytes <= 4 * 1024 * 1024);

    // Corrupt a different row in the same block; the requested row is untouched.
    let mut corrupted = original.clone();
    let row_len = 6 + 1 + width * (9 + 4) + 1;
    corrupted[8 + row_len] ^= 1;
    fs::write(&path, corrupted).unwrap();
    assert!(uncached.row_at(0).is_err());
    assert_eq!(cached.row_at(0).unwrap(), expected);
    assert!(
        cached
            .scan_rows(|_| panic!("corrupt block must not be decoded"))
            .is_err()
    );
    assert!(cached.row_at(0).is_err());
    assert!(Blueprint::open(&path, ReaderLimits::default()).is_err());
    fs::write(&path, &original).unwrap();
    assert_eq!(cached.row_at_strict(0).unwrap(), expected);
    assert_eq!(cached.row_at(0).unwrap(), expected);

    let mut changed_metadata = original.clone();
    let footer = original.len() - 72;
    let metadata_len =
        u64::from_le_bytes(original[footer..footer + 8].try_into().unwrap()) as usize;
    changed_metadata[footer - metadata_len] ^= 1;
    fs::write(&path, changed_metadata).unwrap();
    assert!(
        cached
            .scan_rows(|_| panic!("invalid envelope must fail before row decoding"))
            .is_err()
    );
    fs::write(&path, &original).unwrap();

    // A replacement path denotes a different artifact; the original open handle
    // remains bound to its verified immutable snapshot.
    let old_path = directory.path().join("old-blueprint");
    fs::rename(&path, &old_path).unwrap();
    let mut replacement = original;
    replacement[8] ^= 1;
    fs::write(&path, replacement).unwrap();
    assert_eq!(cached.row_at_strict(0).unwrap(), expected);
    assert!(Blueprint::open(&path, ReaderLimits::default()).is_err());
}
