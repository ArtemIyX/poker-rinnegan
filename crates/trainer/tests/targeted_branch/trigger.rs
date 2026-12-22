use rinnegan_game::Street;
use rinnegan_trainer::{PathEdge, adapter::reference_rules, targeted::TargetTrie};

#[test]
fn trigger_binding() {
    let rules = reference_rules().unwrap();
    let paths = vec![
        vec![PathEdge::ActionOrdinal(0)],
        vec![PathEdge::ActionOrdinal(1)],
    ];
    let trie = TargetTrie::new(paths.clone()).unwrap();
    trie.validate_rules(&rules).unwrap();
    let expected = blake3::hash(br#"[[{"ActionOrdinal":0}],[{"ActionOrdinal":1}]]"#)
        .to_hex()
        .to_string();
    assert_eq!(trie.digest().unwrap(), expected);

    let reversed = TargetTrie::new(paths.into_iter().rev().collect()).unwrap();
    assert_ne!(trie.digest().unwrap(), reversed.digest().unwrap());
    assert!(
        TargetTrie::new(vec![
            vec![PathEdge::ActionOrdinal(0)],
            vec![PathEdge::ActionOrdinal(0)],
        ])
        .is_err()
    );
    let impossible = TargetTrie::new(vec![vec![
        PathEdge::Street(Street::Flop),
        PathEdge::ActionOrdinal(0),
    ]])
    .unwrap();
    assert!(impossible.validate_rules(&rules).is_err());
}
