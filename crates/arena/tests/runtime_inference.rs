//! Runtime inference acceptance fixtures. All sources are isolated temporary files.
use std::{fs, path::Path, sync::Barrier, thread};

use rinnegan_abstraction::{
    MenuId,
    artifact::{ArtifactSpec, VerifiedArtifact, build_artifact},
};
use rinnegan_arena::{
    Blueprint, BlueprintError, CacheStrategy, Encoding, IndexLayout, ReaderLimits, ReaderOptions,
    RuntimeBackend, RuntimeOptions,
    codec::{BlueprintRow, EncodedProbabilities},
    export::{ExportOptions, export},
    lookup::{
        Lookup, LookupError, VisibleQuery, generate_corpus, replay_memory, replay_parallel,
        replay_stream,
    },
};
use rinnegan_cards::{Card, deal};
use rinnegan_game::{HandContext, PublicState, Street, ValidatedRules, apply};
use rinnegan_store::policy::{
    CONTRACT, DecisionKey, MAGIC, PathEdge, RunIdentity, reference_rules, write_actions,
    write_identity, write_key,
};

struct Fixture {
    directory: tempfile::TempDir,
    rules: ValidatedRules,
    model: VerifiedArtifact,
}

impl Fixture {
    fn new() -> Self {
        let directory = tempfile::tempdir().unwrap();
        let rules = reference_rules().unwrap();
        let model = build_artifact(
            &directory.path().join("model.json"),
            ArtifactSpec {
                seed: 17,
                buckets: [4; 3],
                training_count: 128,
                held_out_count: 32,
                card_budget_bytes: 8 * 1024 * 1024,
            },
        )
        .unwrap();
        Self {
            directory,
            rules,
            model,
        }
    }

    fn blueprint(&self, encoding: Encoding) -> std::path::PathBuf {
        let context = HandContext::new("runtime fixture", deal(17, 0)).unwrap();
        let initial = PublicState::with_context(&self.rules, &context).unwrap();
        let actor = initial.snapshot().phase.actor().unwrap();
        let menu = MenuId::SmallV1.generate(&initial, actor).unwrap();
        let mut decisions = vec![(Vec::new(), initial.clone())];
        for (ordinal, &action) in menu.actions().iter().enumerate() {
            let next = apply(&initial, actor, action).unwrap();
            if next.snapshot().phase.actor().is_some() {
                decisions.push((vec![PathEdge::ActionOrdinal(ordinal as u8)], next));
            }
        }
        let mut source = MAGIC.to_vec();
        source.extend_from_slice(CONTRACT);
        write_identity(
            &mut source,
            &RunIdentity {
                experiment: [1; 32],
                rules: *self.rules.fingerprint().as_bytes(),
                menu: *MenuId::SmallV1.digest().as_bytes(),
                artifact: self.model.identity(),
                seed: 17,
                stop_after_passes: 96,
            },
        )
        .unwrap();
        let rows = decisions.len() as u64 * 169;
        for value in [96, rows, rows, 0, 0, 0] {
            source.extend_from_slice(&value.to_le_bytes());
        }
        for (path, state) in decisions {
            let actor = state.snapshot().phase.actor().unwrap();
            let menu = MenuId::SmallV1.generate(&state, actor).unwrap();
            for bucket in 0..169 {
                write_key(
                    &mut source,
                    &DecisionKey {
                        path: path.clone(),
                        street: Street::Preflop,
                        actor,
                        bucket,
                    },
                )
                .unwrap();
                write_actions(&mut source, menu.actions()).unwrap();
                for index in 0..menu.actions().len() {
                    let p = if index == 0 {
                        1.0_f32
                    } else if index == 1 {
                        f32::MIN_POSITIVE
                    } else {
                        0.0
                    };
                    source.extend_from_slice(&p.to_le_bytes());
                }
            }
        }
        let checksum = blake3::hash(&source);
        source.extend_from_slice(checksum.as_bytes());
        let source_path = self.directory.path().join("source");
        fs::write(&source_path, source).unwrap();
        let destination = self
            .directory
            .path()
            .join(format!("blueprint-{encoding:?}"));
        export(
            &source_path,
            &destination,
            &ExportOptions {
                limits: ReaderLimits::default(),
                buckets: [4; 3],
                variant: "R1".into(),
                variant_fingerprint: "01".repeat(32),
                generation: "runtime-96".into(),
                encoding,
                expected_source_digest: None,
                buffer_bytes: 4096,
            },
        )
        .unwrap();
        destination
    }

