//! Shared D-Bus connections: the login's session bus and the system bus.
use anyhow::{Context, Result};
use std::sync::{Mutex, PoisonError};
use zbus::blocking::Connection;

static SESSION: Mutex<Option<Connection>> = Mutex::new(None);
static SYSTEM: Mutex<Option<Connection>> = Mutex::new(None);

fn shared(
    slot: &Mutex<Option<Connection>>,
    connect: fn() -> zbus::Result<Connection>,
) -> zbus::Result<Connection> {
    let mut slot = slot.lock().unwrap_or_else(PoisonError::into_inner);
    // A bus that restarted ends the connection; the next call makes a new one.
    if let Some(connection) = slot.as_ref().filter(|c| !c.inner().is_closed()) {
        return Ok(connection.clone());
    }
    let connection = connect()?;
    *slot = Some(connection.clone());
    Ok(connection)
}
/// The signed-in user's session bus.
pub fn session() -> Result<Connection> {
    shared(&SESSION, Connection::session).context("the desktop session bus cannot be reached")
}
pub fn system() -> Result<Connection> {
    shared(&SYSTEM, Connection::system).context("the system bus cannot be reached")
}
/// Whether `name` has an owner on the bus now.
pub fn running(bus: &Connection, name: &str) -> bool {
    zbus::blocking::fdo::DBusProxy::new(bus)
        .ok()
        .and_then(|proxy| proxy.name_has_owner(name.try_into().ok()?).ok())
        .unwrap_or(false)
}
