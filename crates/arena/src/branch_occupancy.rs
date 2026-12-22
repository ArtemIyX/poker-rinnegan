//! Exact public-path occupancy diagnostics over immutable policies.
use std::{fmt::Write as _, mem::size_of};

use rinnegan_abstraction::{MenuId, artifact::VerifiedArtifact};
use rinnegan_game::{
    Action, PublicEvent, PublicState, Street, ValidatedRules, apply, reveal_public,
};
use rinnegan_store::policy::{DecisionKey, PathEdge, replay_menu, street_index};
use serde::{Deserialize, Serialize};

use crate::{
    Blueprint, BlueprintError, LookupError, VisibleQuery,
    coverage_progression::{self as progression, Classification, CorpusStratum, SupplementalHand},
    probes::{Category, PotCategory},
};

pub const VERSION: &str = "public-branch-occupancy-v1";
pub const NAMESPACE: &str = crate::codec::NAMESPACE;
pub const AUDIT_NODE_BYTES: usize = 16 * 1024 * 1024;

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Batch {
    Discovery,
    Holdout1,
    Holdout2,
}

impl Batch {
    pub fn configuration(self) -> (&'static str, u64, u64) {
        match self {
            Self::Discovery => (
                progression::VERSION,
                progression::MASTER_SEED,
                progression::HANDS_PER_STRATUM,
            ),
            Self::Holdout1 => (VERSION, 25001, 256),
            Self::Holdout2 => (VERSION, 25002, 256),
        }
    }

    pub fn hand(
        self,
        rules: &ValidatedRules,
        stratum: CorpusStratum,
        hand: u64,
    ) -> Result<SupplementalHand, LookupError> {
        let (domain, seed, hands) = self.configuration();
        progression::supplemental_hand_for(rules, stratum, hand, domain, seed, hands)
    }
}

/// Lexicographic canonical path bytes, with no board, bucket, or digest identity.
pub fn path_hex(path: &[PathEdge]) -> String {
    let mut result = String::with_capacity(path.len() * 4);
    for edge in path {
        let (tag, value) = edge.encoded();
        write!(result, "{tag:02x}{value:02x}").expect("write to string");
    }
    result
}

