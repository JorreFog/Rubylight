//! Atomic KMS plane engagement and property-set builders for [`Scanout`].

use nightjar_core::control::HdrMetadata;

use crate::kms::drm::{self, Card, Framebuffer, ModeInfo, Props};
use crate::kms::plan::{self, Layout, Object, Plane, Value};

use super::gpu_overlay::plane_supports_gpu_overlay;
use super::{
    Engaged, FB_CACHE_CAPACITY, FbCache, FbKey, OverlayBacking, OverlayCanvas, OverlayPlane,
    Scanout, Viewport, Wishes, caps_of, picture_rect,
};

type AtomicSets = Vec<(u32, u32, u64)>;

impl Scanout {
    /// The first picture (its framebuffer `fb`): the card's state now, the layout a test commit
    /// takes, the display mode for the stream's rate and the stream's properties, in one commit
    /// that shows the picture.
    pub(super) fn engage(
        &mut self,
        layout: plan::FbLayout,
        fb: Framebuffer,
        (key, generation, pool): (FbKey, crate::dmabuf::Generation, crate::dmabuf::FramesRef),
        visible: (i32, i32),
        (hdr, color): (Option<HdrMetadata>, (i32, i32)),
        viewport: &Viewport<'_>,
    ) -> Result<(), String> {
        let snapshot = match self.read_state() {
            Ok(snapshot) => snapshot,
            Err(why) => {
                self.card.remove_fb(fb);
                return Err(why);
            }
        };
        let card = &self.card;
        let plain: Vec<Plane> = snapshot.planes.iter().map(|(p, _)| p.clone()).collect();
        let layouts: Vec<Layout> = plan::candidates(
            &plain,
            self.output.crtc_index,
            layout.format,
            key.plane_modifier(layout.modifier),
        )
        .into_iter()
        .filter(|l| l.overlay.is_some())
        .collect();
        if layouts.is_empty() {
            card.remove_fb(fb);
            return Err(format!(
                "no two planes of {} take {} pictures with modifier {:#x} and an overlay above them",
                self.output.name,
                plan::fourcc_name(layout.format),
                layout.modifier
            ));
        }
        let (w, h) = (
            u32::from(snapshot.mode.hdisplay),
            u32::from(snapshot.mode.vdisplay),
        );
        // Prefer zero-copy GPU DMA-BUF overlay buffers exported from SDL's OpenGL render targets;
        // fall back to ARGB8888 dumb buffers if EGL export fails or the overlay plane rejects them.
        let gpu_exported = match &self.overlay_canvas {
            OverlayCanvas::Gpu(gpu) if gpu.size() == (w, h) => match gpu.export_dmabuf_fbs(card) {
                Ok(exported) => Some(exported),
                Err(why) => {
                    eprintln!(
                        "nightjar: kms: GPU DMA-BUF overlay unavailable ({why}); using GPU dirty-rect upload"
                    );
                    None
                }
            },
            _ => None,
        };
        let initial_backing = match gpu_exported {
            Some((fbs, format, modifier)) => OverlayBacking::GpuDmabuf {
                fbs,
                format,
                modifier,
            },
            None => match Self::alloc_dumb_overlay(card, w, h) {
                Ok(backing) => backing,
                Err(why) => {
                    card.remove_fb(fb);
                    return Err(why);
                }
            },
        };
        let rect = picture_rect(&snapshot.mode, &layout, visible, viewport);
        let next_fb = fb.id;
        let vrr_on = plan::vrr_engaged(
            &caps_of(&snapshot.connector, &snapshot.crtc),
            self.wishes.vrr,
        );
        let (fmt, modifier) = (layout.format, layout.modifier);
        let mut fbs = FbCache::new(FB_CACHE_CAPACITY);
        fbs.insert(key, (fb, layout), |_| true);
        let mut engaged = Engaged {
            snapshot,
            layout: layouts[0].clone(),
            format: (fmt, modifier),
            generation: Some(generation),
            pool,
            fbs,
            retired: Vec::new(),
            fbs_made: 1,
            fbs_reused: 0,
            next_fb,
            shown_fb: 0,
            rect,
            shown_rect: None,
            on_screen: None,
            overlay: OverlayPlane {
                plane: 0,
                backing: initial_backing,
                front: 0,
                shown: false,
                change: None,
            },
            background: None,
            hdr,
            color,
            blobs: Vec::new(),
            hdr_blob: None,
            restore: Vec::new(),
            props_dirty: true,
            vrr_on,
        };
        // The display mode for the stream's rate (or top refresh when VRR is engaged), of the size in use.
        let plan_modes: Vec<plan::Mode> =
            engaged.snapshot.modes.iter().map(ModeInfo::plan).collect();
        let current = engaged
            .snapshot
            .modes
            .iter()
            .position(|m| *m == engaged.snapshot.mode);
        let wanted = plan::pick_mode(&plan_modes, current, self.wishes.fps, engaged.vrr_on)
            .map(|i| engaged.snapshot.modes[i]);
        let original_mode = engaged.snapshot.mode;
        let mode_blob = match wanted.filter(|m| *m != engaged.snapshot.mode) {
            Some(m) => match card.mode_blob(&m) {
                Ok(blob) => {
                    eprintln!(
                        "nightjar: kms: display mode {}x{} at {:.2} Hz for {} fps",
                        m.hdisplay,
                        m.vdisplay,
                        m.refresh_hz(),
                        self.wishes.fps
                    );
                    engaged.blobs.push(blob);
                    engaged.snapshot.mode = m;
                    Some(blob)
                }
                Err(e) => {
                    eprintln!(
                        "nightjar: kms: the display mode for {} fps cannot be made ({e}); it stays",
                        self.wishes.fps
                    );
                    None
                }
            },
            None => None,
        };
        let (mut chosen, mut tried) = Self::test_layouts(
            card,
            &mut engaged,
            &self.output,
            &self.wishes,
            &layouts,
            mode_blob,
            (w, h),
        );
        if chosen.is_none()
            && let OverlayBacking::GpuDmabuf {
                format, modifier, ..
            } = engaged.overlay.backing
        {
            eprintln!(
                "nightjar: kms: overlay plane refused GPU DMA-BUF ({} modifier {modifier:#x}); falling back to GPU dirty-rect upload",
                plan::fourcc_name(format)
            );
            let dumb = match Self::alloc_dumb_overlay(card, w, h) {
                Ok(backing) => backing,
                Err(why) => {
                    Self::release(card, engaged);
                    return Err(why);
                }
            };
            if let OverlayBacking::GpuDmabuf { fbs: old_fbs, .. } =
                std::mem::replace(&mut engaged.overlay.backing, dumb)
            {
                for old_fb in old_fbs {
                    card.remove_fb(old_fb);
                }
            }
            (chosen, tried) = Self::test_layouts(
                card,
                &mut engaged,
                &self.output,
                &self.wishes,
                &layouts,
                mode_blob,
                (w, h),
            );
        }
        let Some(chosen) = chosen else {
            Self::release(card, engaged);
            return Err(format!(
                "the card refused every layout: {}",
                tried.join(", ")
            ));
        };
        engaged.overlay.plane = chosen.overlay.unwrap_or(0);
        engaged.layout = chosen;
        // The commit that takes the display with the first picture; the overlay plane stays down
        // until something shows. Only this commit's changes are put back at the end.
        engaged.restore.clear();
        let committed = match Self::engage_sets(
            card,
            &mut engaged,
            &self.output,
            &self.wishes,
            mode_blob,
            false,
        ) {
            Ok((sets, hdr_blob)) => {
                // `engage_sets` populates `engaged.restore` with `HDR_OUTPUT_METADATA`'s raw
                // pre-stream blob ID, so clone it NOW before `card.commit` can free the old blob.
                let _ = Self::clone_hdr_restore_blob(
                    card,
                    self.output.connector_id,
                    &engaged.snapshot.connector,
                    &mut engaged.restore,
                    &mut engaged.blobs,
                );
                match card.commit(&sets, drm::ATOMIC_ALLOW_MODESET) {
                    Ok(()) => {
                        engaged.hdr_blob = hdr_blob;
                        Ok(())
                    }
                    Err(e) => {
                        if let Some(blob) = hdr_blob {
                            card.destroy_blob(blob);
                        }
                        Err(format!("the card refused the stream's first commit: {e}"))
                    }
                }
            }
            Err(e) => Err(e),
        };
        if let Err(why) = committed {
            Self::release(card, engaged);
            return Err(why);
        }
        engaged.shown_fb = engaged.next_fb;
        engaged.shown_rect = Some(engaged.rect);
        engaged.props_dirty = false;
        // The mode goes back as a blob of its own: the one the CRTC had may be gone by then.
        if mode_blob.is_some() {
            let mode_prop = engaged
                .snapshot
                .crtc
                .get("MODE_ID")
                .map(|(info, _)| info.id);
            match (mode_prop, card.mode_blob(&original_mode)) {
                (Some(prop), Ok(blob)) => {
                    engaged.blobs.push(blob);
                    for entry in engaged
                        .restore
                        .iter_mut()
                        .filter(|(o, p, _)| *o == self.output.crtc_id && *p == prop)
                    {
                        entry.2 = u64::from(blob);
                    }
                }
                (Some(prop), Err(e)) => {
                    eprintln!(
                        "nightjar: kms: the display mode to go back to cannot be made ({e}); omitting stale MODE_ID from restore"
                    );
                    engaged
                        .restore
                        .retain(|(o, p, _)| !(*o == self.output.crtc_id && *p == prop));
                }
                (None, Err(e)) => eprintln!(
                    "nightjar: kms: the display mode to go back to cannot be made ({e}); the old one is asked for"
                ),
                (None, Ok(blob)) => card.destroy_blob(blob),
            }
        }
        eprintln!(
            "nightjar: kms: the stream shows on plane {}{}, the overlay on plane {} ({}), {} {}; HDR {}, VRR {}",
            engaged.layout.video,
            engaged
                .layout
                .background
                .map_or(String::new(), |b| format!(" over a black plane {b}")),
            engaged.overlay.plane,
            engaged.overlay.description(self.overlay_canvas.is_gpu()),
            plan::fourcc_name(engaged.format.0),
            if engaged.format.1 == plan::MOD_INVALID {
                "implicit".to_owned()
            } else {
                format!("modifier {:#x}", engaged.format.1)
            },
            if hdr.is_some() { "on" } else { "off" },
            match (self.wishes.vrr, engaged.vrr_on) {
                (false, _) => "off",
                (true, false) => "asked for, which this display does not take",
                (true, true)
                    if plan::may_tear(self.wishes.tearing, true, self.wishes.tear_free) =>
                    "on, pictures at once (they can tear)",
                (true, true) => "on, whole pictures",
            },
        );
        self.engaged = Some(engaged);
        Ok(())
    }