    fn queries(&self) -> Vec<VisibleQuery> {
        let corpus = generate_corpus(&self.rules, 25001, 4).unwrap();
        let shared = corpus.iter().find(|q| q.street == Street::Flop).unwrap();
        let mut invalid = shared.clone();
        invalid.hole_cards[1] = invalid.hole_cards[0];
        let mut queries = vec![corpus[0].clone(), shared.clone(), shared.clone(), invalid];
        for first in 0..52 {
            for second in first + 1..52 {
                let hole = [
                    Card::try_from(first).unwrap(),
                    Card::try_from(second).unwrap(),
                ];
                if hole.iter().all(|card| !shared.board.contains(card)) {
                    queries.push(VisibleQuery {
                        hole_cards: hole,
                        ..shared.clone()
                    });
                }
                if queries.len() == 128 {
                    queries.extend(corpus);
                    return queries;
                }
            }
        }
        panic!("flop must permit at least 124 distinct hole-card alternatives")
    }
}

fn assert_row(actual: &BlueprintRow, expected: &BlueprintRow) {
    assert_eq!(actual, expected);
    if let (EncodedProbabilities::F32(a), EncodedProbabilities::F32(b)) =
        (&actual.probabilities, &expected.probabilities)
    {
        assert!(a.iter().zip(b).all(|(a, b)| a.to_bits() == b.to_bits()));
    }
}

#[test]
fn block_boundaries() {
    let fixture = Fixture::new();
    for encoding in [Encoding::F32, Encoding::U8] {
        let path = fixture.blueprint(encoding);
        let reference = Blueprint::open(&path, ReaderLimits::default()).unwrap();
        for block_rows in [8, 16, 32, 64, 128, 256] {
            let reader = Blueprint::open_with_options(
                &path,
                ReaderLimits::default(),
                ReaderOptions {
                    layout: IndexLayout::Relative16,
                    block_rows,
                    cache_mib: 0,
                },
            )
            .unwrap();
            let mut index = 0;
            reader
                .scan_rows(|row| {
                    assert_row(row, &reference.row_at(index).unwrap());
                    index += 1;
                })
                .unwrap();
            assert_eq!(index, reference.row_count());
            for i in 0..index {
                assert_row(&reader.row_at(i).unwrap(), &reference.row_at(i).unwrap());
            }
            assert!(reader.row_at(index).is_err());
        }
    }
}

fn options(backend: RuntimeBackend, strategy: CacheStrategy, workers: usize) -> RuntimeOptions {
    RuntimeOptions {
        reader: ReaderOptions {
            layout: IndexLayout::Relative16,
            block_rows: 16,
            cache_mib: if matches!(backend, RuntimeBackend::File) {
                4
            } else {
                0
            },
        },
        backend,
        cache_strategy: strategy,
        workers,
        ..RuntimeOptions::default()
    }
}

fn runtime(
    path: &Path,
    backend: RuntimeBackend,
    strategy: CacheStrategy,
    workers: usize,
) -> Blueprint {
    Blueprint::open_runtime(
        path,
        ReaderLimits::default(),
        options(backend, strategy, workers),
    )
    .unwrap()
}

