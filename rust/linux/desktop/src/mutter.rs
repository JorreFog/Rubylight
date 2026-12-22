//! GNOME's displays through Mutter's `DisplayConfig` interface.
use crate::heads::{Change, Head, Mode};
use anyhow::{Context, Result, bail};
use std::{collections::HashMap, sync::Mutex};
use zbus::{
    blocking::{Connection, Proxy},
    zvariant::{OwnedValue, Value},
};

type Properties = HashMap<String, OwnedValue>;
type Spec = (String, String, String, String);
type MonitorMode = (String, i32, i32, f64, f64, Vec<f64>, Properties);
type Monitor = (Spec, Vec<MonitorMode>, Properties);
type Logical = (i32, i32, f64, u32, bool, Vec<Spec>, Properties);
type State = (u32, Vec<Monitor>, Vec<Logical>, Properties);

fn proxy() -> Result<Proxy<'static>> {
    static CONNECTION: Mutex<Option<Connection>> = Mutex::new(None);
    let mut slot = CONNECTION
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let connection = match slot.as_ref() {
        Some(connection) => connection.clone(),
        None => slot.insert(Connection::session()?).clone(),
    };
    Ok(Proxy::new(
        &connection,
        "org.gnome.Mutter.DisplayConfig",
        "/org/gnome/Mutter/DisplayConfig",
        "org.gnome.Mutter.DisplayConfig",
    )?)
}
fn state() -> Result<State> {
    proxy()?
        .call("GetCurrentState", &())
        .context("asking GNOME for its displays")
}
fn flag(properties: &Properties, name: &str) -> bool {
    properties
        .get(name)
        .is_some_and(|value| matches!(&**value, Value::Bool(true)))
}
fn number(properties: &Properties, name: &str) -> Option<u32> {
    properties
        .get(name)
        .and_then(|value| u32::try_from(&**value).ok())
}
fn mode(mode: &MonitorMode) -> Mode {
    Mode {
        width: mode.1.max(0) as u32,
        height: mode.2.max(0) as u32,
        refresh_mhz: (mode.3 * 1000.).round() as u32,
    }
}
pub(crate) fn heads() -> Result<Vec<Head>> {
    Ok(read(&state()?))
}
fn read(state: &State) -> Vec<Head> {
    state
        .1
        .iter()
        .map(|(spec, modes, properties)| {
            let logical = state
                .2
                .iter()
                .find(|logical| logical.5.iter().any(|s| s.0 == spec.0));
            let name = properties
                .get("display-name")
                .and_then(|value| <&str>::try_from(&**value).ok());
            // Colour mode 1 is BT.2100; the list says whether the display takes it.
            let hdr = number(properties, "color-mode").map(|mode| mode == 1);
            Head {
                name: spec.0.clone(),
                description: name.unwrap_or(&spec.2).to_owned(),
                make: spec.1.clone(),
                model: spec.2.clone(),
                serial: spec.3.clone(),
                enabled: logical.is_some(),
                modes: modes.iter().map(mode).collect(),
                preferred: modes.iter().find(|m| flag(&m.6, "is-preferred")).map(mode),
                mode: modes.iter().find(|m| flag(&m.6, "is-current")).map(mode),
                position: logical.map_or((0, 0), |l| (l.0, l.1)),
                scale: logical.map_or(1., |l| l.2),
                transform: logical.map_or(0, |l| l.3),
                primary: logical.is_some_and(|l| l.4),
                hdr,
            }
        })
        .collect()
}
type NewMonitor<'a> = (String, String, HashMap<&'a str, Value<'a>>);
type NewLogical<'a> = (i32, i32, f64, u32, bool, Vec<NewMonitor<'a>>);

/// Mutter takes whole layouts: every display that stays on, changed or not.
fn layout(state: &State, changes: &[Change]) -> Result<Vec<NewLogical<'static>>> {
    let new_primary = changes
        .iter()
        .find(|change| change.primary == Some(true))
        .map(|change| change.name.as_str());
    let mut result = vec![];
    for (head, (_, modes, _)) in read(state).iter().zip(&state.1) {
        let none = Change::default();
        let change = changes
            .iter()
            .find(|c| c.name == head.name)
            .unwrap_or(&none);
        if !change.enabled.unwrap_or(head.enabled) {
            continue;
        }
        let wanted = change.mode.or(head.mode).or(head.preferred);
        let wanted = wanted.context("a display to switch on has no mode")?;
        let id = modes
            .iter()
            .filter(|m| (m.1, m.2) == (wanted.width as i32, wanted.height as i32))
            .min_by_key(|m| mode(m).refresh_mhz.abs_diff(wanted.refresh_mhz))
            .map(|m| m.0.clone());
        let Some(id) = id else {
            bail!(
                "{} offers no {}x{} mode",
                head.name,
                wanted.width,
                wanted.height
            );
        };
        let mut properties = HashMap::new();
        if let Some(hdr) = change.hdr.filter(|_| head.hdr.is_some()).or(head.hdr) {
            properties.insert("color-mode", Value::U32(hdr.into()));
        }
        let (x, y) = change.position.unwrap_or(head.position);
        result.push((
            x,
            y,
            change.scale.unwrap_or(head.scale),
            change.transform.unwrap_or(head.transform),
            new_primary.map_or(head.primary, |name| name == head.name),
            vec![(head.name.clone(), id, properties)],
        ));
    }
    let Some(first) = result.first() else {
        bail!("a layout needs a display");
    };
    // Mutter wants one primary and the layout to start at the origin.
    let left = result.iter().map(|l| l.0).min().unwrap_or(first.0);
    let top = result.iter().map(|l| l.1).min().unwrap_or(first.1);
    for logical in &mut result {
        logical.0 -= left;
        logical.1 -= top;
    }
    if !result.iter().any(|logical| logical.4) {
        result[0].4 = true;
    }
    Ok(result)
}
pub(crate) fn apply(changes: &[Change]) -> Result<()> {
    let state = state()?;
    let layout = layout(&state, changes)?;
    // Method 1 is temporary: GNOME neither saves the layout nor asks the user to keep it.
    let method = 1u32;
    proxy()?
        .call::<_, _, ()>(
            "ApplyMonitorsConfig",
            &(state.0, method, layout, HashMap::<&str, Value>::new()),
        )
        .context("GNOME refused the display layout")
}
