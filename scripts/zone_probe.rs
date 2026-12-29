//! Offline parity: compile the production modules, with JSON checkpoint restores.
#[path = "../crates/n-core/src/analyze/zone/native.rs"]
mod native;
#[path = "../crates/n-core/src/analyze/zone/scanner.rs"]
mod scanner;
#[path = "../crates/n-core/src/analyze/zone/selection.rs"]
mod selection;
use serde::Deserialize;
use serde_json::json;
#[derive(Deserialize)]
struct Input {
    bars: Vec<scanner::Row>,
    tick: f64,
}
fn main() {
    let Input { bars, tick } = serde_json::from_reader(std::io::stdin()).unwrap();
    let mut scanner = scanner::Scanner::default();
    let mut engine = native::Engine::default();
    let mut frames = Vec::new();
    for n in 115..=bars.len() {
        let pool = scanner.step(&bars[..n]);
        if n >= 460 {
            let mut audit = serde_json::Value::Null;
            let (latest, event) = engine.step(&bars[..n], tick, pool.clone(), Some(&mut audit));
            frames.push(json!([pool, latest, event, audit]));
        }
        if n % 73 == 0 {
            scanner = serde_json::from_slice(&serde_json::to_vec(&scanner).unwrap()).unwrap();
            engine = serde_json::from_slice(&serde_json::to_vec(&engine).unwrap()).unwrap()
        }
    }
    serde_json::to_writer(std::io::stdout(), &frames).unwrap()
}