#[test]
fn independent_reads() {
    let fixture = Fixture::new();
    let path = fixture.blueprint(Encoding::F32);
    let reference = Blueprint::open(&path, ReaderLimits::default()).unwrap();
    let reader = runtime(&path, RuntimeBackend::File, CacheStrategy::WorkerLocal, 8);
    let expected: Vec<_> = (0..reference.row_count())
        .map(|i| reference.row_at(i).unwrap())
        .collect();
    let start = Barrier::new(8);
    let sessions: Vec<_> = (0..8).map(|_| reader.worker().unwrap()).collect();
    thread::scope(|scope| {
        for (worker, mut session) in sessions.into_iter().enumerate() {
            let (expected, start) = (&expected, &start);
            scope.spawn(move || {
                start.wait();
                for i in 0..2048 {
                    let row = (i * 193 + worker * 17) % expected.len();
                    assert_row(&session.row_at(row).unwrap(), &expected[row]);
                }
            });
        }
    });
    assert!(reader.memory_usage().unwrap().cache_bytes <= 4 * 1024 * 1024);
}

#[test]
fn cache_contention() {
    let fixture = Fixture::new();
    let path = fixture.blueprint(Encoding::U8);
    let reference = Blueprint::open(&path, ReaderLimits::default()).unwrap();
    let expected: Vec<_> = (0..reference.row_count())
        .map(|i| reference.row_at(i).unwrap())
        .collect();
    let reader = runtime(&path, RuntimeBackend::File, CacheStrategy::ShardedShared, 8);
    let start = Barrier::new(8);
    let sessions: Vec<_> = (0..8).map(|_| reader.worker().unwrap()).collect();
    thread::scope(|scope| {
        for (worker, mut session) in sessions.into_iter().enumerate() {
            let (reader, expected, start) = (&reader, &expected, &start);
            scope.spawn(move || {
                start.wait();
                for i in 0..512 {
                    let row = if i % 2 == 0 {
                        0
                    } else {
                        (i * 59 + worker) % expected.len()
                    };
                    if worker == 0 && i % 16 == 0 {
                        reader.invalidate_caches().unwrap();
                    }
                    assert_row(&session.row_at(row).unwrap(), &expected[row]);
                }
            });
        }
    });
    assert!(reader.memory_usage().unwrap().cache_bytes <= 4 * 1024 * 1024);
    let mut corrupted = fs::read(&path).unwrap();
    corrupted[8] ^= 1;
    fs::write(&path, corrupted).unwrap();
    reader.invalidate_caches().unwrap();
    assert!(reader.audit_source().is_err());
    assert!(reader.worker().unwrap().row_at(0).is_err());
}

#[test]
fn resident_snapshot() {
    let fixture = Fixture::new();
    let path = fixture.blueprint(Encoding::F32);
    let reader = runtime(
        &path,
        RuntimeBackend::Resident,
        CacheStrategy::WorkerLocal,
        4,
    );
    let reference = Blueprint::open(&path, ReaderLimits::default()).unwrap();
    let expected: Vec<_> = (0..reference.row_count())
        .map(|i| reference.row_at(i).unwrap())
        .collect();
    reader.audit_source().unwrap();
    let mut bytes = fs::read(&path).unwrap();
    bytes[8] ^= 1;
    fs::rename(&path, fixture.directory.path().join("original-blueprint")).unwrap();
    fs::write(&path, &bytes).unwrap();
    assert!(reader.audit_source().is_err());
    thread::scope(|scope| {
        for _ in 0..4 {
            let (reader, expected) = (&reader, &expected);
            scope.spawn(move || {
                let mut session = reader.worker().unwrap();
                for (i, row) in expected.iter().enumerate() {
                    assert_row(&session.row_at(i).unwrap(), row);
                }
            });
        }
    });
    fs::write(&path, &bytes[..8]).unwrap();
    assert!(reader.audit_source().is_err());
    assert_row(&reader.row_at(0).unwrap(), &expected[0]);
}

#[test]
fn mapping_guard() {
    let fixture = Fixture::new();
    let path = fixture.blueprint(Encoding::U8);
    #[cfg(windows)]
    let expected = Blueprint::open(&path, ReaderLimits::default())
        .unwrap()
        .row_at(0)
        .unwrap();
    let writer = fs::OpenOptions::new().write(true).open(&path).unwrap();
    let config = options(RuntimeBackend::Mapped, CacheStrategy::WorkerLocal, 1);
    assert!(Blueprint::open_runtime(&path, ReaderLimits::default(), config).is_err());
    drop(writer);
    match Blueprint::open_runtime(&path, ReaderLimits::default(), config) {
        #[cfg(not(windows))]
        Ok(_) => panic!("ordinary Linux file must refuse mapping"),
        #[cfg(windows)]
        Ok(reader) => {
            assert_row(&reader.row_at(0).unwrap(), &expected);
            assert!(fs::OpenOptions::new().write(true).open(&path).is_err());
            reader.audit_source().unwrap();
        }
        Err(error) => {
            assert!(matches!(
                error,
                BlueprintError::Incompatible(_) | BlueprintError::Io(_)
            ));
        }
    }
}

