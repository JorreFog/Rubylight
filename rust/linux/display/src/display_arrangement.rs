//! The desktop's layout while displays are streamed: exclusive, primary or isolated, shared by
//! the streams and put back when the last one ends.
//!
//! Each change is one transaction of the compositor. None of Windows' watches over displays that
//! wake or layouts it recalls are here: a compositor changes a layout only when told, and says
//! at once when it has.
use crate::{
    display::{Monitor, Snapshot, Topology, change_nodes, monitors},
    lock_unpoisoned,
};
use anyhow::{Context, Result};
use butterpollo_media_policy::{
    display_policy::{self, Arrangement},
    topology::Node,
};
use std::{
    collections::{BTreeMap, BTreeSet},
    path::Path,
    sync::{Arc, Mutex},
};

#[derive(Default)]
struct State {
    before: Option<Snapshot>,
    applied: Vec<Node>,
    /// Streamed displays in the order their streams came, each once per stream.
    owners: Vec<Arc<Mutex<String>>>,
    arrangement: Option<Arrangement>,
    retained: Vec<String>,
}
impl State {
    fn targets(&self) -> Vec<String> {
        let mut targets: Vec<String> = vec![];
        for owner in &self.owners {
            let owner = lock_unpoisoned(owner).clone();
            if !targets.contains(&owner) {
                targets.push(owner);
            }
        }
        targets
    }
    /// Lays the displays out for the streams there are.
    fn lay_out(&mut self) -> Result<()> {
        let arrangement = self.arrangement.context("no display layout is held")?;
        let before = self.before.as_ref().map_or(&[][..], |b| &b.nodes[..]);
        let mut current = Topology::query()?.nodes()?;
        // Displays the layout switched off are part of it still.
        for node in before.iter().filter(|node| node.active) {
            if !current.iter().any(|n| n.device_id == node.device_id) {
                current.push(Node {
                    active: arrangement != Arrangement::Exclusive,
                    primary: false,
                    ..node.clone()
                });
            }
        }
        let connected = Topology::query_all()?.nodes()?;
        current.retain(|node| connected.iter().any(|n| n.device_id == node.device_id));
        let desired = arrangement.compose_all_after_hotplug(
            &current,
            &self.targets(),
            &self.retained,
            before,
        )?;
        change_nodes(&desired, &BTreeMap::new())?;
        // Some desktops move the whole layout to start at the origin.
        let shown = Topology::query()?.nodes()?;
        self.applied = desired
            .into_iter()
            .map(|node| {
                let now = shown.iter().find(|n| n.device_id == node.device_id);
                now.cloned().unwrap_or(Node {
                    active: false,
                    primary: false,
                    ..node
                })
            })
            .collect();
        if arrangement.makes_stream_main()
            && let Some(first) = self.targets().first()
            && let Some(monitor) = monitors()?.iter().find(|m| m.device_id == *first)
        {
            crate::compositor::focus(&monitor.display_name);
        }
        Ok(())
    }
}
static STATE: Mutex<Option<State>> = Mutex::new(None);
fn with<R>(change: impl FnOnce(&mut State) -> R) -> R {
    change(lock_unpoisoned(&STATE).get_or_insert_default())
}
fn device_of(output: &str) -> Result<String> {
    monitors()?
        .into_iter()
        .find(|monitor| monitor.matches(output))
        .map(|monitor| monitor.device_id)
        .with_context(|| format!("the stream's display {output} is not on"))
}
/// Whether the active displays are the ones `applied` has on, each in its place.
pub fn matches(nodes: &[Node], applied: &[Node]) -> bool {
    let on = |all: &[Node]| -> BTreeSet<_> {
        let active = all.iter().filter(|node| node.active);
        active
            .map(|n| {
                (
                    n.device_id.clone(),
                    n.desired_position.x,
                    n.desired_position.y,
                )
            })
            .collect()
    };
    on(nodes) == on(applied)
}
/// Whether the displays still have the layout a stream applied. One that is no longer connected
/// is no change by the user.
pub fn unchanged(applied: &[Node]) -> Result<bool> {
    let connected = Topology::query_all()?.nodes()?;
    let mut expected = applied.to_vec();
    expected.retain(|node| connected.iter().any(|n| n.device_id == node.device_id));
    Ok(matches(&connected, &expected))
}
/// Whether a layout switched a display off that was on: it goes back whatever changed since.
pub fn disabled_original_displays(before: &[Node], applied: &[Node]) -> bool {
    before.iter().filter(|node| node.active).any(|original| {
        !applied
            .iter()
            .any(|node| node.device_id == original.device_id && node.active)
    })
}
pub fn has_active_lease() -> bool {
    with(|state| !state.owners.is_empty())
}
/// A stream's part in the layout.
pub struct Lease {
    arrangement: Arrangement,
    target: Arc<Mutex<String>>,
}
impl Lease {
    pub fn exclusive(&self) -> bool {
        self.arrangement() == Arrangement::Exclusive
    }
    /// The layout in force for this stream: the running streams', if it joined them.
    pub fn arrangement(&self) -> Arrangement {
        with(|state| state.arrangement).unwrap_or(self.arrangement)
    }
    pub fn makes_primary(&self) -> bool {
        let first = with(|state| state.targets().first().cloned());
        self.arrangement().makes_stream_main()
            && first == Some(lock_unpoisoned(&self.target).clone())
    }
    /// Nothing is recalled when a display arrives, so nothing fails to be put back.
    pub fn repair_failure(&self) -> Option<&str> {
        None
    }
    /// `virtual_target`: the streamed display is made for streaming, so the user's own layout
    /// has it not. `original`: that layout, read before the display came.
    pub fn acquire(
        output: &str,
        arrangement: Arrangement,
        retained: &[String],
        virtual_target: bool,
        original: Option<Snapshot>,
        _device: &str,
    ) -> Result<Self> {
        let device = device_of(output)?;
        let target = Arc::new(Mutex::new(device.clone()));
        with(|state| {
            let first = state.owners.is_empty();
            if first {
                let mut before = match crate::display_recovery::take_left_layout() {
                    Some(left) => left,
                    None => match original {
                        Some(original) => original,
                        None => Snapshot::capture()?,
                    },
                };
                if virtual_target {
                    before.nodes.retain(|node| node.device_id != device);
                }
                // On paper before it is on the screen.
                crate::display_recovery::layout(Some(before.clone()))?;
                state.before = Some(before);
                state.arrangement = Some(arrangement);
            }
            state.retained = retained.to_vec();
            state.owners.push(target.clone());
            if let Err(error) = state.lay_out() {
                state.owners.pop();
                if first {
                    put_back(state);
                }
                return Err(error);
            }
            Ok(())
        })?;
        Ok(Self {
            arrangement,
            target,
        })
    }
    /// Ends the lease, and with it what `remains` of the stream: its display above all, which
    /// goes once the others are back.
    pub fn end(self, remains: impl Send + 'static) {
        drop(self);
        drop(remains);
    }
    pub fn follow_wake(&self) -> Result<bool> {
        Ok(false)
    }
    pub fn after_cut_watch(&self) -> bool {
        false
    }
    /// Displays the layout switched off that something else has switched back on.
    pub fn switched_back_on(&self) -> Result<(Vec<String>, bool)> {
        let active = crate::display::active_device_ids()?;
        Ok(with(|state| {
            let Some(before) = &state.before else {
                return (vec![], false);
            };
            let on = display_policy::switched_back_on(&before.nodes, &state.applied, &active);
            (on, false)
        }))
    }
    /// Lays the displays out again after the stream's own was made anew.
    pub fn reapply(&self, output: &str, retained: &[String]) -> Result<()> {
        let device = device_of(output)?;
        with(|state| {
            let old = std::mem::replace(&mut *lock_unpoisoned(&self.target), device.clone());
            for owner in &state.owners {
                let mut owner = lock_unpoisoned(owner);
                if *owner == old {
                    owner.clone_from(&device);
                }
            }
            state.retained = retained.to_vec();
            state.lay_out()
        })
    }
    pub fn matches_current(
        &self,
        current: &[Node],
        monitors: &[Monitor],
        output: &str,
        retained: &[String],
    ) -> bool {
        let own = lock_unpoisoned(&self.target).clone();
        with(|state| {
            state.retained == retained
                && monitors
                    .iter()
                    .any(|monitor| monitor.matches(output) && monitor.device_id == own)
                && matches(current, &state.applied)
        })
    }
    pub fn reapply_after_departure(
        &self,
        output: &str,
        retained: &[String],
    ) -> Result<Option<String>> {
        self.reapply(output, retained)?;
        Ok(None)
    }
}
impl Drop for Lease {
    fn drop(&mut self) {
        with(|state| {
            state
                .owners
                .retain(|owner| !Arc::ptr_eq(owner, &self.target));
            if state.owners.is_empty() {
                put_back(state);
            } else if let Err(error) = state.lay_out() {
                tracing::warn!(error = %format!("{error:#}"), "the displays could not be laid out for the remaining streams");
            }
        });
    }
}
/// The user's own layout again.
fn put_back(state: &mut State) {
    let State {
        before,
        applied,
        retained,
        ..
    } = std::mem::take(state);
    let Some(before) = before else {
        return;
    };
    let result = (|| {
        // What the user changed meanwhile stays, unless displays of theirs are off.
        if disabled_original_displays(&before.nodes, &applied) || unchanged(&applied)? {
            before.restore_excluding(&retained)?;
        }
        crate::display_recovery::layout(None)
    })();
    if let Err(error) = result {
        tracing::warn!(error = %format!("{error:#}"), "the display layout from before the stream could not be restored; the next start tries again");
    }
}
/// Switches on a selected, connected display that is off, for as long as it is streamed.
pub struct Activation {
    name: String,
}
impl Activation {
    pub fn acquire(output: &str) -> Result<Option<Self>> {
        let all = Topology::query_all()?;
        let monitors = all.monitors();
        let Some(monitor) = monitors.iter().find(|monitor| monitor.matches(output)) else {
            return Ok(None);
        };
        let on = |m: &Monitor| {
            crate::display::monitors()
                .is_ok_and(|now| now.iter().any(|n| n.display_name == m.display_name))
        };
        if on(monitor) {
            return Ok(None);
        }
        crate::display::Snapshot::capture()
            .and_then(|before| crate::display_recovery::layout(Some(before)))?;
        rubylight_linux_desktop::apply(&[rubylight_linux_desktop::Change {
            enabled: Some(true),
            ..rubylight_linux_desktop::Change::of(&monitor.display_name)
        }])?;
        Ok(Some(Self {
            name: monitor.display_name.clone(),
        }))
    }
}
impl Drop for Activation {
    fn drop(&mut self) {
        let result = rubylight_linux_desktop::apply(&[rubylight_linux_desktop::Change {
            enabled: Some(false),
            ..rubylight_linux_desktop::Change::of(&self.name)
        }]);
        match result {
            Ok(()) if !has_active_lease() => {
                let _ = crate::display_recovery::layout(None);
            }
            Ok(()) => {}
            Err(error) => {
                tracing::warn!(output = %self.name, error = %format!("{error:#}"), "the display could not be switched off again");
            }
        }
    }
}
/// Tells the layout streams hold that a remote monitor's display came (`on`) or is about to go.
pub fn retain(output: &str, on: bool) -> Result<()> {
    if !has_active_lease() {
        return Ok(());
    }
    let id = device_of(output).unwrap_or_else(|_| output.to_owned());
    let current = Topology::query()?.nodes()?;
    with(|state| {
        state.retained.retain(|r| *r != id);
        if !on {
            state.applied.retain(|node| node.device_id != id);
            return;
        }
        state.retained.push(id.clone());
        if let Some(node) = current.into_iter().find(|node| node.device_id == id) {
            state.applied.retain(|n| n.device_id != id);
            state.applied.push(node);
        }
    });
    Ok(())
}
/// No compositor recalls a layout over the others when a display arrives.
pub fn undo_recall_for_remote_monitor(_before: &Snapshot, _output: &str) -> Result<()> {
    Ok(())
}
/// Windows' memory of layouts it must be cured of.
pub fn initialize_remembered(_directory: &Path) {}
/// Counts display departures a stream must repair after; a compositor needs none repaired.
pub fn departures() -> u64 {
    0
}
pub fn wake_layouts() -> u64 {
    0
}
pub fn minimized_before_departure() -> Option<BTreeSet<isize>> {
    None
}
/// Holds off Windows' watch over a display that wakes; there is none.
pub struct WakeWatchOff(());
pub fn hold_off_wake_watch() -> WakeWatchOff {
    WakeWatchOff(())
}
impl Drop for WakeWatchOff {
    fn drop(&mut self) {}
}
pub fn close_wake_watch() {}
pub fn wake_watch_settling() -> bool {
    false
}
