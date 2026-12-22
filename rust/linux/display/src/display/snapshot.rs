//! A saved layout: which displays are on, where, and with which settings.
use super::{Monitor, Topology, change_nodes};
use anyhow::{Context, Result, ensure};
use butterpollo_media_policy::topology::Node;
use rubylight_linux_desktop::{Change, Mode};
use serde::{Deserialize, Serialize};
use std::{collections::BTreeMap, path::Path};

#[derive(Clone, Serialize, Deserialize)]
pub struct Snapshot {
    pub version: u32,
    pub nodes: Vec<Node>,
    pub hdr: BTreeMap<String, bool>,
    #[serde(default)]
    pub clone_groups: Vec<Vec<String>>,
    /// In percent.
    #[serde(default)]
    pub scale: BTreeMap<String, u32>,
    /// `wl_output.transform`.
    #[serde(default)]
    pub rotation: BTreeMap<String, u32>,
    #[serde(default)]
    pub sources: BTreeMap<String, u32>,
    /// Each display's own mode; a node has its size on the desktop.
    #[serde(default)]
    pub modes: BTreeMap<String, (u32, u32, u32)>,
}
impl Snapshot {
    pub fn read(path: &Path) -> Result<Self> {
        let bytes = std::fs::read(path).with_context(|| format!("reading {}", path.display()))?;
        Self::decode(&serde_json::from_slice(&bytes)?)
    }
    pub fn decode(value: &serde_json::Value) -> Result<Self> {
        let snapshot: Self = serde_json::from_value(value.clone())?;
        ensure!(
            snapshot.version == 1,
            "unsupported display snapshot version"
        );
        ensure!(!snapshot.nodes.is_empty(), "the display snapshot is empty");
        Ok(snapshot)
    }
    pub fn capture() -> Result<Self> {
        Ok(Self::of(&Topology::query()?.monitors()))
    }
    fn of(monitors: &[Monitor]) -> Self {
        let mut snapshot = Self {
            version: 1,
            nodes: monitors.iter().map(super::node_of).collect(),
            hdr: BTreeMap::new(),
            clone_groups: vec![],
            scale: BTreeMap::new(),
            rotation: BTreeMap::new(),
            sources: BTreeMap::new(),
            modes: BTreeMap::new(),
        };
        for monitor in monitors {
            let (id, head) = (&monitor.device_id, &monitor.head);
            if let Some(hdr) = head.hdr {
                snapshot.hdr.insert(id.clone(), hdr);
            }
            let scale = super::modes::percent(head.scale);
            snapshot.scale.insert(id.clone(), scale);
            snapshot.rotation.insert(id.clone(), head.transform);
            if let Some(mode) = head.mode {
                let mode = (mode.width, mode.height, mode.refresh_mhz);
                snapshot.modes.insert(id.clone(), mode);
            }
        }
        snapshot
    }
    pub fn restore(&self) -> Result<()> {
        self.restore_excluding(&[])
    }
    /// Whether every display this layout turns on is connected now.
    pub fn displays_connected(&self) -> bool {
        let Ok(all) = Topology::query_all().map(|topology| topology.monitors()) else {
            return false;
        };
        let mut active = self.nodes.iter().filter(|node| node.active).peekable();
        active.peek().is_some()
            && active.all(|node| all.iter().any(|m| m.device_id == node.device_id))
    }
    /// Goes back to this layout; the displays of `excluded` stay as they are, and a display that
    /// has come since stays on to the right.
    pub fn restore_excluding(&self, excluded: &[String]) -> Result<()> {
        ensure!(self.version == 1, "unsupported display snapshot version");
        let keep = |id: &str| excluded.iter().any(|e| id.eq_ignore_ascii_case(e));
        let all = Topology::query_all()?.nodes()?;
        let mut nodes: Vec<Node> = self
            .nodes
            .iter()
            .filter(|node| !keep(&node.device_id))
            .filter(|node| all.iter().any(|n| n.device_id == node.device_id))
            .cloned()
            .collect();
        if !nodes.iter().any(|node| node.active) {
            tracing::warn!("no display of the saved layout is connected; nothing to restore");
            return Ok(());
        }
        for mut node in all {
            if nodes.iter().any(|n| n.device_id == node.device_id) {
                continue;
            }
            if node.active {
                let right = nodes
                    .iter()
                    .filter(|n| n.active)
                    .map(|n| n.desired_position.x.saturating_add(n.mode.width as i32));
                node.desired_position.x = right.max().unwrap_or(0);
                node.desired_position.y = 0;
                node.primary = false;
            }
            nodes.push(node);
        }
        let settings = self
            .modes
            .iter()
            .filter(|(id, _)| !keep(id))
            .map(|(id, (width, height, refresh_mhz))| {
                let change = Change {
                    mode: Some(Mode {
                        width: *width,
                        height: *height,
                        refresh_mhz: *refresh_mhz,
                    }),
                    scale: self.scale.get(id).map(|percent| f64::from(*percent) / 100.),
                    transform: self.rotation.get(id).copied(),
                    hdr: self.hdr.get(id).copied(),
                    ..Default::default()
                };
                (id.clone(), change)
            })
            .collect();
        change_nodes(&nodes, &settings)
    }
}