fn assert_lookup(actual: Result<Lookup, LookupError>, expected: &Result<Lookup, LookupError>) {
    match (actual, expected) {
        (Ok(actual), Ok(expected)) => {
            assert_eq!(&actual, expected);
            assert!(
                actual
                    .probabilities
                    .iter()
                    .zip(&expected.probabilities)
                    .all(|(a, b)| a.to_bits() == b.to_bits())
            );
        }
        (Err(actual), Err(expected)) => {
            assert_eq!(
                std::mem::discriminant(&actual),
                std::mem::discriminant(expected)
            );
            assert_eq!(actual.to_string(), expected.to_string());
        }
        (actual, expected) => panic!("lookup mismatch: {actual:?} versus {expected:?}"),
    }
}

#[test]
fn batch_parity() {
    let fixture = Fixture::new();
    let path = fixture.blueprint(Encoding::F32);
    let reader = runtime(&path, RuntimeBackend::File, CacheStrategy::ShardedShared, 1);
    let queries = fixture.queries();
    let reference = Blueprint::open(&path, ReaderLimits::default()).unwrap();
    for size in [1, 8, 32, 128] {
        let inputs: Vec<_> = queries.iter().cycle().take(size).cloned().collect();
        let expected: Vec<_> = inputs
            .iter()
            .map(|q| reference.lookup(q, &fixture.rules, &fixture.model))
            .collect();
        let actual = reader
            .lookup_batch(&inputs, &fixture.rules, &fixture.model)
            .unwrap();
        assert_eq!(actual.len(), size);
        for (actual, expected) in actual.into_iter().zip(&expected) {
            assert_lookup(actual, expected);
        }
        let rows: Vec<_> = (0..size)
            .map(|i| {
                if i % 7 == 0 {
                    reader.row_count()
                } else {
                    i % 13
                }
            })
            .collect();
        let mut session = reader.worker().unwrap();
        let actual = session.rows_at(&rows).unwrap();
        assert_eq!(actual.len(), size);
        for (actual, row) in actual.into_iter().zip(rows) {
            match reference.row_at(row) {
                Ok(expected) => assert_row(&actual.unwrap(), &expected),
                Err(_) => assert!(actual.is_err()),
            }
        }
    }
}

#[test]
fn parallel_replay() {
    let fixture = Fixture::new();
    let path = fixture.blueprint(Encoding::U8);
    let reference = Blueprint::open(&path, ReaderLimits::default()).unwrap();
    let queries = fixture.queries();
    let expected: Vec<_> = queries
        .iter()
        .map(|q| reference.lookup(q, &fixture.rules, &fixture.model))
        .collect();
    for workers in [1, 4, 8, 16, 32] {
        let reader = runtime(
            &path,
            RuntimeBackend::File,
            CacheStrategy::WorkerLocal,
            workers,
        );
        let mut count = 0;
        replay_parallel(
            &reader,
            &fixture.rules,
            &fixture.model,
            &queries,
            workers,
            8,
            |id, actual| {
                assert_eq!(id, count);
                assert_lookup(actual, &expected[id]);
                count += 1;
                Ok(())
            },
        )
        .unwrap();
        assert_eq!(count, queries.len());
    }
}

