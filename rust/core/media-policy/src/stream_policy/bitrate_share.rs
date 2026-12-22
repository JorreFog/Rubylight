//! The bitrate a game below the stream's rate leaves unused, given to the
//! pictures it does have.

use std::time::{Duration, Instant};

/// How much more than one stream period's bits each new picture gets.
///
/// Encoders give each picture the bitrate over the stream's rate, whenever it
/// comes. A 30 fps game on a 60 fps stream then uses half the bitrate the user
/// set. The encoder's bitrate is raised for such a game, to twice at most, in
/// eighths:
///
/// - It rises when a second of nothing but new pictures left bits unused and
///   the source's recent rate says that goes on.
/// - It falls with the first picture there are no bits left for. Each stream
///   period earns one share, a picture spends as many as it is raised to, and
///   [`Self::SAVED`] shares at most are kept. A game that goes from 30 to 60
///   fps gets no more than two raised pictures.
/// - A picture sent again, a keyframe the client needs and a repair end it.
///
/// Over any stretch of time the pictures get at most one share a period and
/// three more, one of which a stream at its full rate takes as well (a stretch
/// can start and end with a picture).
///
/// A raised picture takes longer to send where the sender paces to the
/// bitrate. At Wi-Fi's three times the bitrate, with 20% FEC and headers, one
/// share takes about 0.42 periods: raised to twice, 30 fps on a 60 fps stream
/// arrives 7 ms later, 60 on 120 3.5 ms. That is what a stream at the game's
/// own rate and the same bitrate takes. The caller's `most` keeps every raised
/// picture within one period at the pace.
#[derive(Clone, Debug)]
pub struct BitrateShare {
    period: Duration,
    /// In [`Self::STEPS`]ths of the stream's bitrate.
    factor: u32,
    /// Shares left, and when the last picture took its own.
    saved: f64,
    sent: Option<Instant>,
    /// New pictures in a row since the last change or look, the shares earned
    /// while they came, and since when.
    pictures: u32,
    earned: f64,
    since: Option<Instant>,
    /// How long they have to come before the next rise, when the last was, and
    /// the factor from before the falls since the last look.
    wait: Duration,
    rose: Option<Instant>,
    fell: Option<u32>,
}
impl BitrateShare {
    const STEPS: u32 = 8;
    const MOST: u32 = 2 * Self::STEPS;
    /// Shares kept for pictures that come early after a late one.
    const SAVED: f64 = 2.9;
    /// A picture may be this much of a share short, for the timer's jitter.
    const SHORT: f64 = 0.1;
    /// The most a single gap counts for the game's rate: more is a pause.
    const PAUSE: f64 = 3.;
    /// How far below a step a source's rate still counts as that step.
    const NEAR: f64 = 0.02;
    /// Raised no further than this: more bits don't show.
    const VISIBLE_KBPS: u32 = 150_000;
    /// The shortest and the longest time before a rise. It doubles each time
    /// the game turns out faster than at the last one, until a rise lasts for
    /// [`Self::LASTING`]: a game that keeps changing its rate doesn't change the
    /// picture's quality every second. A few pictures that came early are no
    /// such change.
    const WAIT: Duration = Duration::from_secs(1);
    const LONGEST_WAIT: Duration = Duration::from_secs(8);
    const LASTING: Duration = Duration::from_secs(5);

    /// For a stream, and an encoder, with this period.
    pub fn new(period: Duration) -> Self {
        Self {
            period: period.max(Duration::from_micros(1)),
            factor: Self::STEPS,
            saved: 1.,
            sent: None,
            pictures: 0,
            earned: 0.,
            since: None,
            wait: Self::WAIT,
            rose: None,
            fell: None,
        }
    }
    /// Stream periods since the last picture, a share each.
    fn earned(&self, now: Instant) -> f64 {
        self.sent.map_or(0., |sent| {
            now.saturating_duration_since(sent).as_secs_f64() / self.period.as_secs_f64()
        })
    }
    fn saved(&self, now: Instant) -> f64 {
        (self.saved + self.earned(now)).min(Self::SAVED)
    }
    /// The highest step at or just below `shares`.
    fn step(shares: f64) -> u32 {
        // Whole periods come out a rounding error short.
        ((shares * f64::from(Self::STEPS) + 1e-3) as u32).clamp(Self::STEPS, Self::MOST)
    }
    /// The next stretch of new pictures starts with the one at `since`, or the
    /// next one that comes.
    fn restart(&mut self, since: Option<Instant>) {
        self.pictures = 0;
        self.earned = 0.;
        self.since = since;
    }
    fn lower(&mut self, now: Instant, factor: u32) {
        if factor < self.factor {
            if self
                .rose
                .is_none_or(|rose| now.saturating_duration_since(rose) >= Self::LASTING)
            {
                self.wait = Self::WAIT;
            }
            self.fell = self.fell.max(Some(self.factor));
            self.factor = factor;
        }
    }
    /// The encoder's bitrate for a new picture at `now`, where the stream's own
    /// is `kbps` and the encoder and the link take `most_kbps`. `recent` is the
    /// source's recent interval between pictures.
    pub fn new_picture(
        &mut self,
        now: Instant,
        recent: Option<Duration>,
        kbps: u32,
        most_kbps: u32,
    ) -> u32 {
        let most = f64::from(most_kbps.min(Self::VISIBLE_KBPS)) / f64::from(kbps.max(1));
        let fits = Self::step((self.saved(now) + Self::SHORT).min(most));
        if fits < self.factor {
            self.lower(now, fits);
            self.restart(Some(now));
        } else if now.saturating_duration_since(*self.since.get_or_insert(now)) >= self.wait {
            // The picture at hand isn't counted yet.
            let mean =
                (self.earned + self.earned(now).min(Self::PAUSE)) / f64::from(self.pictures + 1);
            let recent = recent.map_or(0., |recent| {
                recent.as_secs_f64() / self.period.as_secs_f64()
            });
            let factor = Self::step(mean.min(recent) + Self::NEAR);
            if self.fell.take().is_some_and(|fell| factor < fell) {
                self.wait = (self.wait * 2).min(Self::LONGEST_WAIT);
            } else if factor.min(fits) > self.factor {
                self.factor = factor.min(fits);
                self.rose = Some(now);
            }
            self.restart(Some(now));
        }
        (u64::from(kbps) * u64::from(self.factor) / u64::from(Self::STEPS)).min(u64::from(u32::MAX))
            as u32
    }
    /// The picture at `now` is no new one, or repairs the stream: it gets the
    /// stream's own bitrate, and so do the next.
    pub fn end(&mut self, now: Instant) {
        self.lower(now, Self::STEPS);
        self.restart(None);
    }
    /// The encoder took the picture.
    pub fn sent(&mut self, now: Instant) {
        let earned = self.earned(now).min(Self::PAUSE);
        let spent = f64::from(self.factor) / f64::from(Self::STEPS);
        self.saved = (self.saved(now) - spent).max(-Self::SAVED);
        // The time before the first picture of a stretch isn't part of it.
        if self.since.is_some_and(|since| since != now) {
            self.earned += earned;
            self.pictures += 1;
        }
        self.sent = Some(now);
    }
}
