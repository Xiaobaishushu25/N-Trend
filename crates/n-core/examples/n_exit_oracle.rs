//! Offline JSON-lines adapter for the bridge parity suite. No broker or database.
use n_core::trader::{policy, PositionTier};
use serde::Deserialize;
use serde_json::json;
use std::io::{self, BufRead, Write};

#[derive(Deserialize)]
struct Case {
    large: bool,
    fill: f64,
    risk: f64,
    sign: f64,
    price: f64,
    target: f64,
    stop: f64,
    max_mfe: f64,
    first_closed: bool,
}

fn main() -> anyhow::Result<()> {
    let mut out = io::stdout().lock();
    for line in io::stdin().lock().lines() {
        let c: Case = serde_json::from_str(&line?)?;
        let update = policy::on_price(
            if c.large {
                PositionTier::Large
            } else {
                PositionTier::Small
            },
            c.fill,
            c.risk,
            c.sign,
            c.price,
            c.target,
            c.stop,
            c.max_mfe,
            c.first_closed,
        );
        let result = json!({
            "stop": update.stop,
            "reason": update.intent.map(|i| i.reason),
            "all": update.intent.map(|i| i.all),
        });
        writeln!(out, "{result}")?;
    }
    Ok(())
}
