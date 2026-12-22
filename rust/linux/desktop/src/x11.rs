//! An X11 desktop's outputs through RandR.
use crate::{Output, RECT, Shared};
use anyhow::{Context, Result, ensure};
use std::sync::Arc;
use x11rb::{
    connection::{Connection, RequestConnection},
    protocol::{
        Event,
        randr::{self, ConnectionExt as _},
        xproto::ConnectionExt as _,
    },
};

fn read(connection: &impl Connection, root: u32) -> Result<Vec<Output>> {
    let resources = connection
        .randr_get_screen_resources_current(root)?
        .reply()?;
    let primary = connection.randr_get_output_primary(root)?.reply()?.output;
    let mut outputs = vec![];
    for &id in &resources.outputs {
        let info = connection
            .randr_get_output_info(id, resources.config_timestamp)?
            .reply()?;
        if info.crtc == 0 {
            continue;
        }
        let crtc = connection
            .randr_get_crtc_info(info.crtc, resources.config_timestamp)?
            .reply()?;
        if crtc.width == 0 {
            continue;
        }
        let mode = resources.modes.iter().find(|mode| mode.id == crtc.mode);
        let refresh = mode
            .filter(|mode| mode.htotal > 0 && mode.vtotal > 0)
            .map_or(0, |mode| {
                (u64::from(mode.dot_clock) * 1000
                    / (u64::from(mode.htotal) * u64::from(mode.vtotal))) as u32
            });
        let transform = match u16::from(crtc.rotation) & 0xf {
            2 => 1,
            4 => 2,
            8 => 3,
            _ => 0,
        };
        let name = String::from_utf8_lossy(&info.name).into_owned();
        outputs.push(Output {
            description: name.clone(),
            name,
            rect: RECT {
                left: crtc.x.into(),
                top: crtc.y.into(),
                right: i32::from(crtc.x) + i32::from(crtc.width),
                bottom: i32::from(crtc.y) + i32::from(crtc.height),
            },
            mode: mode.map_or((crtc.width.into(), crtc.height.into()), |mode| {
                (mode.width.into(), mode.height.into())
            }),
            refresh_mhz: refresh,
            transform,
            scale: 1,
            primary: id == primary,
            ..Default::default()
        });
    }
    Ok(outputs)
}

pub(crate) fn watch(shared: &Arc<Shared>) -> Result<()> {
    ensure!(std::env::var_os("DISPLAY").is_some(), "DISPLAY is not set");
    let (connection, screen) = x11rb::connect(None).context("connecting to the X server")?;
    let root = connection.setup().roots[screen].root;
    connection
        .extension_information(randr::X11_EXTENSION_NAME)?
        .context("the X server has no RandR")?;
    connection.randr_select_input(
        root,
        randr::NotifyMask::SCREEN_CHANGE
            | randr::NotifyMask::CRTC_CHANGE
            | randr::NotifyMask::OUTPUT_CHANGE,
    )?;
    connection.get_input_focus()?.reply()?;
    shared.publish(read(&connection, root)?);
    let shared = shared.clone();
    std::thread::Builder::new()
        .name("outputs".into())
        .spawn(move || {
            while let Ok(event) = connection.wait_for_event() {
                if matches!(
                    event,
                    Event::RandrScreenChangeNotify(_) | Event::RandrNotify(_)
                ) {
                    match read(&connection, root) {
                        Ok(outputs) => shared.publish(outputs),
                        Err(_) => break,
                    }
                }
            }
            shared.close();
        })?;
    Ok(())
}
