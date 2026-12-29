//! Offline parity probe. Use the same scanner as the server and restore every 73 closes.
#[path = "../crates/n-core/src/analyze/zone/scanner.rs"]
mod scanner;
fn main() {
    let rows: Vec<scanner::Row> = serde_json::from_reader(std::io::stdin()).unwrap();
    let mut scanner = scanner::Scanner::default();
    let mut frames = vec![];
    for i in 115..=rows.len() {
        let f = scanner.step(&rows[..i]);
        if i >= 460 {
            frames.push(f)
        }
        if i % 73 == 0 {
            scanner = serde_json::from_slice(&serde_json::to_vec(&scanner).unwrap()).unwrap()
        }
    }
    serde_json::to_writer(std::io::stdout(), &frames).unwrap();
}
