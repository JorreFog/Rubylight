//! Every other desktop: the screen-sharing portal. The user picks the display once; the portal
//! gives a token that stands for the answer from then on.
use crate::{Cast, Error, Options};
use std::{
    collections::HashMap,
    fs,
    path::Path,
    sync::{
        atomic::{AtomicU32, Ordering},
        mpsc,
    },
    time::Duration,
};
use zbus::{
    blocking::{Connection, Proxy},
    zvariant::{OwnedFd, OwnedObjectPath, OwnedValue, Value},
};

const BUS: &str = "org.freedesktop.portal.Desktop";
const DESKTOP: &str = "/org/freedesktop/portal/desktop";
const SCREEN_CAST: &str = "org.freedesktop.portal.ScreenCast";
/// How long the user has to answer the desktop's question.
const ANSWER: Duration = Duration::from_secs(60);
type Answer = HashMap<String, OwnedValue>;
type Streams = Vec<(u32, Answer)>;

struct Session {
    connection: Connection,
    path: OwnedObjectPath,
}
impl Drop for Session {
    fn drop(&mut self) {
        let _ = Proxy::new(
            &self.connection,
            BUS,
            self.path.as_ref(),
            "org.freedesktop.portal.Session",
        )
        .and_then(|session| session.call::<_, _, ()>("Close", &()));
    }
}
fn token() -> String {
    static NEXT: AtomicU32 = AtomicU32::new(0);
    format!(
        "rubylight_{}_{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    )
}
/// Makes a request and waits for its answer, which comes as a signal of an object the caller
/// names beforehand.
fn request(
    connection: &Connection,
    timeout: Duration,
    call: impl FnOnce(&str) -> zbus::Result<()>,
) -> Result<Answer, Error> {
    let token = token();
    let sender = connection
        .unique_name()
        .map(|name| name.trim_start_matches(':').replace('.', "_"))
        .unwrap_or_default();
    let path = format!("{DESKTOP}/request/{sender}/{token}");
    let request = Proxy::new(connection, BUS, path, "org.freedesktop.portal.Request")?;
    let mut answers = request.receive_signal("Response")?;
    call(&token)?;
    let (say, heard) = mpsc::channel();
    std::thread::spawn(move || {
        let answer = answers
            .next()
            .and_then(|message| message.body().deserialize::<(u32, Answer)>().ok());
        let _ = say.send(answer);
    });
    match heard.recv_timeout(timeout) {
        Ok(Some((0, answer))) => Ok(answer),
        Ok(Some((1, _))) => Err(Error::Refused(
            "screen sharing was declined on the PC".into(),
        )),
        Ok(_) => Err(Error::Refused(
            "the desktop's screen-sharing portal failed".into(),
        )),
        Err(_) => {
            let _ = request.call::<_, _, ()>("Close", &());
            Err(Error::Refused(
                "nobody answered the desktop's question to share the screen".into(),
            ))
        }
    }
}
/// The names of outputs come from the compositor and become part of a file's name.
fn permission(options: &Options) -> Option<std::path::PathBuf> {
    let folder = options.permission.as_deref()?;
    let name: String = options
        .output
        .as_deref()
        .unwrap_or("any")
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' {
                c
            } else {
                '_'
            }
        })
        .collect();
    Some(folder.join(format!("screen-{name}")))
}
fn keep(path: &Path, token: &str) {
    use std::os::unix::fs::OpenOptionsExt;
    let write = || -> std::io::Result<()> {
        if let Some(folder) = path.parent() {
            fs::create_dir_all(folder)?;
        }
        let mut file = fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .mode(0o600)
            .open(path)?;
        std::io::Write::write_all(&mut file, token.as_bytes())
    };
    // Without it the desktop asks again next time.
    let _ = write();
}
pub(crate) fn cast(options: &Options) -> Result<Cast, Error> {
    let connection = Connection::session().map_err(|_| Error::Unsupported)?;
    let portal = Proxy::new(&connection, BUS, DESKTOP, SCREEN_CAST)?;
    let version: u32 = portal
        .get_property("version")
        .map_err(|_| Error::Unsupported)?;
    let answer = request(&connection, Duration::from_secs(10), |token| {
        let options = HashMap::from([
            ("handle_token", Value::from(token)),
            ("session_handle_token", Value::from(token)),
        ]);
        portal
            .call::<_, _, OwnedObjectPath>("CreateSession", &(options,))
            .map(drop)
    })?;
    let handle: String = answer
        .get("session_handle")
        .and_then(|value| value.try_clone().ok())
        .and_then(|value| String::try_from(value).ok())
        .ok_or_else(|| Error::Refused("the portal opened no session".into()))?;
    let session = Session {
        path: OwnedObjectPath::try_from(handle).map_err(|e| Error::Refused(e.to_string()))?,
        connection: connection.clone(),
    };
    let known = permission(options);
    let kept = known
        .as_deref()
        .and_then(|path| fs::read_to_string(path).ok());
    let modes: u32 = portal.get_property("AvailableCursorModes").unwrap_or(1);
    // 1 hides the pointer, 2 draws it.
    let pointer = if options.cursor && modes & 2 != 0 {
        2u32
    } else {
        1
    };
    request(&connection, Duration::from_secs(10), |token| {
        let mut wanted = HashMap::from([
            ("handle_token", Value::from(token)),
            // Displays, not windows.
            ("types", Value::from(1u32)),
            ("multiple", Value::from(false)),
        ]);
        if modes & pointer != 0 {
            wanted.insert("cursor_mode", Value::from(pointer));
        }
        if version >= 4 {
            // Until the user takes it back.
            wanted.insert("persist_mode", Value::from(2u32));
            if let Some(kept) = kept.as_deref().filter(|kept| !kept.is_empty()) {
                wanted.insert("restore_token", Value::from(kept));
            }
        }
        portal
            .call::<_, _, OwnedObjectPath>("SelectSources", &(&session.path, wanted))
            .map(drop)
    })?;
    let mut answer = request(&connection, ANSWER, |token| {
        let options = HashMap::from([("handle_token", Value::from(token))]);
        portal
            .call::<_, _, OwnedObjectPath>("Start", &(&session.path, "", options))
            .map(drop)
    })?;
    if let (Some(path), Some(token)) = (
        known.as_deref(),
        answer
            .remove("restore_token")
            .and_then(|value| String::try_from(value).ok()),
    ) {
        keep(path, &token);
    }
    let (node, _) = answer
        .remove("streams")
        .and_then(|value| Streams::try_from(value).ok())
        .and_then(|streams| streams.into_iter().next())
        .ok_or_else(|| Error::Refused("the portal shared no display".into()))?;
    let remote: OwnedFd = portal.call(
        "OpenPipeWireRemote",
        &(&session.path, HashMap::<&str, Value<'_>>::new()),
    )?;
    Ok(Cast {
        remote: Some(remote.into()),
        node,
        size: None,
        _session: Box::new(session),
    })
}
