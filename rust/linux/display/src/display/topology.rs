//! The desktop's displays as a whole.
use super::Monitor;
use crate::lock_unpoisoned;
use anyhow::{Context, Result, ensure};
use butterpollo_media_policy::{
    framegen::Rate,
    topology::{Kind, Mode as NodeMode, Node, Position},
};
use rubylight_linux_desktop::{self as desktop, Change, Head};
use std::{collections::BTreeMap, sync::Mutex};

/// The displays that are on, or with [`Self::query_all`] every connected one.
#[derive(Clone)]
pub struct Topology {
    heads: Vec<Head>,
}
pub(crate) fn node_of(monitor: &Monitor) -> Node {
    let head = &monitor.head;
    let (width, height) = head.logical();
    Node {
        id: monitor.device_id.clone(),
        label: monitor.friendly_name.clone(),
        kind: Kind::Physical,
        active: head.enabled,
        primary: head.primary,
        desired_position: Position {
            x: head.position.0,
            y: head.position.1,
        },
        mode: NodeMode {
            width,
            height,
            refresh_hz: head.mode.map_or(0., |m| f64::from(m.refresh_mhz) / 1000.),
        },
        device_id: monitor.device_id.clone(),
    }
}
/// Turns the displays of `nodes` on or off and puts them in their places, all at once. `modes`
/// gives the settings of those that go back to earlier ones.
pub(crate) fn change_nodes(nodes: &[Node], modes: &BTreeMap<String, Change>) -> Result<()> {
    let all = Topology::query_all()?.monitors();
    let changes: Vec<Change> = nodes
        .iter()
        .filter_map(|node| {
            let monitor = all.iter().find(|m| m.device_id == node.device_id)?;
            let earlier = modes.get(&node.device_id).filter(|_| node.active);
            Some(Change {
                name: monitor.display_name.clone(),
                enabled: Some(node.active),
                position: node
                    .active
                    .then_some((node.desired_position.x, node.desired_position.y)),
                primary: (node.active && node.primary).then_some(true),
                ..earlier.cloned().unwrap_or_default()
            })
        })
        .collect();
    ensure!(
        changes.iter().any(|change| change.enabled == Some(true)),
        "no display of the layout is connected"
    );
    desktop::apply(&changes)
}
impl Topology {
    pub fn query() -> Result<Self> {
        let mut heads = desktop::heads()?;
        heads.retain(|head| head.enabled);
        Ok(Self { heads })
    }
    pub fn query_all() -> Result<Self> {
        Ok(Self {
            heads: desktop::heads()?,
        })
    }
    pub fn monitors(&self) -> Vec<Monitor> {
        let mut monitors: Vec<_> = self.heads.iter().map(Monitor::of).collect();
        monitors.sort_by_key(|m| (!m.primary, m.head.position));
        monitors
    }
    pub fn active_monitors_strict(&self) -> Result<Vec<Monitor>> {
        let mut monitors = self.monitors();
        monitors.retain(|monitor| monitor.head.enabled);
        Ok(monitors)
    }
    pub fn available_monitors(&self) -> Vec<Monitor> {
        self.monitors()
    }
    pub fn nodes(&self) -> Result<Vec<Node>> {
        self.nodes_of_monitors(&self.monitors())
    }
    pub fn nodes_of_monitors(&self, monitors: &[Monitor]) -> Result<Vec<Node>> {
        Ok(monitors.iter().map(node_of).collect())
    }
    pub fn refresh(&self, id: &str) -> Result<Rate> {
        self.monitors()
            .iter()
            .find(|monitor| monitor.matches(id))
            .and_then(|monitor| monitor.head.mode)
            .map(|mode| Rate(mode.refresh_mhz))
            .with_context(|| format!("the display {id} is not on"))
    }
    pub fn set_positions(&mut self, positions: &BTreeMap<String, Position>) -> Result<()> {
        let changes: Vec<_> = self
            .monitors()
            .iter()
            .filter_map(|monitor| {
                let place = positions.get(&monitor.device_id)?;
                Some(Change {
                    position: Some((place.x, place.y)),
                    ..Change::of(&monitor.display_name)
                })
            })
            .collect();
        desktop::apply(&changes)
    }
    /// Only these displays stay on.
    pub fn set_active(ids: &[String]) -> Result<()> {
        let mut nodes = Self::query_all()?.nodes()?;
        for node in &mut nodes {
            node.active = ids.contains(&node.device_id);
        }
        change_nodes(&nodes, &BTreeMap::new())
    }
    /// Compositors that remember a layout have saved it when it was applied.
    pub fn save_current() -> Result<()> {
        Ok(())
    }
}
/// The displays that are on.
pub fn monitors() -> Result<Vec<Monitor>> {
    Ok(Topology::query()?.monitors())
}
pub fn active_displays() -> Result<usize> {
    Ok(Topology::query()?.heads.len())
}
/// Whether `hint` names the primary display; `None` when it is not on.
pub fn shown_primary(hint: &str) -> Result<Option<bool>> {
    Ok(monitors()?
        .iter()
        .find(|monitor| monitor.matches(hint))
        .map(|monitor| monitor.primary))
}
pub fn active_device_ids() -> Result<Vec<String>> {
    Ok(monitors()?.into_iter().map(|m| m.device_id).collect())
}

