//! Read-only exact branch admission audit against one immutable blueprint.
use std::{collections::BTreeSet, error::Error, fs, path::PathBuf};

use clap::Parser;
use rinnegan_abstraction::MenuId;
use rinnegan_arena::{
    Blueprint, ReaderLimits,
    branch_occupancy::{decode_path, path_hex},
};
use rinnegan_cards::deal;
use rinnegan_game::{
    Action, HandContext, Phase, PublicEvent, PublicState, RawRules, Seat, Street, ValidatedRules,
    apply, reveal_next,
};
use rinnegan_store::policy::{DecisionKey, PathEdge, replay_menu};
use serde::Serialize;

#[derive(Parser)]
struct Args {
    #[arg(long)]
    blueprint: PathBuf,
    #[arg(long)]
    rules: PathBuf,
    #[arg(long)]
    selection: PathBuf,
}

#[derive(Debug, Serialize)]
struct Step {
    depth: usize,
    street: Street,
    actor: Option<Seat>,
    menu: Vec<Action>,
    ordinal: Option<u8>,
    event: PublicEvent,
    forced: bool,
}

fn replay(path: &[PathEdge], rules: &ValidatedRules) -> Result<Vec<Step>, Box<dyn Error>> {
    // Public betting and ordered menu depend on the street but not the cards.
    let context = HandContext::new("targeted-trigger-audit", deal(17, 0))?;
    let mut state = PublicState::with_context(rules, &context)?;
    let mut steps = Vec::with_capacity(path.len());
    for (index, edge) in path.iter().enumerate() {
        let (street, actor, menu, ordinal, forced, next) = match (*edge, &state.snapshot().phase) {
            (PathEdge::ActionOrdinal(ordinal), Phase::Betting { actor }) => {
                let menu = MenuId::SmallV1.generate(&state, *actor)?;
                let action = *menu
                    .actions()
                    .get(usize::from(ordinal))
                    .ok_or("illegal ordinal")?;
                let next = apply(&state, *actor, action)?;
                (
                    state.snapshot().street,
                    Some(*actor),
                    menu.actions().to_vec(),
                    Some(ordinal),
                    menu.is_forced(),
                    next,
                )
            }
            (PathEdge::Street(street), Phase::Chance { next_street }) if street == *next_street => {
                (
                    street,
                    None,
                    Vec::new(),
                    None,
                    false,
                    reveal_next(&state, &context)?,
                )
            }
            _ => return Err("targeted path does not replay legally".into()),
        };
        let event = next
            .snapshot()
            .history
            .get(index)
            .ok_or("missing replay event")?
            .clone();
        steps.push(Step {
            depth: index + 1,
            street,
            actor,
            menu,
            ordinal,
            event,
            forced,
        });
        state = next;
    }
    Ok(steps)
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
enum Status {
    RepresentedParentAbsentChild,
    ChildAlreadyRepresented,
    EarlierDivergence,
}

fn status(depth: usize, matched: usize) -> Status {
    if matched == depth {
        Status::ChildAlreadyRepresented
    } else if matched == depth - 1 {
        Status::RepresentedParentAbsentChild
    } else {
        Status::EarlierDivergence
    }
}

#[derive(Debug, Serialize)]
struct PathReport {
    path_hex: String,
    depth: usize,
    status: Status,
    indexed_longest_prefix: usize,
    sequential_longest_prefix: usize,
    longest_prefix_hex: String,
    indexed_parent_witness: Option<DecisionKey>,
    indexed_child_witness: Option<DecisionKey>,
    sequential_witness: Option<DecisionKey>,
    child_present: bool,
    forced_edges: Vec<usize>,
    replay: Vec<Step>,
}

/// Walk every row independently of the lookup index, retaining no row history.
type ScanWitness = (usize, Option<DecisionKey>);

fn scan_depths(
    blueprint: &Blueprint,
    paths: &[Vec<PathEdge>],
) -> Result<(usize, Vec<ScanWitness>), Box<dyn Error>> {
    let mut scanned = 0_usize;
    let mut witnesses = vec![(0, None); paths.len()];
    blueprint.scan_rows(|row| {
        scanned += 1;
        for (path, (depth, witness)) in paths.iter().zip(&mut witnesses) {
            // Once the deepest possible witness has been found, it cannot improve.
            if *depth == path.len() {
                continue;
            }
            let common = path
                .iter()
                .zip(&row.key.path)
                .take_while(|(a, b)| a == b)
                .count();
            if common > *depth {
                *depth = common;
                *witness = Some(row.key.clone());
            }
        }
    })?;
    if scanned != blueprint.row_count() {
        return Err("independent scan row count mismatch".into());
    }
    Ok((scanned, witnesses))
}

fn reconcile(
    blueprint: &Blueprint,
    rules: &ValidatedRules,
    paths: Vec<Vec<PathEdge>>,
) -> Result<Vec<PathReport>, Box<dyn Error>> {
    let (scanned, sequential) = scan_depths(blueprint, &paths)?;
    if scanned == 0 {
        return Err("empty blueprint cannot admit a trigger".into());
    }
    let mut reports = Vec::with_capacity(paths.len());
    for (path, (sequential_depth, sequential_witness)) in paths.into_iter().zip(sequential) {
        let depth = path.len();
        let mut indexed_depth = 0;
        let mut indexed_parent_witness = None;
        let mut indexed_child_witness = None;
        for end in 0..=depth {
            let witness = blueprint.prefix_witness(&path[..end])?;
            if witness.is_some() != (end <= sequential_depth) {
                return Err("indexed and independent scan disagree".into());
            }
            if let Some(key) = &witness {
                if !key.path.starts_with(&path[..end]) || replay_menu(key, rules)?.is_forced() {
                    return Err("invalid indexed prefix witness".into());
                }
                indexed_depth = end;
            }
            if end + 1 == depth {
                indexed_parent_witness = witness.clone();
            }
            if end == depth {
                indexed_child_witness = witness;
            }
        }
        let replay = replay(&path, rules)?;
        let forced_edges = replay
            .iter()
            .filter(|step| step.forced)
            .map(|step| step.depth)
            .collect();
        reports.push(PathReport {
            path_hex: path_hex(&path),
            depth,
            status: status(depth, indexed_depth),
            indexed_longest_prefix: indexed_depth,
            sequential_longest_prefix: sequential_depth,
            longest_prefix_hex: path_hex(&path[..indexed_depth]),
            child_present: indexed_child_witness.is_some(),
            indexed_parent_witness,
            indexed_child_witness,
            sequential_witness,
            forced_edges,
            replay,
        });
    }
    Ok(reports)
}

fn parse_paths(bytes: &[u8]) -> Result<Vec<Vec<PathEdge>>, Box<dyn Error>> {
    let encoded: Vec<String> = serde_json::from_slice(bytes)?;
    if encoded.len() != 32 || encoded.iter().collect::<BTreeSet<_>>().len() != 32 {
        return Err("selection must contain exactly 32 distinct paths".into());
    }
    encoded
        .iter()
        .map(|value| {
            let path = decode_path(value)?;
            if path.is_empty() {
                return Err("empty selected path".into());
            }
            Ok(path)
        })
        .collect()
}

fn run(args: Args) -> Result<(), Box<dyn Error>> {
    if fs::metadata(&args.selection)?.len() > 64 * 1024
        || fs::metadata(&args.rules)?.len() > 64 * 1024
    {
        return Err("selection or rules exceeds byte limit".into());
    }
    let selection = fs::read(&args.selection)?;
    let rules_text = fs::read_to_string(&args.rules)?;
    let rules = toml::from_str::<RawRules>(&rules_text)?.validate()?;
    let paths = parse_paths(&selection)?;
    let selection_digest = blake3::hash(&serde_json::to_vec(&paths)?)
        .to_hex()
        .to_string();
    let blueprint = Blueprint::open(&args.blueprint, ReaderLimits::default())?;
    if blueprint.metadata().source.identity.rules != *rules.fingerprint().as_bytes() {
        return Err("blueprint and replay rules mismatch".into());
    }
    let paths = reconcile(&blueprint, &rules, paths)?;
    let passing = paths
        .iter()
        .filter(|entry| entry.status == Status::RepresentedParentAbsentChild)
        .count();
    let already_present = paths
        .iter()
        .filter(|entry| entry.status == Status::ChildAlreadyRepresented)
        .count();
    println!(
        "{}",
        serde_json::to_string(&serde_json::json!({
            "schema": "targeted-branch-source-trigger-v1",
            "selection_blake3": blake3::hash(&selection).to_hex().to_string(),
        "selection_digest": selection_digest,
            "blueprint_digest": blueprint.digest(),
            "metadata": blueprint.metadata(),
            "scanned_rows": blueprint.row_count(),
            "index_bytes": blueprint.index_bytes(),
            "passing": passing,
            "already_present": already_present,
            "earlier_divergence": paths.len() - passing - already_present,
            "admitted": passing == paths.len(),
            "paths": paths,
        }))?
    );
    Ok(())
}

fn main() -> Result<(), Box<dyn Error>> {
    run(Args::parse())
}

#[cfg(test)]
mod tests {
    use super::*;
    use rinnegan_store::policy::reference_rules;

    #[test]
    fn trigger_binding() {
        assert_eq!(status(3, 2), Status::RepresentedParentAbsentChild);
        assert_eq!(status(3, 3), Status::ChildAlreadyRepresented);
        assert_eq!(status(3, 1), Status::EarlierDivergence);
        assert!(parse_paths(br#"["0000", "0000"]"#).is_err());
        let rules = reference_rules().unwrap();
        assert!(replay(&[PathEdge::Street(Street::Flop)], &rules).is_err());
        assert_eq!(
            replay(&[PathEdge::ActionOrdinal(0)], &rules).unwrap()[0].actor,
            Some(Seat::Utg)
        );
    }
}
