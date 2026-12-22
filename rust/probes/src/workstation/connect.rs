//! Bounded diagnostic using the same retained Windows child desktop as Work.
//! Only this test process has a hard exit deadline for a blocked sign-in.
//! ActiveX port and license notice live in win-io workstation/desktop.rs.

use super::{ConnectionCheck, link::SpeakerReplies};
use anyhow::{Context, Result, ensure};
use butterpollo_session::workstation::{
    child::{ChildDesktop, ChildSessions},
    provider::ProviderError,
    retained::RetainedDesktop,
};
use butterpollo_win_io::audio_route::workstation::CallbackTimes;
use butterpollo_win_io::workstation::{
    ProbeLogon,
    desktop::{Observation, SignIn, child_desktop},
    inventory,
};
use serde_json::{Value as JsonValue, json};
use std::time::{Duration, Instant};

const GENERATION: u64 = 1;

fn diagnostic(error: ProviderError) -> anyhow::Error {
    match error {
        ProviderError::Failed(reason) => anyhow::anyhow!("{reason}"),
        ProviderError::Unavailable => anyhow::anyhow!("the verified child desktop is unavailable"),
    }
}

fn observe_active(
    desktop: &mut RetainedDesktop,
    sessions: ChildSessions,
    check: ConnectionCheck,
    tone: bool,
    mut audio: Option<&mut super::endpoints::ConsoleAudio>,
    replies: &mut SpeakerReplies,
) -> Result<(JsonValue, Option<JsonValue>)> {
    use std::io::Write;
    let mut verify = || -> Result<()> {
        ensure!(
            desktop.recheck(GENERATION).map_err(diagnostic)? == sessions,
            "workstation sessions changed during observation"
        );
        Ok(())
    };
    // A brand-new logon may activate Windows system sounds. No worker
    // or test stream exists during this fixed interval. Retain the original
    // subscriptions and record that activity separately. Require the exact
    // idle baseline again and two quiet seconds before publishing readiness.
    let speakers = audio.as_ref().is_some_and(|watch| watch.speakers());
    if let Some(watch) = audio.as_deref_mut().filter(|w| w.speakers()) {
        for _ in 0..75 {
            verify()?;
            watch.check_events()?;
            std::thread::sleep(Duration::from_millis(100));
        }
        watch.finish_startup()?;
        for _ in 0..4 {
            verify()?;
            std::thread::sleep(Duration::from_millis(500));
            watch.recheck()?;
        }
    }
    let local = super::endpoints::observe()?;
    verify()?;
    if let Some(watch) = audio.as_deref_mut() {
        // Sign-in can block for two minutes. Do not publish a child-ready
        // record after any audio session changed while Windows was waiting.
        watch.recheck()?;
    }
    let interrupt = check == ConnectionCheck::InterruptSpeakers;
    if let Some(watch) = audio.as_deref() {
        watch.check_events()?;
        watch.begin_exercise()?;
    }
    if interrupt
        || tone
        || matches!(
            check,
            ConnectionCheck::Linked {
                audio: Some(super::AudioTest::Speakers)
            }
        )
    {
        audio
            .as_deref_mut()
            .context("missing console watch")?
            .prepare_silent_interval(&mut verify)?;
    }
    // Start the bounded meter clock only after the strict window is ready.
    let (mut link, id) = if matches!(
        check,
        ConnectionCheck::Linked { .. }
            | ConnectionCheck::InspectFocus
            | ConnectionCheck::InterruptSpeakers
    ) {
        let meters = if tone {
            Some(
                audio
                    .as_deref()
                    .context("missing console watch")?
                    .meters()?,
            )
        } else {
            None
        };
        let (consumer, id) = super::link::Consumer::for_child(
            sessions,
            audio.is_some(),
            speakers,
            meters,
            check == ConnectionCheck::InspectFocus,
            interrupt,
        )?;
        (Some(consumer), Some(id))
    } else {
        (None, None)
    };
    let mut stdout = std::io::stdout().lock();
    writeln!(
        stdout,
        "{}",
        json!({"phase":"child_ready","child_session_id":sessions.child,"parent_pid":std::process::id(),"link_id":id})
    )?;
    stdout.flush()?;
    drop(stdout);
    // Only the explicit tone test needs a live silent control interval.
    let extended = tone || super::link::requested()?.is_some();
    let deadline = Instant::now() + Duration::from_secs(if extended { 26 } else { 20 });
    let mut next_audio_sample = Instant::now();
    while Instant::now() < deadline {
        verify()?;
        let measuring = interrupt
            && link
                .as_ref()
                .is_some_and(|c| c.speaker_replies.first.is_some());
        if let Some(watch) = audio.as_deref_mut() {
            if Instant::now() >= next_audio_sample {
                watch.recheck()?;
                next_audio_sample =
                    Instant::now() + Duration::from_millis(if measuring { 100 } else { 500 });
            }
            watch.check_events()?;
        }
        if let Some(consumer) = &mut link {
            consumer.poll_verified(&mut verify)?;
            if let Some(watch) = audio.as_deref_mut() {
                watch.mark_speaker_replies(consumer.speaker_replies);
                if interrupt && consumer.speaker_replies.second.is_some() {
                    // This confirmation is requested by the rendering worker
                    // only after sustained silent refills. Allow the local
                    // reply to return, recheck, and end this exact provider.
                    std::thread::sleep(Duration::from_millis(80));
                    watch.recheck()?;
                    break;
                }
            }
        }
        std::thread::sleep(Duration::from_millis(if measuring { 20 } else { 100 }));
    }
    let mut resume = link
        .as_mut()
        .map(super::link::Consumer::finish)
        .transpose()?;
    if let Some(result) = &mut resume {
        result["run_id"] = json!(id);
    }
    if let Some(consumer) = &link {
        *replies = consumer.speaker_replies;
    }
    ensure!(
        !interrupt || replies.second.is_some(),
        "active playback not confirmed"
    );
    verify()?;
    Ok((local, resume))
}

