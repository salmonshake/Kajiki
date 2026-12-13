//! Converts romaji or kana with a compiled dictionary.
//!
//! cargo run --release -p ime-core --example convert -- data/mozc/remozc.dic kyouhaiitenkidesu

use std::time::Instant;

use ime_core::{Engine, EngineConfig};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut args = std::env::args().skip(1);
    let dict = args
        .next()
        .ok_or("usage: convert <dictionary> <romaji-or-kana>...")?;
    let engine = Engine::open(dict.as_ref(), EngineConfig::default())?;
    for input in args {
        let start = Instant::now();
        let conv = if input.is_ascii() {
            engine.convert_romaji(&input)
        } else {
            engine.convert(&input)
        };
        let elapsed = start.elapsed();
        println!("{} ({elapsed:.2?})", conv.reading);
        for (i, c) in conv.candidates.iter().take(10).enumerate() {
            println!("  {i:>2}. {}  [{:?} {}]", c.surface, c.source, c.cost);
        }
        for s in &conv.segments {
            let top: Vec<&str> = s
                .candidates
                .iter()
                .take(8)
                .map(|c| c.surface.as_str())
                .collect();
            println!("  [{}] {}", s.reading, top.join(" / "));
        }
    }
    Ok(())
}