    fn alloc_dumb_overlay(card: &Card, w: u32, h: u32) -> Result<OverlayBacking, String> {
        let mut buffers = Vec::with_capacity(2);
        for _ in 0..2 {
            match card.dumb_buffer(w, h, plan::ARGB8888) {
                Ok(buffer) => buffers.push(buffer),
                Err(e) => {
                    for buffer in buffers {
                        card.destroy_dumb(buffer);
                    }
                    return Err(format!("no overlay buffers: {e}"));
                }
            }
        }
        Ok(OverlayBacking::Dumb {
            buffers,
            buffer_dirty: [None, None],
        })
    }

    fn test_layouts(
        card: &Card,
        engaged: &mut Engaged,
        output: &plan::Output,
        wishes: &Wishes,
        layouts: &[Layout],
        mode_blob: Option<u32>,
        (w, h): (u32, u32),
    ) -> (Option<Layout>, Vec<String>) {
        let mut tried = Vec::new();
        let card_mods = card.modifiers();
        for candidate in layouts {
            let overlay_id = candidate.overlay.unwrap_or(0);
            if let OverlayBacking::GpuDmabuf {
                format, modifier, ..
            } = engaged.overlay.backing
            {
                let takes = engaged
                    .snapshot
                    .planes
                    .iter()
                    .find(|(p, _)| p.id == overlay_id)
                    .is_some_and(|(p, _)| {
                        plane_supports_gpu_overlay(p, format, modifier, card_mods)
                    });
                if !takes {
                    tried.push(format!(
                        "picture on plane {} (overlay plane {overlay_id} does not advertise {} modifier {modifier:#x})",
                        candidate.video,
                        plan::fourcc_name(format)
                    ));
                    continue;
                }
            }
            if candidate.background.is_some() && engaged.background.is_none() {
                match card.dumb_buffer(w, h, plan::XRGB8888) {
                    Ok(buffer) => engaged.background = Some(buffer),
                    Err(e) => {
                        tried.push(format!(
                            "picture on plane {} (no black background: {e})",
                            candidate.video
                        ));
                        continue;
                    }
                }
            }
            engaged.layout = candidate.clone();
            engaged.overlay.plane = overlay_id;
            // Tested with the overlay up, so showing it later fits the card's limits too.
            let tested = match Self::engage_sets(card, engaged, output, wishes, mode_blob, true) {
                Ok((sets, probe_blob)) => {
                    let result = card
                        .commit(&sets, drm::ATOMIC_TEST_ONLY | drm::ATOMIC_ALLOW_MODESET)
                        .map_err(|e| e.to_string());
                    if let Some(blob) = probe_blob {
                        card.destroy_blob(blob);
                    }
                    result
                }
                Err(e) => Err(e),
            };
            match tested {
                Ok(()) => return (Some(candidate.clone()), tried),
                Err(e) => tried.push(format!("picture on plane {} ({e})", candidate.video)),
            }
        }
        (None, tried)
    }

