//! Bounded synchronous oneVPL encoder session and bitstream extraction.

use super::{
    config::{
        self, ERR_DEVICE_LOST, ERR_GPU_HANG, ERR_MORE_DATA, ERR_NOT_ENOUGH_BUFFER, ExtBuffers, OK,
        WRN_DEVICE_BUSY, WRN_IN_EXECUTION, WRN_PARTIAL_ACCELERATION, mfx_error, status_name,
    },
    runtime::{LEGACY_MEMTYPE_API_MINOR, Runtime, candidate_paths},
    surface::AlignedBuffer,
};
use crate::capture::Device;
use anyhow::{Context, Result, bail, ensure};
use butterpollo_media_policy::rtsp::Negotiated;
use butterpollo_win_abi::qsv::*;
use std::{
    mem::zeroed,
    ptr,
    time::{Duration, Instant},
};
use windows::{
    Win32::Graphics::Dxgi::{DXGI_ERROR_DEVICE_HUNG, DXGI_ERROR_DEVICE_REMOVED},
    core::Interface,
};

/// A frame may wait at most this long for oneVPL to complete it.
const SYNC_TIMEOUT: Duration = Duration::from_secs(2);
/// How long EncodeFrameAsync may answer MFX_WRN_DEVICE_BUSY before failing.
const BUSY_TIMEOUT: Duration = Duration::from_millis(500);
/// High-resolution wait between MFX_WRN_DEVICE_BUSY retries.
const BUSY_BACKOFF: Duration = Duration::from_micros(500);
/// Bounded output bitstream buffer sizes.
const MIN_BITSTREAM_BYTES: usize = 2 * 1024 * 1024;
const MAX_INITIAL_BITSTREAM_BYTES: usize = 8 * 1024 * 1024;
const MIN_BITSTREAM_LIMIT: usize = 4 * 1024 * 1024;
const MAX_BITSTREAM_BYTES: usize = 64 * 1024 * 1024;

/// The driver writes into these descriptors asynchronously. Their addresses
/// and backing allocations must survive failed waits through MFXClose.
struct Submission {
    ctrl: mfxEncodeCtrl,
    output: mfxBitstream,
}

/// A completed encoder output and its submission metadata.
pub(super) struct RawFrame {
    pub(super) bytes: Vec<u8>,
    pub(super) idr: bool,
    pub(super) started: Instant,
    pub(super) presentation: Instant,
    pub(super) ready_at: Instant,
}

pub(super) struct Session {
    api: Runtime,
    raw: mfxSession,
    initialized: bool,
    coded: Negotiated,
    stream_preset: &'static str,
    coding1_enabled: bool,
    coding2_enabled: bool,
    coding3_enabled: bool,
    reset_supported: Option<bool>,
    /// A rate change had to close and open the encoder again.
    reopened: bool,
    bitstream: AlignedBuffer,
    bitstream_limit: usize,
    base_param: mfxVideoParam,
    applied_bitrate_kbps: u32,
    bitrate_changed_at: Instant,
    frame_index: u64,
    last_idr_frame: u64,
    force_idr: bool,
    submission: Box<Submission>,
    busy_timer: crate::timing::Timer,
    in_flight: bool,
    last_submitted: Option<Instant>,
    last_status: Option<mfxStatus>,
    lost: Option<crate::device_loss::DeviceLost>,
    api_version: (u16, u16),
    runtime_path: std::path::PathBuf,
}