pub fn decode_path(value: &str) -> Result<Vec<PathEdge>, LookupError> {
    if !value.len().is_multiple_of(4) || value.len() > 244 * 4 || !value.is_ascii() {
        return Err(LookupError::Invalid("invalid canonical path length"));
    }
    let mut path = Vec::with_capacity(value.len() / 4);
    for i in (0..value.len()).step_by(4) {
        let tag = u8::from_str_radix(&value[i..i + 2], 16)
            .map_err(|_| LookupError::Invalid("invalid canonical path bytes"))?;
        let amount = u8::from_str_radix(&value[i + 2..i + 4], 16)
            .map_err(|_| LookupError::Invalid("invalid canonical path bytes"))?;
        path.push(match (tag, amount) {
            (0, n @ 0..=4) => PathEdge::ActionOrdinal(n),
            (1, 1) => PathEdge::Street(Street::Flop),
            (1, 2) => PathEdge::Street(Street::Turn),
            (1, 3) => PathEdge::Street(Street::River),
            _ => return Err(LookupError::Invalid("invalid canonical edge")),
        });
    }
    if path_hex(&path) != value {
        return Err(LookupError::Invalid("noncanonical path hex"));
    }
    Ok(path)
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Branch {
    pub namespace: String,
    pub path_hex: String,
    /// Length of the child path, including the absent edge.
    pub depth: usize,
    pub street: usize,
    pub actor: Option<usize>,
    pub action: Option<Action>,
    pub event: PublicEvent,
    pub history: Vec<PublicEvent>,
    pub forced: bool,
    pub parent_witness: Option<DecisionKey>,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct QueryReceipt {
    pub classification: Classification,
    pub key: Option<DecisionKey>,
    pub actions: Vec<Action>,
    pub branch: Option<Branch>,
    pub path_hex: Option<String>,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HandReceipt {
    pub hand: u64,
    pub stratum: CorpusStratum,
    pub achieved: PotCategory,
    pub all_in: bool,
    pub early_termination: bool,
    pub queries: Vec<QueryReceipt>,
}

fn event_at(
    rules: &ValidatedRules,
    query: &VisibleQuery,
    missing: usize,
) -> Result<(PublicEvent, bool), LookupError> {
    let mut state = PublicState::new(rules)?;
    for (index, event) in query.history.iter().enumerate() {
        if index == missing {
            let forced = if let PublicEvent::Action(action) = event {
                MenuId::SmallV1.generate(&state, action.actor)?.is_forced()
            } else {
                false
            };
            return Ok((event.clone(), forced));
        }
        state = match event {
            PublicEvent::Action(action) => apply(&state, action.actor, action.action)?,
            PublicEvent::Reveal { street, board, .. } => reveal_public(&state, *street, board)?,
            PublicEvent::Settlement { .. } => return Err(LookupError::Invalid("settled path")),
        };
    }
    Err(LookupError::Invalid("missing edge outside event history"))
}

pub fn diagnose(
    blueprint: &Blueprint,
    rules: &ValidatedRules,
    model: &VerifiedArtifact,
    query: &VisibleQuery,
    index: usize,
    stratum: CorpusStratum,
    achieved: PotCategory,
) -> Result<QueryReceipt, LookupError> {
    let (classification, key) = progression::diagnose(
        blueprint,
        rules,
        model,
        query,
        index,
        Some(stratum),
        Some(achieved),
    )?;
    let (actions, canonical_path) = if let Some(key) = &key {
        let actions = replay_menu(key, rules)
            .map_err(BlueprintError::Source)?
            .actions()
            .to_vec();
        let canonical_path = path_hex(&key.path);
        if decode_path(&canonical_path)? != key.path {
            return Err(LookupError::Invalid("exact path round trip"));
        }
        let semantic = serde_json::to_vec(&(key, &actions))
            .map_err(|_| LookupError::Invalid("semantic serialization"))?;
        if classification.semantic_key.as_deref() != Some(blake3::hash(&semantic).to_hex().as_str())
        {
            return Err(LookupError::Invalid("independent action layout mismatch"));
        }
        (actions, Some(canonical_path))
    } else {
        match classification.category {
            Category::Forced => {
                let (state, path, _) = query.replay(rules, blueprint.limits().max_path)?;
                let menu = MenuId::SmallV1.generate(&state, query.actor)?;
                if !menu.is_forced() {
                    return Err(LookupError::Invalid("forced menu mismatch"));
                }
                (menu.actions().to_vec(), Some(path_hex(&path)))
            }
            _ => (Vec::new(), None),
        }
    };
    let branch = if let Some(i) = classification.first_missing_edge {
        let key = key
            .as_ref()
            .ok_or(LookupError::Invalid("missing edge without key"))?;
        let child = key
            .path
            .get(..=i)
            .ok_or(LookupError::Invalid("missing edge outside path"))?;
        let parent_witness = if i == 0 {
            None
        } else {
            let witness = blueprint
                .prefix_witness(&key.path[..i])?
                .ok_or(LookupError::Invalid("missing branch parent is absent"))?;
            if !witness.path.starts_with(&key.path[..i]) {
                return Err(LookupError::Invalid("parent witness prefix mismatch"));
            }
            Some(witness)
        };
        if blueprint.contains_prefix(child)? {
            return Err(LookupError::Invalid("claimed absent child is present"));
        }
        let (event, forced) = event_at(rules, query, i)?;
        let (street, actor, action) = match &event {
            PublicEvent::Action(event) => (
                street_index(event.street),
                Some(event.actor.index()),
                Some(event.action),
            ),
            PublicEvent::Reveal { street, .. } => (street_index(*street), None, None),
            PublicEvent::Settlement { .. } => return Err(LookupError::Invalid("settled edge")),
        };
        Some(Branch {
            namespace: NAMESPACE.to_owned(),
            path_hex: path_hex(child),
            depth: child.len(),
            street,
            actor,
            action,
            event,
            history: query.history[..=i].to_vec(),
            forced,
            parent_witness,
        })
    } else {
        None
    };
    Ok(QueryReceipt {
        classification,
        key,
        actions,
        branch,
        path_hex: canonical_path,
    })
}

fn edge_index(edge: PathEdge) -> usize {
    match edge {
        PathEdge::ActionOrdinal(value) => usize::from(value),
        PathEdge::Street(street) => 4 + street_index(street),
    }
}

#[derive(Default)]
struct TrieNode {
    children: [Option<usize>; 8],
    witness_row: Option<usize>,
    samples: Vec<usize>,
}

#[derive(Debug, Serialize)]
pub struct AuditWitness {
    pub query_index: usize,
    pub path_hex: String,
    pub matched_depth: usize,
    pub sibling_buckets: Vec<(u16, bool)>,
    pub parent_witness: Option<DecisionKey>,
    pub absent_child: Option<String>,
}

#[derive(Debug, Serialize)]
pub struct AuditReport {
    pub scanned_rows: usize,
    pub sample_count: usize,
    pub trie_allocated_bytes: usize,
    pub witnesses: Vec<AuditWitness>,
}

/// Sequential row decoding indexes only the requested sample paths, never the blueprint tree.
/// A longest prefix witness may be a descendant; a public decision at that prefix is unnecessary.
pub fn audit(blueprint: &Blueprint, samples: &[QueryReceipt]) -> Result<AuditReport, LookupError> {
    let max_nodes = AUDIT_NODE_BYTES / size_of::<TrieNode>();
    let mut nodes = vec![TrieNode::default()];
    let mut sample_paths = Vec::with_capacity(samples.len());
    let mut siblings = vec![Vec::<(u16, bool)>::new(); samples.len()];
    for (index, sample) in samples.iter().enumerate() {
        let key = sample
            .key
            .as_ref()
            .ok_or(LookupError::Invalid("audit requires decision key"))?;
        let mut node = 0;
        let mut path = vec![node];
        for &edge in &key.path {
            let edge = edge_index(edge);
            let next = match nodes[node].children[edge] {
                Some(child) => child,
                None => {
                    if nodes.len() == max_nodes {
                        return Err(LookupError::Capacity);
                    }
                    if nodes.len() == nodes.capacity() {
                        let needed = (nodes.capacity().max(1)).min(max_nodes - nodes.len());
                        nodes
                            .try_reserve_exact(needed)
                            .map_err(|_| LookupError::Capacity)?;
                        if nodes.capacity() > max_nodes {
                            return Err(LookupError::Capacity);
                        }
                    }
                    let child = nodes.len();
                    nodes.push(TrieNode::default());
                    nodes[node].children[edge] = Some(child);
                    child
                }
            };
            node = next;
            path.push(node);
        }
        nodes[node].samples.push(index);
        sample_paths.push(path);
    }

    let mut scanned_rows = 0;
    blueprint.scan_rows(|row| {
        let mut node = 0;
        let mut full_match = true;
        nodes[node].witness_row.get_or_insert(scanned_rows);
        for &edge in &row.key.path {
            let Some(child) = nodes[node].children[edge_index(edge)] else {
                full_match = false;
                break;
            };
            node = child;
            nodes[node].witness_row.get_or_insert(scanned_rows);
        }
        if full_match {
            for &sample_index in &nodes[node].samples {
                let key = samples[sample_index]
                    .key
                    .as_ref()
                    .expect("checked sample key");
                if key.street == row.key.street && key.actor == row.key.actor {
                    siblings[sample_index].push((row.key.bucket, row.undefined_average));
                }
            }
        }
        scanned_rows += 1;
    })?;

    let mut witnesses = Vec::with_capacity(samples.len());
    for (index, sample) in samples.iter().enumerate() {
        let key = sample.key.as_ref().expect("checked sample key");
        let classification = &sample.classification;
        let depth = sample_paths[index]
            .iter()
            .skip(1)
            .take_while(|&&node| nodes[node].witness_row.is_some())
            .count();
        let missing = (depth < key.path.len()).then_some(depth);
        if classification.sibling_buckets != siblings[index]
            || classification.first_missing_edge != missing
            || classification.missing_decision != (missing.is_none() && siblings[index].is_empty())
        {
            return Err(LookupError::Invalid(
                "occupancy index and independent scan disagree",
            ));
        }
        let (parent_witness, absent_child) = if let Some(i) = missing {
            let branch = sample
                .branch
                .as_ref()
                .ok_or(LookupError::Invalid("audit branch missing"))?;
            if branch.namespace != NAMESPACE
                || decode_path(&branch.path_hex)? != key.path[..=i]
                || branch.depth != i + 1
                || branch.history.len() != branch.depth
                || branch.history.last() != Some(&branch.event)
                || (i == 0 && branch.parent_witness.is_some())
                || (i > 0
                    && !branch
                        .parent_witness
                        .as_ref()
                        .is_some_and(|parent| parent.path.starts_with(&key.path[..i])))
            {
                return Err(LookupError::Invalid("audit branch identity mismatch"));
            }
            let witness = if i == 0 {
                None
            } else {
                let row_index = nodes[sample_paths[index][i]]
                    .witness_row
                    .ok_or(LookupError::Invalid("sequential parent witness absent"))?;
                let row = blueprint.row_at_strict(row_index)?;
                if !row.key.path.starts_with(&key.path[..i]) {
                    return Err(LookupError::Invalid("sequential parent witness mismatch"));
                }
                Some(row.key)
            };
            (witness, Some(branch.path_hex.clone()))
        } else {
            if sample.branch.is_some() {
                return Err(LookupError::Invalid("unexpected audit branch"));
            }
            (None, None)
        };
        witnesses.push(AuditWitness {
            query_index: classification.index,
            path_hex: path_hex(&key.path),
            matched_depth: depth,
            sibling_buckets: std::mem::take(&mut siblings[index]),
            parent_witness,
            absent_child,
        });
    }
    Ok(AuditReport {
        scanned_rows,
        sample_count: samples.len(),
        trie_allocated_bytes: nodes.capacity() * size_of::<TrieNode>(),
        witnesses,
    })
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DecisionEvidence {
    pub fallback_share: [Option<f64>; 2],
    pub advantage_pp: [Option<f64>; 2],
    pub pooled_lower_pp: Option<f64>,
    pub nonpassive_positive: [bool; 2],
    pub checks_pass: bool,
    pub cost_and_rollback_pass: bool,
}

#[derive(Debug, Eq, PartialEq, Serialize)]
pub struct DecisionOutcome {
    pub recommend: bool,
    pub reason: &'static str,
}

pub fn recommendation(evidence: &DecisionEvidence) -> DecisionOutcome {
    let measured = evidence
        .fallback_share
        .iter()
        .all(|value| value.is_some_and(|v| v.is_finite() && (0.0..=1.0).contains(&v)))
        && evidence
            .advantage_pp
            .iter()
            .all(|value| value.is_some_and(|v| v.is_finite() && (-100.0..=100.0).contains(&v)))
        && evidence
            .pooled_lower_pp
            .is_some_and(|v| v.is_finite() && (-100.0..=100.0).contains(&v));

    let reason = if !measured {
        "missing measured trigger; measure both held-out batches and pooled confidence interval"
    } else if !evidence.checks_pass || !evidence.cost_and_rollback_pass {
        "incomplete checks or cost and rollback evidence; qualify all required safeguards"
    } else if !evidence
        .fallback_share
        .iter()
        .all(|value| value.is_some_and(|v| v >= 0.1))
    {
        "exposure below threshold; obtain repeatable held-out deep-street fallback share"
    } else if !evidence
        .advantage_pp
        .iter()
        .all(|value| value.is_some_and(|v| v > 0.0))
        || !evidence.pooled_lower_pp.is_some_and(|v| v > 2.0)
    {
        "ranking advantage insufficient; obtain positive held-out batches and lower bound above 2 pp"
    } else if !evidence.nonpassive_positive.into_iter().all(|v| v) {
        "nonpassive advantage insufficient; establish positive advantage in nonpassive strata in each batch"
    } else {
        return DecisionOutcome {
            recommend: true,
            reason: "all measured triggers and safeguards pass; recommend one bounded pilot",
        };
    };
    DecisionOutcome {
        recommend: false,
        reason,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn occupancy_decision_thresholds() {
        let evidence = DecisionEvidence::default();
        assert!(!recommendation(&evidence).recommend);
        let mut evidence = DecisionEvidence {
            fallback_share: [Some(0.1); 2],
            advantage_pp: [Some(4.0); 2],
            pooled_lower_pp: Some(2.01),
            nonpassive_positive: [true; 2],
            checks_pass: true,
            cost_and_rollback_pass: true,
        };
        assert!(recommendation(&evidence).recommend);
        evidence.pooled_lower_pp = Some(2.0);
        assert!(!recommendation(&evidence).recommend);
        evidence.pooled_lower_pp = Some(3.0);
        evidence.fallback_share[1] = Some(0.0999);
        assert!(!recommendation(&evidence).recommend);
        evidence.fallback_share[1] = Some(0.1);
        evidence.nonpassive_positive[1] = false;
        assert!(!recommendation(&evidence).recommend);
        evidence.nonpassive_positive[1] = true;
        evidence.advantage_pp[1] = Some(0.0);
        assert!(!recommendation(&evidence).recommend);
        evidence.advantage_pp[1] = Some(4.0);
        evidence.cost_and_rollback_pass = false;
        assert!(!recommendation(&evidence).recommend);
        evidence.cost_and_rollback_pass = true;
        evidence.checks_pass = false;
        assert!(!recommendation(&evidence).recommend);
    }
}
