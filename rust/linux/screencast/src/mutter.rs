//! GNOME: Mutter's own interface, which asks nobody: programs of the user's session may use it,
//! as GNOME's remote desktop does.
use crate::{Cast, Error, Options};
use std::{collections::HashMap, sync::mpsc, time::Duration};
use zbus::{
    blocking::{Connection, Proxy},
    zvariant::{OwnedObjectPath, Value},
};

const NAME: &str = "org.gnome.Mutter.ScreenCast";
struct Session {
    connection: Connection,
    path: OwnedObjectPath,
}
impl Drop for Session {
    fn drop(&mut self) {
        let _ = Proxy::new(
            &self.connection,
            NAME,
            self.path.as_ref(),
            "org.gnome.Mutter.ScreenCast.Session",
        )
        .and_then(|session| session.call::<_, _, ()>("Stop", &()));
    }
}
pub(crate) fn cast(options: &Options) -> Result<Cast, Error> {
    let connection = Connection::session().map_err(|_| Error::Unsupported)?;
    let bus = zbus::blocking::fdo::DBusProxy::new(&connection)?;
    if !bus
        .name_has_owner(NAME.try_into().map_err(|_| Error::Unsupported)?)
        .unwrap_or(false)
    {
        return Err(Error::Unsupported);
    }
    let service = Proxy::new(&connection, NAME, "/org/gnome/Mutter/ScreenCast", NAME)?;
    let path: OwnedObjectPath =
        service.call("CreateSession", &(HashMap::<&str, Value<'_>>::new(),))?;
    let session = Session { connection, path };
    let proxy = Proxy::new(
        &session.connection,
        NAME,
        session.path.clone(),
        "org.gnome.Mutter.ScreenCast.Session",
    )?;
    // 0 hides the pointer, 1 draws it.
    let mode = HashMap::from([("cursor-mode", Value::from(u32::from(options.cursor)))]);
    let stream: OwnedObjectPath = proxy.call(
        "RecordMonitor",
        &(options.output.as_deref().unwrap_or(""), mode),
    )?;
    let stream = Proxy::new(
        &session.connection,
        NAME,
        stream,
        "org.gnome.Mutter.ScreenCast.Stream",
    )?;
    let mut added = stream.receive_signal("PipeWireStreamAdded")?;
    proxy.call::<_, _, ()>("Start", &())?;
    let (say, heard) = mpsc::channel();
    std::thread::spawn(move || {
        let node = added
            .next()
            .and_then(|message| message.body().deserialize::<u32>().ok());
        let _ = say.send(node);
    });
    let node = heard
        .recv_timeout(Duration::from_secs(5))
        .ok()
        .flatten()
        .ok_or_else(|| Error::Refused("GNOME started no stream".into()))?;
    Ok(Cast {
        remote: None,
        node,
        size: None,
        _session: Box::new(session),
    })
}