impl Session {
    pub(super) fn open(
        coded: &Negotiated,
        bitrate_kbps: u32,
        device: &Device,
        stream_preset: &'static str,
    ) -> Result<Self> {
        let adapter = super::adapter::Adapter::resolve(device)?;
        let candidates = candidate_paths(&adapter)?;
        if candidates.is_empty() {
            bail!(
                "no Intel Quick Sync runtime was found in Windows\\System32 or the Intel driver store (looked for libmfx64-gen.dll and libmfxhw64.dll); install or update the Intel graphics driver"
            );
        }
        let mut errors = Vec::new();
        for path in candidates {
            match Self::open_path(
                &path,
                coded,
                bitrate_kbps,
                device,
                adapter.index,
                stream_preset,
            ) {
                Ok(session) => return Ok(session),
                Err(error) => {
                    tracing::debug!(
                        runtime = %path.display(),
                        error = %format!("{error:#}"),
                        "Intel Quick Sync runtime candidate unavailable"
                    );
                    errors.push(format!("{}: {error:#}", path.display()));
                }
            }
        }
        bail!(
            "no usable Intel Quick Sync runtime could be opened ({})",
            errors.join("; ")
        );
    }

    fn open_path(
        path: &std::path::Path,
        coded: &Negotiated,
        bitrate_kbps: u32,
        device: &Device,
        index: u32,
        stream_preset: &'static str,
    ) -> Result<Self> {
        let mut session = Self::start(Runtime::load(path)?, path, index, coded)?;
        session.stream_preset = stream_preset;
        session.verify_runtime(device)?;
        session.configure(coded, bitrate_kbps)?;
        tracing::debug!(
            runtime = %session.runtime_path.display(),
            api_major = session.api_version.0,
            api_minor = session.api_version.1,
            "Intel Quick Sync session opened"
        );
        Ok(session)
    }

    fn start(api: Runtime, path: &std::path::Path, index: u32, coded: &Negotiated) -> Result<Self> {
        let bitstream = AlignedBuffer::new_zeroed(MIN_BITSTREAM_BYTES)?;
        let busy_timer = crate::timing::Timer::new()?;
        let (raw, api_version) = api.create_session(index)?;
        Ok(Self {
            api,
            raw,
            initialized: false,
            coded: coded.clone(),
            stream_preset: "balanced",
            coding1_enabled: true,
            coding2_enabled: true,
            coding3_enabled: api_version.0 == 2,
            reset_supported: None,
            reopened: false,
            bitstream,
            bitstream_limit: MAX_BITSTREAM_BYTES,
            base_param: unsafe {
                // SAFETY: plain C parameter structure zeroed before configure fills it from
                // Query/Init.
                zeroed()
            },
            applied_bitrate_kbps: 0,
            bitrate_changed_at: Instant::now(),
            frame_index: 0,
            last_idr_frame: 0,
            force_idr: true,
            // SAFETY: both C descriptors consist of plain numeric values, unions
            // and nullable pointers. Reserved fields must start at zero.
            submission: Box::new(unsafe { zeroed() }),
            busy_timer,
            in_flight: false,
            last_submitted: None,
            last_status: None,
            lost: None,
            api_version,
            runtime_path: path.to_path_buf(),
        })
    }

    fn verify_runtime(&mut self, device: &Device) -> Result<()> {
        let implementation = self.api.implementation(self.raw)?;
        let base = implementation & 0xff;
        if base == MFX_IMPL_SOFTWARE as mfxIMPL
            || base == MFX_IMPL_AUTO as mfxIMPL
            || base == MFX_IMPL_AUTO_ANY as mfxIMPL
            || base == MFX_IMPL_UNSUPPORTED as mfxIMPL
        {
            bail!(
                "Intel Quick Sync selected a software or unspecified implementation (MFXQueryIMPL={implementation:#x}); hardware encoding is required"
            );
        }
        let via = implementation & 0xff00;
        if via != 0 && via != MFX_IMPL_VIA_D3D11 as mfxIMPL && via != MFX_IMPL_VIA_ANY as mfxIMPL {
            bail!(
                "Intel Quick Sync is not using D3D11 (MFXQueryIMPL={implementation:#x}); hardware encoding on the capture device is required"
            );
        }
        // The caller already checked the adapter vendor; binding the D3D11
        // device here makes the driver use exactly that capture GPU.
        self.api
            .set_device(self.raw, device.device.as_raw())
            .context("binding the Intel Quick Sync session to the capture D3D11 device")?;
        Ok(())
    }