/// Where displays moved from, for the places remote monitors take.
static MOVED: Mutex<BTreeMap<String, (Position, Position)>> = Mutex::new(BTreeMap::new());

/// Places the displays as `nodes` says; [`restore_positions`] undoes it.
pub fn apply_layout(nodes: &[Node]) -> Result<()> {
    let current = Topology::query()?.nodes()?;
    change_nodes(nodes, &BTreeMap::new())?;
    let mut moved = lock_unpoisoned(&MOVED);
    for node in nodes.iter().filter(|node| node.active) {
        let Some(before) = current.iter().find(|n| n.device_id == node.device_id) else {
            continue;
        };
        let applied = node.desired_position;
        if before.desired_position != applied || moved.contains_key(&node.device_id) {
            let entry = moved
                .entry(node.device_id.clone())
                .or_insert((before.desired_position, applied));
            entry.1 = applied;
            crate::display_recovery::position(&node.device_id, &node.label, entry.0, applied)?;
        }
    }
    Ok(())
}
pub fn restore_positions() -> Result<()> {
    let mut moved = lock_unpoisoned(&MOVED);
    if moved.is_empty() {
        return Ok(());
    }
    let mut topology = Topology::query()?;
    let nodes = topology.nodes()?;
    let positions: BTreeMap<_, _> = moved
        .iter()
        .filter(|(id, (_, applied))| {
            nodes
                .iter()
                .any(|n| n.device_id == **id && n.desired_position == *applied)
        })
        .map(|(id, (before, _))| (id.clone(), *before))
        .collect();
    if !positions.is_empty() {
        topology.set_positions(&positions)?;
    }
    for id in std::mem::take(&mut *moved).into_keys() {
        crate::display_recovery::release_position(&id)?;
    }
    Ok(())
}
/// The layout with moved displays in their own places.
pub(super) fn own_places(nodes: &mut [Node]) {
    let moved = lock_unpoisoned(&MOVED);
    for node in nodes {
        if let Some((before, _)) = moved.get(&node.device_id) {
            node.desired_position = *before;
        }
    }
}
/// A connector's EDID, from the kernel.
fn edid(connector: &str) -> Vec<u8> {
    let Ok(entries) = std::fs::read_dir("/sys/class/drm") else {
        return vec![];
    };
    entries
        .flatten()
        .find(|entry| {
            // card1-DP-1
            let name = entry.file_name();
            let name = name.to_string_lossy();
            name.split_once('-')
                .is_some_and(|(_, own)| own == connector)
        })
        .and_then(|entry| std::fs::read(entry.path().join("edid")).ok())
        .unwrap_or_default()
}
pub fn edid_refresh(hint: &str, targets: &[u32]) -> Result<serde_json::Value> {
    let monitors = Topology::query_all()?.monitors();
    let monitor = monitors
        .iter()
        .find(|monitor| monitor.matches(hint) || monitor.friendly_name.eq_ignore_ascii_case(hint))
        .context("display device not found for EDID refresh validation")?;
    let info = butterpollo_media_policy::edid::Refresh::parse(&edid(&monitor.display_name));
    let mut response = serde_json::to_value(&info)?;
    response["status"] = true.into();
    response["device_id"] = monitor.device_id.clone().into();
    response["device_label"] = monitor.friendly_name.clone().into();
    response["targets"] = targets
        .iter()
        .map(|hz| {
            let (supported, method) = info.support(*hz);
            serde_json::json!({"hz":hz,"supported":supported,"method":method})
        })
        .collect::<Vec<_>>()
        .into();
    Ok(response)
}