// All markers are on the same console clock. The disconnect marker is the
// request to end the desktop, not the instant Windows removed an endpoint.
fn speaker_property_timing(
    callbacks: &CallbackTimes,
    replies: SpeakerReplies,
    disconnect: Instant,
    cleanup: Instant,
) -> Option<JsonValue> {
    let ms =
        |at: Instant| u64::try_from(at.checked_duration_since(callbacks.origin)?.as_millis()).ok();
    let permit = match replies.permit {
        Some(at) => Some(ms(at)?),
        None => None,
    };
    if callbacks.observed_ms > super::assess::MAX_SPEAKER_TIMING_MS {
        return None;
    }
    Some(json!({
        "first_ms": callbacks.first_ms,
        "last_ms": callbacks.last_ms,
        "first_confirmation_ms": ms(replies.first?)?,
        "tone_permit_ms": permit,
        "second_confirmation_ms": ms(replies.second?)?,
        "disconnect_ms": ms(disconnect)?,
        "cleanup_ms": ms(cleanup)?,
        "observed_ms": callbacks.observed_ms,
    }))
}

/// The native sign-in dialog can block the STA, including WM_TIMER and
/// ActiveX teardown. A separate thread bounds an unanswered prompt even
/// then. It exits only this diagnostic and never touches a Windows session.
/// Disarm on a verified connection, before any worker is requested.
fn sign_in_deadline(
    timeout: Duration,
    still_waiting: impl FnOnce() -> bool + Send + 'static,
) -> Result<std::sync::mpsc::Sender<()>> {
    use std::sync::mpsc::{self, RecvTimeoutError, TryRecvError};
    let (cancel, receive) = mpsc::channel();
    std::thread::Builder::new()
        .name("workstation-prompt-deadline".into())
        .spawn(move || {
            if receive.recv_timeout(timeout) == Err(RecvTimeoutError::Timeout)
                && still_waiting()
                && receive.try_recv() == Err(TryRecvError::Empty)
            {
                eprintln!("Windows sign-in timed out before child verification");
                std::process::exit(124);
            }
        })?;
    Ok(cancel)
}