    pub(super) fn uses_vpl(&self) -> bool {
        self.api_version.0 == 2
    }

    /// Whether this runtime supports `mfxFrameData::MemType` (introduced in Media SDK 1.19;
    /// reserved and must remain zero on Media SDK 1.13–1.18). Also used as the conservative
    /// minimum API gate for 10-bit P010 encoding.
    pub(super) fn supports_mem_type(&self) -> bool {
        self.api_version.0 == 2
            || (self.api_version.0 == 1 && self.api_version.1 >= LEGACY_MEMTYPE_API_MINOR)
    }

    pub(super) fn supports_p010(&self) -> bool {
        self.supports_mem_type()
    }

    fn configure(&mut self, coded: &Negotiated, bitrate_kbps: u32) -> Result<()> {
        ensure!(
            coded.codec != 2 || self.uses_vpl(),
            "AV1 encoding requires Intel VPL 2.x"
        );
        ensure!(
            !coded.ten_bit() || self.supports_p010(),
            "10-bit Quick Sync encoding requires Intel Media SDK 1.{LEGACY_MEMTYPE_API_MINOR} or VPL 2.x (this driver provides {}.{})",
            self.api_version.0,
            self.api_version.1
        );
        let mut ext = Box::new(ExtBuffers::new(coded));
        let mut requested = Box::new(ExtBuffers::new(coded));
        let mut param = config::video_param(coded, bitrate_kbps, self.stream_preset)?;
        let mut coding1 = self.coding1_enabled;
        let mut coding2 = self.coding2_enabled;
        let mut coding3 = self.coding3_enabled;
        let (mut ptrs, ext_count, mut query_out) = loop {
            let (mut ptrs, ext_count) = ext.pointers(coded.codec, coding1, coding2, coding3, false);
            param.ExtParam = ptrs.as_mut_ptr();
            param.NumExtParam = ext_count;

            let mut query_in = param;
            // Query may both read and update codec-specific options. Keep distinct
            // buffer lists so a write cannot change a subsequent input read.
            let (mut input_ptrs, _) =
                requested.pointers(coded.codec, coding1, coding2, coding3, false);
            query_in.ExtParam = input_ptrs.as_mut_ptr();
            let mut query_out = param;
            // SAFETY: `query_in` and `query_out` are live, initialized mfxVideoParam structures
            // whose extended buffers and pointer arrays live for the entire call.
            let status =
                unsafe { (self.api.encode_query)(self.raw, &mut query_in, &mut query_out) };
            if coded.codec == 2 && coding3 && ext_buffer_refused(status) {
                tracing::debug!(
                    status = %status_name(status),
                    "Intel Quick Sync AV1 rejected mfxExtCodingOption3; retrying without it"
                );
                coding3 = false;
                self.coding3_enabled = false;
                *ext = ExtBuffers::new(coded);
                *requested = ExtBuffers::new(coded);
                param = config::video_param(coded, bitrate_kbps, self.stream_preset)?;
                continue;
            }
            if !self.uses_vpl() && coded.codec != 2 && ext_buffer_refused(status) {
                if coding2 {
                    tracing::debug!(
                        status = %status_name(status),
                        "legacy Intel Media SDK rejected mfxExtCodingOption2; retrying without it"
                    );
                    coding2 = false;
                    self.coding2_enabled = false;
                    *ext = ExtBuffers::new(coded);
                    *requested = ExtBuffers::new(coded);
                    param = config::video_param(coded, bitrate_kbps, self.stream_preset)?;
                    continue;
                }
                if coding1 {
                    tracing::debug!(
                        status = %status_name(status),
                        "legacy Intel Media SDK rejected mfxExtCodingOption; retrying without it"
                    );
                    coding1 = false;
                    self.coding1_enabled = false;
                    *ext = ExtBuffers::new(coded);
                    *requested = ExtBuffers::new(coded);
                    param = config::video_param(coded, bitrate_kbps, self.stream_preset)?;
                    continue;
                }
            }
            self.check_status(status, "MFXVideoENCODE_Query")?;
            break (ptrs, ext_count, query_out);
        };
        query_out.ExtParam = ptrs.as_mut_ptr();
        query_out.NumExtParam = ext_count;
        config::validate_param(&query_out, coded, bitrate_kbps, self.stream_preset)?;

        let mut request: mfxFrameAllocRequest = unsafe {
            // SAFETY: plain C struct; zeroing initializes reserved fields before QueryIOSurf
            // writes the request.
            zeroed()
        };
        // SAFETY: `query_out` is initialized and `request` is a live out-structure.
        let status = unsafe { (self.api.query_io)(self.raw, &mut query_out, &mut request) };
        self.check_status(status, "MFXVideoENCODE_QueryIOSurf")?;
        tracing::debug!(
            frame_type = %format!("{:#x}", request.Type),
            suggested = request.NumFrameSuggested,
            "Intel Quick Sync input surface request"
        );
        param = query_out;
        param.ExtParam = ptrs.as_mut_ptr();
        param.NumExtParam = ext_count;
        // SAFETY: `param` is live and initialized; Init is called once before any frame.
        let status = unsafe { (self.api.encode_init)(self.raw, &mut param) };
        self.check_status(status, "MFXVideoENCODE_Init")?;
        self.initialized = true;

        let applied = self.working_parameters()?;
        self.accept_parameters(applied, bitrate_kbps)
    }