    fn props_of(engaged: &Engaged, object: Object) -> Option<&Props> {
        match object {
            Object::Connector => Some(&engaged.snapshot.connector),
            Object::Crtc => Some(&engaged.snapshot.crtc),
            Object::Plane(id) => engaged
                .snapshot
                .planes
                .iter()
                .find(|(p, _)| p.id == id)
                .map(|(_, props)| props),
        }
    }

    fn object_id(output: &plan::Output, object: Object) -> u32 {
        match object {
            Object::Connector => output.connector_id,
            Object::Crtc => output.crtc_id,
            Object::Plane(id) => id,
        }
    }

    /// Appends `name` = `value` on `object` to `sets`, noting the value it had for the restore.
    /// A property the object lacks is left out.
    pub(super) fn put(
        engaged: &mut Engaged,
        output: &plan::Output,
        sets: &mut Vec<(u32, u32, u64)>,
        object: Object,
        name: &str,
        value: u64,
    ) {
        let Some(props) = Self::props_of(engaged, object) else {
            return;
        };
        let Some((info, before)) = props.get(name).map(|(info, v)| (info.id, *v)) else {
            return;
        };
        let id = Self::object_id(output, object);
        if !engaged
            .restore
            .iter()
            .any(|(o, p, _)| *o == id && *p == info)
        {
            engaged.restore.push((id, info, before));
        }
        sets.retain(|(o, p, _)| !(*o == id && *p == info));
        sets.push((id, info, value));
    }

