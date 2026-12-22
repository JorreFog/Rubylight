//! The host end of a client's microphone: a virtual recording device that plays what arrives.
use crate::pw::{self, Kind, Open, Samples, Stream};
use anyhow::Result;
use butterpollo_session::mic::{Conceal, Playout, RATE};
use std::{
    collections::VecDeque,
    sync::{Arc, Condvar, Mutex, PoisonError},
    time::Duration,
};

/// 10 ms, a Moonlight microphone packet's half.
const PERIOD: usize = RATE / 100;

#[derive(Default)]
struct Queue {
    samples: Mutex<VecDeque<f32>>,
    wanted: Condvar,
}
impl Samples for Queue {
    fn process(&self, samples: &mut [f32], channels: usize) {
        let mut queue = self.samples.lock().unwrap_or_else(PoisonError::into_inner);
        for frame in samples.chunks_exact_mut(channels) {
            frame.fill(queue.pop_front().unwrap_or(0.));
        }
        drop(queue);
        self.wanted.notify_one();
    }
}

pub struct Render {
    stream: Stream,
    queue: Arc<Queue>,
    scratch: Vec<f32>,
}
impl Render {
    /// Makes the recording device `id`, silent until it is fed.
    pub fn open(id: &str) -> Result<Self> {
        let queue = Arc::new(Queue::default());
        let stream = pw::connect()?.stream(
            Open {
                kind: Kind::Microphone,
                target: Some(id),
                name: "Rubylight Microphone",
                rate: RATE as u32,
                positions: &pw::positions(2),
                latency_frames: PERIOD as u32 / 2,
            },
            queue.clone(),
        )?;
        Ok(Self {
            stream,
            queue,
            scratch: Vec::new(),
        })
    }
    /// Frames played per wake-up.
    pub fn period(&self) -> usize {
        PERIOD
    }
    /// Waits for the device to want more, up to `timeout`.
    pub fn wait(&self, timeout: Duration) {
        let queue = self
            .queue
            .samples
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let _ = self.queue.wanted.wait_timeout(
            queue,
            timeout.clamp(Duration::from_millis(1), Duration::from_secs(1)),
        );
    }
    /// Moves what the device has room for from `playout`. Returns the samples written.
    pub fn fill(&mut self, playout: &mut Playout) -> Result<usize> {
        self.write(|buffer, padding, period, out| playout.pull(buffer, padding, period, out))
    }
    /// [`Self::fill`] from a playout shared with the thread that feeds it,
    /// with `conceal` filling a dry spell instead of silence.
    pub fn fill_concealing(
        &mut self,
        playout: &Mutex<Playout>,
        conceal: &mut Conceal,
    ) -> Result<usize> {
        self.write(|buffer, padding, period, out| {
            let mut playout = playout.lock().unwrap();
            playout.pull_concealing(buffer, padding, period, out, conceal)
        })
    }
    fn write(
        &mut self,
        pull: impl FnOnce(usize, usize, usize, &mut Vec<f32>) -> usize,
    ) -> Result<usize> {
        self.stream.check()?;
        let padding = self
            .queue
            .samples
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .len();
        let silence = pull(2 * PERIOD, padding, PERIOD, &mut self.scratch);
        let mut queue = self
            .queue
            .samples
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        queue.extend(&self.scratch);
        queue.extend(std::iter::repeat_n(0., silence));
        Ok(self.scratch.len())
    }
}