    /// Init and Reset take input parameters. Only GetVideoParam describes
    /// what the driver actually applied, including corrections on warnings.
    fn working_parameters(&mut self) -> Result<mfxVideoParam> {
        // SAFETY: zeroed C output descriptor. We only need the base encoding
        // fields, so no optional extension buffers are requested.
        let mut applied = unsafe { zeroed() };
        // SAFETY: the encoder is initialized and applied is live for this call.
        let status = unsafe { (self.api.get_video_param)(self.raw, &mut applied) };
        self.check_status(status, "MFXVideoENCODE_GetVideoParam")?;
        applied.ExtParam = ptr::null_mut();
        applied.NumExtParam = 0;
        Ok(applied)
    }

    fn accept_parameters(&mut self, applied: mfxVideoParam, bitrate_kbps: u32) -> Result<()> {
        let target =
            config::validate_param(&applied, &self.coded, bitrate_kbps, self.stream_preset)?;
        // SAFETY: GetVideoParam initialized the active `mfx` union member.
        let applied_mfx = unsafe { applied.__bindgen_anon_1.mfx };
        // SAFETY: `applied_mfx` came from GetVideoParam with its encoding union initialized.
        let applied_enc = unsafe { applied_mfx.__bindgen_anon_1.__bindgen_anon_1 };
        let multiplier = u64::from(applied_mfx.BRCParamMultiplier.max(1));
        let derived = u64::from(applied_enc.BufferSizeInKB)
            .saturating_mul(multiplier)
            .saturating_mul(1024)
            .min(MAX_BITSTREAM_BYTES as u64) as usize;
        self.bitstream_limit = derived.clamp(MIN_BITSTREAM_LIMIT, MAX_BITSTREAM_BYTES);
        let initial = derived.clamp(
            MIN_BITSTREAM_BYTES,
            MAX_INITIAL_BITSTREAM_BYTES.min(self.bitstream_limit),
        );
        if initial > self.bitstream.len() {
            self.bitstream = AlignedBuffer::new_zeroed(initial)?;
        }
        self.base_param = applied;
        self.applied_bitrate_kbps = target;
        self.bitrate_changed_at = Instant::now();
        self.force_idr = true;
        Ok(())
    }

    fn check_status(&mut self, status: mfxStatus, operation: &'static str) -> Result<()> {
        self.last_status = Some(status);
        if status == WRN_PARTIAL_ACCELERATION {
            bail!(
                "Intel Quick Sync {operation} refused software/partial acceleration (MFX_WRN_PARTIAL_ACCELERATION); hardware encoding is unavailable on this GPU or driver"
            );
        }
        // Parameter corrections are accepted only after validating the result.
        if status != OK && status != mfxStatus_MFX_WRN_INCOMPATIBLE_VIDEO_PARAM {
            self.note_status(status);
            return Err(mfx_error(status, operation));
        }
        Ok(())
    }

