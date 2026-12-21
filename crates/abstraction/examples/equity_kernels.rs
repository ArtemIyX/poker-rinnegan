//! Reproducible captured corpus feature workload used by all kernel variants.
use rinnegan_abstraction::{corpus::build_corpus, features};
use rinnegan_game::Street;
use std::time::Instant;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let seed: u64 = std::env::args()
        .nth(1)
        .ok_or("model seed argument required")?
        .parse()?;
    let selected = features::selected_equity_kernel()?;
    let mut records = Vec::new();
    let mut input_digest = blake3::Hasher::new();
    let mut output_digest = blake3::Hasher::new();
    for street in [Street::Flop, Street::Turn, Street::River] {
        let corpus = build_corpus(street, seed, 32, 16)?;
        let samples: Vec<_> = corpus.training.iter().chain(&corpus.held_out).collect();
        let capture: Vec<_> = samples
            .iter()
            .map(|sample| sample.key.as_bytes().to_vec())
            .collect();
        for input in &capture {
            input_digest.update(input);
        }
        let started = Instant::now();
        for sample in samples {
            for value in features::feature(sample.key, seed)? {
                output_digest.update(&value.to_bits().to_le_bytes());
            }
        }
        let elapsed = started.elapsed().as_nanos() as u64;
        records.push(serde_json::json!({"street": format!("{street:?}"),
            "keys": capture, "count": capture.len(), "elapsed_nanos": elapsed}));
    }
    println!(
        "{}",
        serde_json::json!({"seed": seed, "kernel": format!("{selected:?}"),
        "inputs_blake3": input_digest.finalize().to_hex().to_string(),
        "outputs_blake3": output_digest.finalize().to_hex().to_string(), "records": records})
    );
    Ok(())
}
