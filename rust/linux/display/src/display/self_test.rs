//! Display self-test: `butterpollo --display-self-test REPORT`. The desktop changes for about a
//! second and is then restored.
use super::{Snapshot, VirtualDisplay, monitors, node_of};
use anyhow::Result;
use serde_json::{Value, json};
use std::time::Instant;

/// A virtual display comes on beside the others, changes nothing of them, and goes.
fn switch_on() -> Result<Value> {
    let places = |skip: &str| -> Result<Vec<Value>> {
        let nodes = monitors()?;
        let others = nodes.iter().filter(|m| m.display_name != skip);
        Ok(others
            .map(|m| serde_json::to_value(node_of(m)))
            .collect::<Result<_, _>>()?)
    };
    let before = places("")?;
    let started = Instant::now();
    let display = VirtualDisplay::create("butterpollo-self-test-a", 1280, 720, 60)?;
    let on_ms = started.elapsed().as_secs_f64() * 1000.;
    let on = display.active()?;
    let unchanged = places(&display.name)? == before;
    let name = display.name.clone();
    let started = Instant::now();
    drop(display);
    let gone = rubylight_linux_desktop::wait_outputs(std::time::Duration::from_secs(2), |all| {
        !all.iter().any(|output| output.name == name)
    })?
    .is_some();
    Ok(json!({
        "passed": on && unchanged && gone,
        "switched_on": on,
        "other_displays_unchanged": unchanged,
        "removed": gone,
        "on_ms": on_ms,
        "off_ms": started.elapsed().as_secs_f64() * 1000.,
    }))
}
pub fn run(report: &std::path::Path) -> Result<bool> {
    let original = Snapshot::capture()?;
    let check =
        switch_on().unwrap_or_else(|error| json!({"passed": false, "error": format!("{error:#}")}));
    let restored = original.restore();
    let passed = check["passed"] == true && restored.is_ok();
    let report_value = json!({
        "passed": passed,
        "checks": {"switch_on": check},
        "restored": restored.is_ok(),
    });
    std::fs::write(report, serde_json::to_vec_pretty(&report_value)?)?;
    Ok(passed)
}