    fn note_status(&mut self, status: mfxStatus) {
        if status == ERR_DEVICE_LOST || status == ERR_GPU_HANG {
            let code = if status == ERR_GPU_HANG {
                DXGI_ERROR_DEVICE_HUNG
            } else {
                DXGI_ERROR_DEVICE_REMOVED
            };
            self.lost = Some(crate::device_loss::DeviceLost(code.0));
        }
    }

    fn make_bitstream(&mut self) -> mfxBitstream {
        let mut bs: mfxBitstream = unsafe {
            // SAFETY: plain C bitstream structure; zeroing initializes its reserved union before
            // the buffer fields are set.
            zeroed()
        };
        bs.Data = self.bitstream.as_mut_ptr();
        bs.DataOffset = 0;
        bs.DataLength = 0;
        bs.MaxLength = self.bitstream.len().min(u32::MAX as usize) as u32;
        bs
    }

    fn grow_bitstream(&mut self) -> Result<()> {
        let current = self.bitstream.len();
        if current >= self.bitstream_limit {
            bail!(
                "Intel Quick Sync bitstream exceeded the bounded {} MiB buffer",
                self.bitstream_limit / (1024 * 1024)
            );
        }
        let next = current
            .saturating_mul(2)
            .max(current.saturating_add(1024 * 1024))
            .min(self.bitstream_limit);
        self.bitstream = AlignedBuffer::new_zeroed(next)?;
        Ok(())
    }

    fn wait_sync(&mut self, syncp: mfxSyncPoint, deadline: Instant) -> Result<()> {
        loop {
            let now = Instant::now();
            if now >= deadline {
                bail!("Intel Quick Sync did not finish the frame within the bounded wait");
            }
            let remaining = deadline.saturating_duration_since(now);
            let wait_ms = remaining.as_millis().clamp(1, u32::MAX as u128) as u32;
            // SAFETY: `syncp` is the live sync point returned by EncodeFrameAsync for this
            // session, and the runtime may still be executing it.
            let status = unsafe { (self.api.sync)(self.raw, syncp, wait_ms) };
            self.last_status = Some(status);
            match status {
                OK => return Ok(()),
                WRN_IN_EXECUTION => continue,
                status => {
                    self.note_status(status);
                    return Err(mfx_error(status, "MFXVideoCORE_SyncOperation"));
                }
            }
        }
    }

    /// A failed submission or sync poisons the session until it is closed.
    /// Check before touching any surface an asynchronous call could still own.
    pub(super) fn ready(&self) -> Result<()> {
        ensure!(
            self.initialized && self.applied_bitrate_kbps != 0 && !self.in_flight,
            "Intel Quick Sync needs a new session after an incomplete frame"
        );
        Ok(())
    }