    pub(super) fn put_plane(
        engaged: &mut Engaged,
        output: &plan::Output,
        sets: &mut Vec<(u32, u32, u64)>,
        plane: u32,
        fb: u32,
        rect: Option<plan::PlaneRect>,
    ) {
        let object = Object::Plane(plane);
        match rect {
            Some(r) => {
                Self::put(engaged, output, sets, object, "FB_ID", u64::from(fb));
                Self::put(
                    engaged,
                    output,
                    sets,
                    object,
                    "CRTC_ID",
                    u64::from(output.crtc_id),
                );
                Self::put(
                    engaged,
                    output,
                    sets,
                    object,
                    "SRC_X",
                    u64::from(r.src_x) << 16,
                );
                Self::put(
                    engaged,
                    output,
                    sets,
                    object,
                    "SRC_Y",
                    u64::from(r.src_y) << 16,
                );
                Self::put(
                    engaged,
                    output,
                    sets,
                    object,
                    "SRC_W",
                    u64::from(r.src_w) << 16,
                );
                Self::put(
                    engaged,
                    output,
                    sets,
                    object,
                    "SRC_H",
                    u64::from(r.src_h) << 16,
                );
                Self::put(
                    engaged,
                    output,
                    sets,
                    object,
                    "CRTC_X",
                    i64::from(r.crtc_x) as u64,
                );
                Self::put(
                    engaged,
                    output,
                    sets,
                    object,
                    "CRTC_Y",
                    i64::from(r.crtc_y) as u64,
                );
                Self::put(engaged, output, sets, object, "CRTC_W", u64::from(r.crtc_w));
                Self::put(engaged, output, sets, object, "CRTC_H", u64::from(r.crtc_h));
            }
            None => {
                Self::put(engaged, output, sets, object, "FB_ID", 0);
                Self::put(engaged, output, sets, object, "CRTC_ID", 0);
            }
        }
    }

