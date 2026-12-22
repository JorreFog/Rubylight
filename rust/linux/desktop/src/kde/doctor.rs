//! KWin's displays through `kscreen-doctor`, which makes the changes of one command line in one
//! transaction and speaks whichever version of KWin's protocol is running.
use crate::heads::{Change, Head, Mode};
use anyhow::{Context, Result, ensure};
use serde_json::Value;
use std::{process::Command, sync::OnceLock};

pub(crate) fn available() -> bool {
    static FOUND: OnceLock<bool> = OnceLock::new();
    *FOUND.get_or_init(|| {
        std::env::var_os("PATH")
            .is_some_and(|path| std::env::split_paths(&path).any(|d| d.join(TOOL).is_file()))
    })
}
const TOOL: &str = "kscreen-doctor";

pub(crate) fn heads() -> Result<Vec<Head>> {
    let answer = Command::new(TOOL).arg("-j").output()?;
    ensure!(
        answer.status.success(),
        "{TOOL} could not list the displays"
    );
    parse(&answer.stdout)
}
fn parse(text: &[u8]) -> Result<Vec<Head>> {
    let config: Value = serde_json::from_slice(text).context("reading kscreen-doctor's answer")?;
    let outputs = config["outputs"].as_array().context("no displays listed")?;
    let mode = |mode: &Value| Mode {
        width: mode["size"]["width"].as_u64().unwrap_or(0) as u32,
        height: mode["size"]["height"].as_u64().unwrap_or(0) as u32,
        refresh_mhz: (mode["refreshRate"].as_f64().unwrap_or(0.) * 1000.).round() as u32,
    };
    let coordinate = |value: &Value| value.as_f64().unwrap_or(0.) as i32;
    let lowest = outputs
        .iter()
        .filter(|output| output["enabled"] == true)
        .filter_map(|output| output["priority"].as_u64().filter(|p| *p > 0))
        .min();
    Ok(outputs
        .iter()
        .filter(|output| output["connected"] != false)
        .map(|output| {
            let modes = output["modes"].as_array().map_or(&[][..], Vec::as_slice);
            let current = output["currentModeId"].as_str().unwrap_or("");
            let preferred = output["preferredModes"][0].as_str().unwrap_or("");
            let by_id = |id: &str| modes.iter().find(|m| m["id"] == id).map(mode);
            let text = |key: &str| output[key].as_str().unwrap_or("").to_owned();
            Head {
                name: text("name"),
                description: [text("vendor"), text("model")].join(" ").trim().to_owned(),
                make: text("vendor"),
                model: text("model"),
                serial: text("serialNumber"),
                enabled: output["enabled"] == true,
                modes: modes.iter().map(mode).collect(),
                preferred: by_id(preferred),
                mode: by_id(current),
                position: (
                    coordinate(&output["pos"]["x"]),
                    coordinate(&output["pos"]["y"]),
                ),
                scale: output["scale"].as_f64().unwrap_or(1.),
                transform: match output["rotation"].as_u64() {
                    Some(2) => 1,
                    Some(4) => 2,
                    Some(8) => 3,
                    _ => 0,
                },
                primary: output["enabled"] == true && output["priority"].as_u64() == lowest,
                hdr: output["hdr"].as_bool(),
            }
        })
        .collect())
}
fn arguments(changes: &[Change]) -> Vec<String> {
    let mut words = vec![];
    for change in changes {
        let mut say = |what: String| words.push(format!("output.{}.{what}", change.name));
        match change.enabled {
            Some(false) => {
                say("disable".into());
                continue;
            }
            Some(true) => say("enable".into()),
            None => {}
        }
        if let Some(mode) = change.mode {
            // KWin names a mode by its rounded rate.
            let hertz = (mode.refresh_mhz + 500) / 1000;
            say(format!("mode.{}x{}@{hertz}", mode.width, mode.height));
        }
        if let Some((x, y)) = change.position {
            say(format!("position.{x},{y}"));
        }
        if let Some(scale) = change.scale {
            say(format!("scale.{scale}"));
        }
        if let Some(turn) = change.transform {
            let turn = ["none", "left", "inverted", "right"][turn as usize & 3];
            say(format!("rotation.{turn}"));
        }
        if let Some(hdr) = change.hdr {
            let state = if hdr { "enable" } else { "disable" };
            say(format!("hdr.{state}"));
            say(format!("wcg.{state}"));
        }
        if change.primary == Some(true) {
            say("priority.1".into());
        }
    }
    words
}
pub(crate) fn apply(changes: &[Change]) -> Result<()> {
    let answer = Command::new(TOOL).args(arguments(changes)).output()?;
    ensure!(
        answer.status.success(),
        "KWin refused the display layout: {}",
        String::from_utf8_lossy(&answer.stderr).trim()
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_configuration_is_read_and_changed_in_one_command() {
        let heads = parse(
            br#"{"outputs":[{"name":"DP-1","connected":true,"enabled":true,"currentModeId":"2",
            "modes":[{"id":"1","refreshRate":59.94,"size":{"width":1920,"height":1080}},
            {"id":"2","refreshRate":143.856,"size":{"width":2560,"height":1440}}],
            "pos":{"x":0,"y":0},"priority":1,"rotation":1,"scale":1.25,"hdr":false},
            {"name":"Virtual-1","connected":true,"enabled":false,"modes":[],"priority":0}]}"#,
        )
        .unwrap();
        assert_eq!(heads.len(), 2);
        assert!(heads[0].primary && !heads[1].primary);
        assert_eq!(heads[0].mode.unwrap().refresh_mhz, 143_856);
        assert_eq!(heads[0].logical(), (2048, 1152));
        let words = arguments(&[
            Change {
                enabled: Some(true),
                mode: heads[0].mode,
                position: Some((0, 0)),
                primary: Some(true),
                ..Change::of("Virtual-1")
            },
            Change {
                enabled: Some(false),
                ..Change::of("DP-1")
            },
        ]);
        assert_eq!(
            words,
            [
                "output.Virtual-1.enable",
                "output.Virtual-1.mode.2560x1440@144",
                "output.Virtual-1.position.0,0",
                "output.Virtual-1.priority.1",
                "output.DP-1.disable"
            ]
        );
    }
}