    /// The caller keeps this surface and both planes alive through session close.
    pub(super) fn submit(
        &mut self,
        slot: &mut super::surface::SurfaceSlot,
        idr: bool,
        presentation: Instant,
        started: Instant,
        headroom: usize,
    ) -> Result<RawFrame> {
        self.ready()?;
        let frame = self.frame_index;
        let rollover_idr = self.coded.codec == 1
            && frame.saturating_sub(self.last_idr_frame)
                >= butterpollo_media_policy::ltr::HEVC_POC_ROLLOVER_FRAMES;
        if rollover_idr && !idr && !self.force_idr {
            tracing::info!(
                frame,
                last_idr_frame = self.last_idr_frame,
                "forcing HEVC keyframe rollover before 2^15 picture order count"
            );
        }
        let effective_idr = idr || self.force_idr || frame == 0 || rollover_idr;
        // A successful rate change can normalize the frame-rate fraction.
        // Refresh the descriptor only after the driver released this slot.
        ensure!(
            slot.unlocked(),
            "Intel Quick Sync input surface is still locked"
        );
        slot.surface.Info = self.frame_info();
        slot.surface.Data.TimeStamp = self.timestamp();
        slot.surface.Data.Corrupted = 0;
        let surface = slot.as_mut_ptr();
        self.in_flight = true;
        self.submission.ctrl.FrameType = if effective_idr {
            (MFX_FRAMETYPE_I | MFX_FRAMETYPE_IDR | MFX_FRAMETYPE_REF) as u16
        } else {
            0
        };
        let busy_deadline = Instant::now() + BUSY_TIMEOUT;
        let syncp = loop {
            self.submission.output = self.make_bitstream();
            let mut syncp: mfxSyncPoint = ptr::null_mut();
            let ctrl = if effective_idr {
                &raw mut self.submission.ctrl
            } else {
                ptr::null_mut()
            };
            // SAFETY: AsyncDepth is one. The boxed descriptors, surface and
            // allocations are retained until completion or session teardown.
            let status = unsafe {
                (self.api.encode_frame)(
                    self.raw,
                    ctrl,
                    surface,
                    &mut self.submission.output,
                    &mut syncp,
                )
            };
            self.last_status = Some(status);
            if status == ERR_NOT_ENOUGH_BUFFER {
                self.grow_bitstream()?;
                continue;
            }
            if status == WRN_DEVICE_BUSY {
                if Instant::now() >= busy_deadline {
                    bail!(
                        "Intel Quick Sync device stayed busy for {} ms",
                        BUSY_TIMEOUT.as_millis()
                    );
                }
                self.busy_timer
                    .until((Instant::now() + BUSY_BACKOFF).min(busy_deadline));
                continue;
            }
            // The stream and codec probes need an immediate output for every
            // input. Do not lose frames or silently accumulate a delayed GOP.
            ensure!(
                status != ERR_MORE_DATA,
                "Intel Quick Sync buffered a frame despite low-delay settings. This driver cannot stream this mode synchronously"
            );
            if status != OK {
                self.note_status(status);
                return Err(mfx_error(status, "MFXVideoENCODE_EncodeFrameAsync"));
            }
            ensure!(!syncp.is_null(), "Intel Quick Sync returned no sync point");
            break syncp;
        };

        self.last_submitted = Some(Instant::now());
        self.wait_sync(syncp, Instant::now() + SYNC_TIMEOUT)?;
        let ready_at = Instant::now();
        let bs = &self.submission.output;
        let start = bs.DataOffset as usize;
        let length = bs.DataLength as usize;
        let capacity = bs.MaxLength as usize;
        ensure!(
            bs.Data == self.bitstream.as_mut_ptr()
                && capacity <= self.bitstream.len()
                && start <= capacity
                && length <= capacity - start,
            "Intel Quick Sync returned an invalid bitstream buffer"
        );
        ensure!(length > 0, "Intel Quick Sync returned an empty frame");

        // A request alone does not establish a safe decoder entry point for
        // a new viewer. Only use the output flags after synchronization.
        let frame_type = bs.FrameType;
        let idr = frame_type & MFX_FRAMETYPE_IDR as u16 != 0
            || (self.coded.codec == 2 && frame_type & MFX_FRAMETYPE_I as u16 != 0);
        ensure!(
            !idr || frame_type & (MFX_FRAMETYPE_P | MFX_FRAMETYPE_B | MFX_FRAMETYPE_S) as u16 == 0,
            "Intel Quick Sync returned conflicting keyframe flags"
        );
        ensure!(
            !effective_idr || idr,
            "Intel Quick Sync did not confirm the requested keyframe"
        );

        // SAFETY: the completed encode used the original allocation and the
        // checked range lies inside that allocation.
        let bytes = unsafe {
            let data = self.bitstream.as_mut_ptr().add(start);
            let slice = std::slice::from_raw_parts(data, length);
            crate::frame_pool::copy_with_headroom(slice, headroom)
        };
        self.in_flight = false;
        self.force_idr = false;
        if idr {
            self.last_idr_frame = frame;
        }
        self.frame_index = self.frame_index.saturating_add(1);
        Ok(RawFrame {
            bytes,
            idr,
            started,
            presentation,
            ready_at,
        })
    }