    /// The stream's properties (`plan::stream_properties`) as sets, returning any newly created
    /// `HDR_OUTPUT_METADATA` blob for the caller to retain on commit or destroy immediately.
    pub(super) fn stream_sets(
        card: &Card,
        engaged: &mut Engaged,
        output: &plan::Output,
        wishes: &Wishes,
        sets: &mut Vec<(u32, u32, u64)>,
    ) -> Result<Option<u32>, String> {
        let caps = caps_of(&engaged.snapshot.connector, &engaged.snapshot.crtc);
        let color_props = engaged
            .snapshot
            .planes
            .iter()
            .any(|(p, _)| p.id == engaged.layout.video && p.color_props);
        let stream = plan::Stream {
            ten_bit: engaged.format.0 == plan::P010,
            hdr: engaged.hdr,
            vrr: wishes.vrr,
            color_space: engaged.color.0,
            color_range: engaged.color.1,
        };
        let mut hdr_blob = None;
        for set in plan::stream_properties(&caps, &stream, engaged.layout.video, color_props) {
            let value = match &set.value {
                Value::Number(n) => *n,
                Value::Enum(name) => match Self::props_of(engaged, set.object)
                    .and_then(|p| p.enum_value(set.name, name))
                {
                    Some(v) => v,
                    None => continue,
                },
                Value::HdrBlob(None) => 0,
                Value::HdrBlob(Some(bytes)) => {
                    let blob = card.create_blob(bytes).map_err(|e| {
                        if let Some(prev) = hdr_blob.take() {
                            card.destroy_blob(prev);
                        }
                        format!("the HDR metadata cannot be made: {e}")
                    })?;
                    if let Some(prev) = hdr_blob.replace(blob) {
                        card.destroy_blob(prev);
                    }
                    u64::from(blob)
                }
            };
            Self::put(engaged, output, sets, set.object, set.name, value);
        }
        Ok(hdr_blob)
    }

    /// Clones a non-zero pre-commit `HDR_OUTPUT_METADATA` blob into an owned blob before the
    /// engaging atomic commit frees the original kernel blob ID; if cloning fails, removes the
    /// stale ID from `restore` so restoring never fails with `ENOENT`.
    pub(crate) fn clone_hdr_restore_blob(
        card: &drm::Card,
        connector_id: u32,
        connector_props: &drm::Props,
        restore: &mut Vec<(u32, u32, u64)>,
        owned_blobs: &mut Vec<u32>,
    ) -> Option<u32> {
        let (hdr_prop, before) = connector_props
            .get("HDR_OUTPUT_METADATA")
            .map(|(info, v)| (info.id, *v))?;
        if before == 0
            || !restore
                .iter()
                .any(|(o, p, _)| *o == connector_id && *p == hdr_prop)
        {
            return None;
        }
        let cloned = u32::try_from(before)
            .ok()
            .and_then(|id| card.blob(id).ok())
            .and_then(|bytes| card.create_blob(&bytes).ok());
        match cloned {
            Some(blob) => {
                owned_blobs.push(blob);
                for entry in restore
                    .iter_mut()
                    .filter(|(o, p, _)| *o == connector_id && *p == hdr_prop)
                {
                    entry.2 = u64::from(blob);
                }
                Some(blob)
            }
            None => {
                eprintln!(
                    "nightjar: kms: previous HDR_OUTPUT_METADATA blob {before} could not be cloned; omitting from atomic restore"
                );
                restore.retain(|(o, p, _)| !(*o == connector_id && *p == hdr_prop));
                None
            }
        }
    }