pub(super) fn run(allow_prompt: bool, check: ConnectionCheck) -> Result<JsonValue> {
    let trial = super::link::requested()?;
    ensure!(
        trial.is_none() || !allow_prompt && check == ConnectionCheck::Linked { audio: None },
        "paired trials require automatic sign-in and a dedicated link"
    );
    super::link::preflight()?;
    let observe = check != ConnectionCheck::ConnectOnly;
    let audio_test = match check {
        ConnectionCheck::InterruptSpeakers => Some(super::AudioTest::Speakers),
        ConnectionCheck::Linked { audio } => audio,
        _ => None,
    };
    let before = inventory()?;
    before.check_child_parent()?;
    let parent = ProbeLogon::observe(before.current_session_id)
        .context("could not identify the active console logon")?;
    let sign_in = if allow_prompt {
        SignIn::LocalWindowsPrompt
    } else {
        SignIn::Automatic
    };
    let tone = audio_test == Some(super::AudioTest::Tone);
    let speakers = (audio_test == Some(super::AudioTest::Speakers) || tone)
        .then(butterpollo_win_io::audio_route::workstation::PlaybackCandidate::for_silence_test)
        .transpose()?;
    let (mut desktop, observation) = if let Some(pin) = speakers.as_ref() {
        let (desktop, evidence) = Observation::with_speakers(pin)?;
        (desktop, Some(evidence))
    } else if observe {
        let (desktop, evidence) = Observation::desktop(sign_in, audio_test.is_some());
        (desktop, Some(evidence))
    } else {
        (child_desktop(sign_in), None)
    };
    let mut audio = audio_test
        .map(|mode| super::endpoints::ConsoleAudio::start(mode, speakers))
        .transpose()?;
    if let Some(watch) = &mut audio {
        watch.recheck()?;
    }
    let deadline = sign_in_deadline(sign_in.timeout() + Duration::from_secs(5), move || {
        inventory().is_ok_and(|s| {
            s.check_child_parent().is_ok()
                && s.current_session_id == parent.session()
                && parent.unchanged()
        })
    })?;
    let start = Instant::now();
    let attempt = desktop.connect(GENERATION).map_err(diagnostic);
    let elapsed = start.elapsed().as_millis() as u64;
    if attempt.is_ok() {
        drop(deadline);
    }
    // Always request bounded rollback for this diagnostic generation. The
    // desktop owner alone decides whether it can still sign out the child.
    let mut replies = SpeakerReplies::default();
    let result = attempt.and_then(|sessions| {
        let during = inventory()?;
        ensure!(
            sessions.parent == parent.session()
                && parent.unchanged()
                && during.child_session_id == Some(sessions.child)
                && desktop.recheck(GENERATION).map_err(diagnostic)? == sessions,
            "console or child changed during startup"
        );
        let (local, link) = if observe {
            let (local, link) = observe_active(
                &mut desktop,
                sessions,
                check,
                tone,
                audio.as_mut(),
                &mut replies,
            )?;
            (Some(local), link)
        } else {
            (None, None)
        };
        Ok((sessions.child, during, local, link))
    });
    if let Some(watch) = &audio {
        if let Some((notifications, instances, active)) = watch.speaker_counts() {
            eprintln!("speaker_check_counts {notifications} {instances} {active}");
        }
        if let Err(error) = watch.check_events()
            && let Some(stage) = error.downcast_ref::<super::console_audio::AudioStage>()
        {
            eprintln!("console audio check stopped at {}", stage.0);
        }
    }
    // A delayed Windows disconnect must never hide the original audio
    // refusal. Only emit our fixed stage name, never a Windows error.
    if let Err(error) = &result
        && let Some(stage) = error.downcast_ref::<super::console_audio::AudioStage>()
    {
        eprintln!("console audio check stopped at {}", stage.0);
    }
    let disconnect = Instant::now();
    desktop
        .end(GENERATION)
        .map_err(diagnostic)
        .with_context(|| {
            if (audio_test == Some(super::AudioTest::Speakers) || tone)
                && observation
                    .as_ref()
                    .and_then(Observation::remained_disconnected)
                    == Some(false)
            {
                return String::from("speaker route lost, verified test child removed");
            }
            let stage = observation
                .as_ref()
                .and_then(Observation::cleanup_failure)
                .unwrap_or("owner_unavailable");
            format!("child cleanup failed at {stage}, check local sessions")
        })?;
    let cleanup = Instant::now();
    let (child, during, console_endpoints, link) = result?;
    if let Some(watch) = &mut audio {
        watch.recheck()?;
    }
    let startup_events = audio.as_ref().and_then(|watch| watch.startup_events());
    let interval = audio
        .as_mut()
        .and_then(|watch| watch.finish_silent_interval(replies, disconnect, cleanup));
    let speaker_counts = audio.as_ref().and_then(|watch| watch.speaker_counts());
    let audio_samples = match (audio, audio_test) {
        (Some(watch), Some(mode)) => Some(watch.finish(mode)?),
        (None, None) => None,
        _ => anyhow::bail!("console audio observation lost"),
    };
    let remained = observation.and_then(|e| e.remained_disconnected());
    let properties = audio_samples
        .as_ref()
        .and_then(|report| report.properties.as_ref());
    let timing = properties
        .and_then(|p| p.callbacks.as_ref())
        .and_then(|times| speaker_property_timing(times, replies, disconnect, cleanup));
    Ok(json!({
        "scope": if observe { "lifecycle_evidence_only" } else { "connection_evidence_only" },
        "console_endpoints": console_endpoints,
        "provider_hidden_during_observation": observe.then_some(true),
        "consumer_resume": link,
        "silent_console_samples": audio_samples.as_ref().map(|report| report.samples),
        "silent_console_watch": audio_samples.as_ref().map(|report| report.watch),
        "silent_console_unchanged": audio_samples.as_ref().and_then(|report| report.route.is_none().then_some(true)),
        "speaker_property_changes": properties,
        "speaker_property_timing": timing,
        "speaker_interval": interval,
        "interruption_requested": check == ConnectionCheck::InterruptSpeakers,
        "output_controls": audio_samples.as_ref().and_then(|report| report.levels.as_ref()),
        "speaker_startup_events": startup_events,
        "speaker_counts": speaker_counts,
        "tone_requested": tone,
        "speaker_route": audio_samples.and_then(|report| report.route),
        "remained_disconnected_for_eight_seconds": remained,
        "connected": true,
        "allow_prompt": allow_prompt,
        "password_supplied": false,
        "console_unchanged": true,
        "child_session_id": child,
        "account_matched": true,
        "inventory_during_connection": during,
        "connect_ms": elapsed,
        "rdp_disconnected": true,
        "child_absent_after_cleanup": true,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn blocked_prompt_has_an_independent_deadline_and_completed_logon_disarms_it() -> Result<()> {
        const NAME: &str = "RUBYLIGHT_TEST_PROMPT_DEADLINE";
        if let Ok(case) = std::env::var(NAME) {
            let waiting = case != "connected";
            let guard = sign_in_deadline(Duration::from_millis(100), move || waiting)?;
            if case == "cancelled" {
                drop(guard);
            }
            std::thread::sleep(Duration::from_millis(550));
            return Ok(());
        }
        for (case, expected) in [("cancelled", 0), ("connected", 0), ("blocked", 124)] {
            let result = std::process::Command::new(std::env::current_exe()?)
                .args(["--exact","connect::tests::blocked_prompt_has_an_independent_deadline_and_completed_logon_disarms_it"])
                .env(NAME,case).output()?;
            assert_eq!(result.status.code(), Some(expected), "{case}");
        }
        Ok(())
    }
}