    fn timestamp(&self) -> u64 {
        let fps = u64::from(self.coded.fps_millihz().max(1000));
        let ticks = u128::from(self.frame_index) * 90_000_000 / u128::from(fps);
        ticks.min(u128::from(u64::MAX)) as u64
    }

    /// Intel's reset option is optional even when the Reset entry point
    /// exists. Query mode 1 checks support once, on the first rate change.
    fn supports_reset(&mut self) -> Result<bool> {
        if let Some(supported) = self.reset_supported {
            return Ok(supported);
        }
        let mut option = config::reset_option();
        let mut header = &raw mut option.Header;
        // SAFETY: mode 1 requires zeroed fields except CodecId and the
        // extension to be queried.
        let mut out: mfxVideoParam = unsafe { zeroed() };
        out.__bindgen_anon_1.mfx.CodecId = config::codec_id(self.coded.codec)?;
        out.NumExtParam = 1;
        out.ExtParam = &mut header;
        // SAFETY: a null input selects mode 1. The output and its single
        // extension are live for the duration of the synchronous call.
        let status = unsafe { (self.api.encode_query)(self.raw, ptr::null_mut(), &mut out) };
        if !reset_refused(status) {
            self.check_status(status, "MFXVideoENCODE_Query (reset support)")?;
        }
        let supported = status == OK;
        self.reset_supported = Some(supported);
        Ok(supported)
    }

    /// A refused reset can require reallocation. Reopen just the encoder on
    /// the same bound session at the current rate. A host-level rebuild would
    /// start at the launch rate and immediately retry the same failed reset.
    fn reopen_encoder(&mut self, bitrate_kbps: u32) -> Result<()> {
        // SAFETY: change_bitrate verified the initialized encoder has no
        // in-flight work. The caller retains all input slots through Close.
        let status = unsafe { (self.api.encode_close)(self.raw) };
        self.check_status(status, "MFXVideoENCODE_Close (bitrate change)")?;
        self.initialized = false;
        self.reopened = true;
        self.configure(&self.coded.clone(), bitrate_kbps)
    }

    /// Whether bitrate changes keep the encoder open, as far as the driver has
    /// shown: it says it can reset and has refused none, which starts over
    /// with a keyframe.
    pub(super) fn changes_in_place(&mut self) -> bool {
        !self.reopened && self.supports_reset().unwrap_or(false)
    }

    pub(super) fn change_bitrate(&mut self, bitrate_kbps: u32) -> Result<()> {
        self.ready()?;
        if self.at_bitrate(bitrate_kbps) {
            return Ok(());
        }
        let supported = self.supports_reset()?;
        // Never submit with an unverified setup if a reset or reopen fails.
        self.applied_bitrate_kbps = 0;
        if !supported {
            return self.reopen_encoder(bitrate_kbps);
        }
        let mut ext = Box::new(ExtBuffers::new(&self.coded));
        let mut param = config::reset_param(
            &self.base_param,
            &self.coded,
            bitrate_kbps,
            self.stream_preset,
        )?;
        let (mut ptrs, count) = ext.pointers(
            self.coded.codec,
            self.coding1_enabled,
            self.coding2_enabled,
            self.coding3_enabled,
            true,
        );
        param.ExtParam = ptrs.as_mut_ptr();
        param.NumExtParam = count;
        // SAFETY: the initialized component has no in-flight work and all
        // extension buffers remain live across this synchronous call.
        let status = unsafe { (self.api.encode_reset)(self.raw, &mut param) };
        if reset_refused(status) {
            tracing::debug!(status = %status_name(status), "Quick Sync rate change requires reinitialization");
            return self.reopen_encoder(bitrate_kbps);
        }
        self.check_status(status, "MFXVideoENCODE_Reset")?;
        let applied = self.working_parameters()?;
        if let Err(error) = self.accept_parameters(applied, bitrate_kbps) {
            tracing::warn!(%error, "Quick Sync reset changed stream parameters; reinitializing the encoder");
            return self.reopen_encoder(bitrate_kbps);
        }
        Ok(())
    }