    /// The engaging commit: mode, stream properties, zpos, the picture plane with the first
    /// picture, the black background, the overlay (`overlay_up` for the test, else down), and
    /// every other plane on the CRTC down.
    fn engage_sets(
        card: &Card,
        engaged: &mut Engaged,
        output: &plan::Output,
        wishes: &Wishes,
        mode_blob: Option<u32>,
        overlay_up: bool,
    ) -> Result<(AtomicSets, Option<u32>), String> {
        let mut sets = Vec::new();
        if let Some(blob) = mode_blob {
            Self::put(
                engaged,
                output,
                &mut sets,
                Object::Crtc,
                "MODE_ID",
                u64::from(blob),
            );
            Self::put(engaged, output, &mut sets, Object::Crtc, "ACTIVE", 1);
            Self::put(
                engaged,
                output,
                &mut sets,
                Object::Connector,
                "CRTC_ID",
                u64::from(output.crtc_id),
            );
        }
        let hdr_blob = Self::stream_sets(card, engaged, output, wishes, &mut sets)?;
        for (plane, z) in engaged.layout.zpos.clone() {
            Self::put(engaged, output, &mut sets, Object::Plane(plane), "zpos", z);
        }
        let full = Self::full_rect(engaged);
        let (video, rect, fb) = (engaged.layout.video, engaged.rect, engaged.next_fb);
        Self::put_plane(engaged, output, &mut sets, video, fb, Some(rect));
        if let (Some(plane), Some(fb)) = (
            engaged.layout.background,
            engaged.background.as_ref().map(|b| b.fb),
        ) {
            Self::put_plane(engaged, output, &mut sets, plane, fb, Some(full));
        }
        let overlay = engaged.overlay.plane;
        let overlay_fb = engaged.overlay.fb_id(0);
        Self::put_plane(
            engaged,
            output,
            &mut sets,
            overlay,
            overlay_fb,
            overlay_up.then_some(full),
        );
        let ours = [Some(video), engaged.layout.background, Some(overlay)];
        let others: Vec<u32> = engaged
            .snapshot
            .planes
            .iter()
            .filter(|(p, _)| {
                p.crtc_id == output.crtc_id
                    && p.kind != plan::PlaneKind::Cursor
                    && !ours.contains(&Some(p.id))
            })
            .map(|(p, _)| p.id)
            .collect();
        for plane in others {
            Self::put_plane(engaged, output, &mut sets, plane, 0, None);
        }
        Ok((sets, hdr_blob))
    }

    /// The whole CRTC, for the background and the overlay.
    pub(super) fn full_rect(engaged: &Engaged) -> plan::PlaneRect {
        let (w, h) = (
            u32::from(engaged.snapshot.mode.hdisplay),
            u32::from(engaged.snapshot.mode.vdisplay),
        );
        plan::PlaneRect {
            src_x: 0,
            src_y: 0,
            src_w: w,
            src_h: h,
            crtc_x: 0,
            crtc_y: 0,
            crtc_w: w,
            crtc_h: h,
        }
    }
}

/// Replaces `active` with `pending` after an atomic commit succeeds and returns any superseded
/// `HDR_OUTPUT_METADATA` blob ID to destroy.
pub(super) fn retire_hdr_blob(active: &mut Option<u32>, pending: Option<u32>) -> Option<u32> {
    std::mem::replace(active, pending).filter(|id| Some(*id) != pending)
}