#[test]
fn concurrent_query_reservations() {
    let fixture = Fixture::new();
    let path = fixture.blueprint(Encoding::F32);
    let queries = fixture.queries();
    let mut config = options(RuntimeBackend::File, CacheStrategy::WorkerLocal, 2);
    let generous = Blueprint::open_runtime(&path, ReaderLimits::default(), config).unwrap();
    let reservation = replay_memory(&generous, &fixture.model, 1, 8)
        .unwrap()
        .reserved_bytes;
    let headroom = generous.runtime_headroom_bytes().unwrap().unwrap();
    config.memory_bytes -= headroom - reservation;
    drop(generous);
    let reader = Blueprint::open_runtime(&path, ReaderLimits::default(), config).unwrap();
    assert_eq!(reader.runtime_headroom_bytes().unwrap(), Some(reservation));

    thread::scope(|scope| {
        let (ready_tx, ready_rx) = std::sync::mpsc::channel();
        let (release_tx, release_rx) = std::sync::mpsc::channel();
        let (reader_ref, fixture_ref, query) = (&reader, &fixture, &queries[0]);
        let first = scope.spawn(move || {
            replay_stream::<LookupError>(
                reader_ref,
                &fixture_ref.rules,
                &fixture_ref.model,
                1,
                8,
                |submit| {
                    ready_tx.send(()).unwrap();
                    release_rx.recv().unwrap();
                    submit(query.clone())
                },
                |_, result, _| {
                    result?;
                    Ok(())
                },
            )
        });
        ready_rx.recv().unwrap();
        let remaining = reader.runtime_headroom_bytes().unwrap();
        let scalar = reader.lookup(&queries[0], &fixture.rules, &fixture.model);
        let batch =
            reader
                .worker()
                .unwrap()
                .lookup_batch(&queries[..1], &fixture.rules, &fixture.model);
        let second = replay_parallel(
            &reader,
            &fixture.rules,
            &fixture.model,
            &queries[..1],
            1,
            1,
            |_, _| Ok(()),
        );
        release_tx.send(()).unwrap();
        first.join().unwrap().unwrap();
        assert_eq!(remaining, Some(0));
        assert!(matches!(scalar, Err(LookupError::Capacity)));
        assert!(matches!(batch, Err(LookupError::Capacity)));
        assert!(matches!(second, Err(LookupError::Capacity)));
    });
    assert_eq!(reader.runtime_headroom_bytes().unwrap(), Some(reservation));
    reader
        .lookup_batch(&queries[..8], &fixture.rules, &fixture.model)
        .unwrap();
    let interrupted = replay_stream::<LookupError>(
        &reader,
        &fixture.rules,
        &fixture.model,
        1,
        8,
        |_| Err(LookupError::Invalid("cancelled source")),
        |_, _, _| Ok(()),
    );
    assert!(matches!(
        interrupted,
        Err(LookupError::Invalid("cancelled source"))
    ));
    assert_eq!(reader.runtime_headroom_bytes().unwrap(), Some(reservation));
}

#[test]
fn capacity_refusal() {
    let fixture = Fixture::new();
    let path = fixture.blueprint(Encoding::F32);
    let mut config = options(RuntimeBackend::Resident, CacheStrategy::WorkerLocal, 1);
    config.memory_bytes = 1;
    assert!(matches!(
        Blueprint::open_runtime(&path, ReaderLimits::default(), config),
        Err(BlueprintError::Capacity(_))
    ));
    let limits = ReaderLimits {
        index_bytes: 0,
        ..ReaderLimits::default()
    };
    assert!(
        Blueprint::open_runtime(
            &path,
            limits,
            options(RuntimeBackend::File, CacheStrategy::WorkerLocal, 1)
        )
        .is_err()
    );
    let mut config = options(RuntimeBackend::File, CacheStrategy::WorkerLocal, 1);
    config.reader.cache_mib = usize::MAX;
    assert!(Blueprint::open_runtime(&path, ReaderLimits::default(), config).is_err());
    let reader = runtime(&path, RuntimeBackend::File, CacheStrategy::WorkerLocal, 1);
    assert!(reader.worker().unwrap().rows_at(&[0; 129]).is_err());
    let mut config = options(RuntimeBackend::File, CacheStrategy::WorkerLocal, 1);
    config.workers = usize::MAX;
    assert!(Blueprint::open_runtime(&path, ReaderLimits::default(), config).is_err());
}