    pub(super) fn frame_info(&self) -> mfxFrameInfo {
        // SAFETY: only a validated GetVideoParam result populates base_param.
        unsafe { self.base_param.__bindgen_anon_1.mfx.FrameInfo }
    }

    /// Multiple requests may have the same representable CBR target. Avoid
    /// issuing a new reset every frame for rates above the 16-bit range.
    pub(super) fn at_bitrate(&self, bitrate_kbps: u32) -> bool {
        if bitrate_kbps == self.applied_bitrate_kbps {
            return true;
        }
        let rate = config::rate_fields(bitrate_kbps, self.coded.fps_millihz(), self.stream_preset);
        u32::from(rate.target_kbps) * u32::from(rate.multiplier) == self.applied_bitrate_kbps
    }

    pub(super) fn applied_bitrate(&self) -> u32 {
        self.applied_bitrate_kbps
    }

    pub(super) fn bitrate_changed_at(&self) -> Instant {
        self.bitrate_changed_at
    }

    pub(super) fn frame_index(&self) -> u64 {
        self.frame_index
    }

    pub(super) fn last_submitted(&self) -> Option<Instant> {
        self.last_submitted
    }

    pub(super) fn lost(&self) -> Option<crate::device_loss::DeviceLost> {
        self.lost
    }

    pub(super) fn log_stall(&self) {
        tracing::warn!(
            in_flight = self.in_flight,
            last_status = ?self.last_status.map(status_name),
            last_submitted_ms = ?self.last_submitted.map(|at| at.elapsed().as_millis()),
            frame_index = self.frame_index,
            runtime = %self.runtime_path.display(),
            "Intel Quick Sync stall snapshot"
        );
    }
}

fn ext_buffer_refused(status: mfxStatus) -> bool {
    [
        mfxStatus_MFX_ERR_UNSUPPORTED,
        mfxStatus_MFX_ERR_NOT_IMPLEMENTED,
        mfxStatus_MFX_ERR_INCOMPATIBLE_VIDEO_PARAM,
        mfxStatus_MFX_ERR_INVALID_VIDEO_PARAM,
    ]
    .contains(&status)
}

fn reset_refused(status: mfxStatus) -> bool {
    [
        mfxStatus_MFX_ERR_UNSUPPORTED,
        mfxStatus_MFX_ERR_NOT_IMPLEMENTED,
        mfxStatus_MFX_ERR_INCOMPATIBLE_VIDEO_PARAM,
        mfxStatus_MFX_ERR_INVALID_VIDEO_PARAM,
        mfxStatus_MFX_WRN_VALUE_NOT_CHANGED,
        mfxStatus_MFX_WRN_OUT_OF_RANGE,
    ]
    .contains(&status)
}

impl Drop for Session {
    fn drop(&mut self) {
        if self.raw.is_null() {
            return;
        }
        if self.initialized {
            // SAFETY: `self.raw` is the initialized encoder session owned by this struct; no
            // other thread accesses it.
            let status = unsafe { (self.api.encode_close)(self.raw) };
            if status < 0 {
                tracing::debug!(
                    status = %status_name(status),
                    "Intel Quick Sync MFXVideoENCODE_Close failed"
                );
            }
            self.initialized = false;
        }
        // SAFETY: `self.raw` is the live session created for this struct and is closed exactly
        // once here before the runtime library is unloaded.
        let status = unsafe { (self.api.close)(self.raw) };
        if status < 0 {
            tracing::debug!(status = %status_name(status), "Intel Quick Sync MFXClose failed");
        }
        self.raw = ptr::null_mut();
    }
}

#[cfg(test)]
mod tests;
