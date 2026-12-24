//! Sound faster or slower without changing its pitch, and higher or lower
//! without changing its length: what `PlaybackParams` asks of an output
//! stream.
//!
//! Two steps, each left out when it has nothing to do. The first changes the
//! length: pieces of the sound are laid over each other at another distance
//! than they were taken from, each moved within 12 ms to where it continues
//! the piece before it best, so that waves meet in phase. The second plays
//! the result at another rate, which moves the pitch, through a windowed
//! sinc filter that keeps what the new rate cannot hold out of it. A pitch
//! `p` at the speed `s` is thus a length of `p / s` played `p` times as fast.

use std::f64::consts::PI;

/// The slowest and the fastest change of length, as Android's
/// (AUDIO_TIMESTRETCH_SPEED_MIN and MAX).
const LENGTHS: std::ops::RangeInclusive<f32> = 0.01..=20.0;
/// How far the pitch may move (as a track's own rate may).
const PITCHES: std::ops::RangeInclusive<f32> = 1.0 / 256.0..=256.0;
/// The sinc's zero crossings on each side, and the steps of its table
/// between two of them.
const CROSSINGS: f64 = 8.0;
const STEPS: f64 = 128.0;
/// Above this, a higher pitch filters no more than it does here.
const FILTERED: f64 = 8.0;

/// Sound at another speed and pitch. Frames are interleaved floats.
pub struct Tempo {
    channels: usize,
    speed: f64,
    pitch: f64,
    /// The frames that a piece adds, and how far it is moved at most.
    hop: usize,
    reach: usize,
    /// What was given and is still needed.
    source: Vec<f32>,
    /// Where the next piece belongs in `source`, by the speed.
    place: f64,
    /// Where the sound goes on in `source` without a seam.
    seam: usize,
    /// The sound at its new length, and where the next frame is taken in it.
    stretched: Vec<f32>,
    at: f64,
    /// The source frames that what is not taken of it stands for, at the
    /// speeds it was made at.
    owed: f64,
    /// The filter from its middle to one side.
    filter: Vec<f32>,
    side: usize,
}

/// Whether an output can play at this speed and pitch.
pub fn is_valid(speed: f32, pitch: f32) -> bool {
    PITCHES.contains(&pitch) && LENGTHS.contains(&(speed / pitch))
}

impl Tempo {
    pub fn new(channels: usize, rate: u32) -> Tempo {
        let mut t = Tempo {
            channels,
            speed: 1.0,
            pitch: 1.0,
            hop: (rate as usize / 50).max(16),
            reach: (rate as usize * 12 / 1000).max(8),
            source: Vec::new(),
            place: 0.0,
            seam: 0,
            stretched: Vec::new(),
            at: 0.0,
            owed: 0.0,
            filter: Vec::new(),
            side: 0,
        };
        t.make_filter();
        t
    }

    /// From the next frame on; both must be valid.
    pub fn set(&mut self, speed: f32, pitch: f32) {
        let (speed, pitch) = (f64::from(speed), f64::from(pitch));
        if pitch != self.pitch {
            self.pitch = pitch;
            self.make_filter();
        }
        self.speed = speed;
        if self.length() == 1.0 {
            self.place = self.seam as f64;
        }
    }

    /// Source frames that one stretched frame stands for.
    fn length(&self) -> f64 {
        let r = self.speed / self.pitch;
        // 0.6 / 0.6 in floats of another size.
        if (r - 1.0).abs() < 1e-6 { 1.0 } else { r }
    }

    fn make_filter(&mut self) {
        let wide = self.pitch.clamp(1.0, FILTERED);
        let half = CROSSINGS * wide;
        self.side = half.ceil() as usize;
        let n = (half * STEPS) as usize;
        self.filter = (0..n + 2)
            .map(|k| {
                let x = k as f64 / STEPS;
                if x >= half {
                    return 0.0;
                }
                let sinc = if k == 0 {
                    1.0
                } else {
                    (PI * x / wide).sin() / (PI * x / wide)
                };
                let window =
                    0.42 + 0.5 * (PI * x / half).cos() + 0.08 * (2.0 * PI * x / half).cos();
                (sinc * window / wide) as f32
            })
            .collect();
    }

    fn frames(v: &[f32], channels: usize) -> usize {
        v.len() / channels
    }

    /// Adds frames of the source.
    pub fn push(&mut self, frames: impl Iterator<Item = f32>) {
        self.source.extend(frames);
    }

    /// The source frames given that are not in what was taken yet.
    pub fn held(&self) -> u64 {
        let source = Self::frames(&self.source, self.channels) as f64 - self.place;
        (source + self.owed).max(0.0).ceil() as u64
    }

    /// Source frames missing for the next `frames` frames.
    pub fn missing(&self, frames: usize) -> usize {
        let stretched = Self::frames(&self.stretched, self.channels);
        let source = Self::frames(&self.source, self.channels);
        let ahead = if self.pitch == 1.0 { 0 } else { self.side + 1 };
        let last = (self.at + frames as f64 * self.pitch).ceil() as usize + ahead;
        let more = last.saturating_sub(stretched);
        if more == 0 {
            return 0;
        }
        let r = self.length();
        let need = if r == 1.0 {
            self.seam + more
        } else {
            let pieces = more.div_ceil(self.hop);
            let place = self.place + (pieces - 1) as f64 * self.hop as f64 * r;
            // A piece begins where the one before it goes on, at most
            // `reach` after its own place.
            place.ceil() as usize + 2 * self.reach + 2 * self.hop
        };
        need.saturating_sub(source)
    }

    /// Appends up to `frames` frames to `out`; how many. With `end`, what
    /// was given so far is played to its end; without, the sound goes on
    /// and some of it is kept for that.
    pub fn take(&mut self, frames: usize, end: bool, out: &mut Vec<f32>) -> usize {
        let mut n = 0;
        while n < frames {
            let got = self.resample(frames - n, false, out);
            n += got;
            if got == 0 && !self.stretch(end) {
                if end {
                    n += self.resample(frames - n, true, out);
                    if n < frames {
                        self.clear();
                    }
                }
                break;
            }
        }
        n
    }

    /// Drops everything that was given.
    pub fn clear(&mut self) {
        self.source.clear();
        self.stretched.clear();
        self.place = 0.0;
        self.seam = 0;
        self.at = 0.0;
        self.owed = 0.0;
    }

    /// Takes from the stretched sound at the pitch's rate.
    fn resample(&mut self, frames: usize, end: bool, out: &mut Vec<f32>) -> usize {
        let ch = self.channels;
        let len = Self::frames(&self.stretched, ch);
        let before = len as f64 - self.at;
        let mut n = 0;
        if self.pitch == 1.0 {
            let at = self.at.round() as usize;
            n = frames.min(len.saturating_sub(at));
            out.extend_from_slice(&self.stretched[at.min(len) * ch..(at.min(len) + n) * ch]);
            self.at = (at + n) as f64;
        } else {
            while n < frames {
                let first = self.at.floor() as usize;
                if first >= len || (!end && first + self.side + 1 >= len) {
                    break;
                }
                let from = out.len();
                out.resize(from + ch, 0.0);
                let part = self.at - first as f64;
                for k in (first + 1).saturating_sub(self.side)..(first + self.side + 1).min(len) {
                    let x = (k as f64 - first as f64 - part).abs() * STEPS;
                    let i = x as usize;
                    let Some([a, b]) = self.filter.get(i..i + 2) else {
                        continue;
                    };
                    let g = a + (b - a) * (x - i as f64) as f32;
                    for c in 0..ch {
                        out[from + c] += g * self.stretched[k * ch + c];
                    }
                }
                self.at += self.pitch;
                n += 1;
            }
        }
        let left = len as f64 - self.at;
        if left <= 0.0 {
            self.owed = 0.0;
        } else if n > 0 {
            self.owed *= left / before;
        }
        // Kept: what the filter still looks back to.
        let old = (self.at.floor() as usize)
            .min(len)
            .saturating_sub(self.side);
        if old >= self.hop {
            self.stretched.drain(..old * ch);
            self.at -= old as f64;
        }
        n
    }

    /// Adds a piece to the stretched sound: whether there was one.
    fn stretch(&mut self, end: bool) -> bool {
        let ch = self.channels;
        let len = Self::frames(&self.source, ch);
        let r = self.length();
        if r == 1.0 {
            let from = self.seam.min(len);
            self.stretched.extend_from_slice(&self.source[from * ch..]);
            self.owed += (len - from) as f64;
            self.source.clear();
            self.seam = 0;
            self.place = 0.0;
            return from < len;
        }
        let place = self.place.round() as usize;
        let need = (self.seam + self.hop).max(place + self.reach + self.hop);
        if place >= len || (need > len && !end) {
            return false;
        }
        let piece = self.continuation(place, len);
        for f in 0..self.hop {
            let t = f as f32 / self.hop as f32;
            for c in 0..ch {
                let sample = |i: usize| self.source.get(i * ch + c).copied().unwrap_or(0.0);
                let v = sample(self.seam + f) * (1.0 - t) + sample(piece + f) * t;
                self.stretched.push(v);
            }
        }
        self.seam = piece + self.hop;
        self.place += self.hop as f64 * r;
        self.owed += self.hop as f64 * r;
        let old = self
            .seam
            .min((self.place as usize).saturating_sub(self.reach))
            .min(len);
        self.source.drain(..old * ch);
        self.seam -= old;
        self.place -= old as f64;
        true
    }

    /// Where near `place` the sound is most like it is at the seam.
    fn continuation(&self, place: usize, len: usize) -> usize {
        let low = place.saturating_sub(self.reach);
        let high = (place + self.reach).min(len);
        // Coarsely first, then around the best of these.
        let coarse = (self.hop / 160).max(1);
        let best = self.most_like((low..=high).step_by(coarse), 2 * coarse, place);
        if coarse == 1 {
            return best;
        }
        self.most_like(
            best.saturating_sub(coarse).max(low)..=(best + coarse).min(high),
            coarse,
            place,
        )
    }

    /// The start among `starts` whose piece, looked at every `skip` frames,
    /// is most like the one at the seam; the nearest to `place` of equals.
    fn most_like(&self, starts: impl Iterator<Item = usize>, skip: usize, place: usize) -> usize {
        let ch = self.channels;
        let mono = |i: usize| -> f32 {
            self.source
                .get(i * ch..(i + 1) * ch)
                .map_or(0.0, |f| f.iter().sum())
        };
        let seam: Vec<f32> = (0..self.hop)
            .step_by(skip)
            .map(|f| mono(self.seam + f))
            .collect();
        let mut best = (f32::MIN, usize::MAX, place);
        for s in starts {
            let (mut both, mut own) = (0f32, 1e-9f32);
            for (k, a) in seam.iter().enumerate() {
                let b = mono(s + k * skip);
                both += a * b;
                own += b * b;
            }
            let like = both / own.sqrt();
            let far = s.abs_diff(place);
            if like > best.0 || (like == best.0 && far < best.1) {
                best = (like, far, s);
            }
        }
        best.2
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::analysis;

    const RATE: u32 = 48_000;

    fn sine(hz: f64, frames: usize) -> Vec<f32> {
        (0..frames)
            .map(|n| (2.0 * PI * hz * n as f64 / f64::from(RATE)).sin() as f32 * 0.5)
            .collect()
    }

    /// Plays `s` as a stream does: what is missing for each period, then it.
    fn play(t: &mut Tempo, s: &[f32], period: usize) -> Vec<f32> {
        let ch = t.channels;
        let (mut given, mut out) = (0, Vec::new());
        loop {
            let left = (s.len() - given) / ch;
            let need = t.missing(period);
            let n = need.min(left);
            t.push(s[given..given + n * ch].iter().copied());
            given += n * ch;
            let got = t.take(period, need > left, &mut out);
            assert!(got == period || need > left, "{got} of {period} frames");
            if got < period {
                assert_eq!(t.held(), 0);
                return out;
            }
        }
    }

    /// How much of a tenth of a second is the tone `hz`, where it is least.
    /// (Over a longer time the pieces' moves add up to a phase, not heard.)
    fn purity(s: &[f32], hz: f64) -> f64 {
        s.chunks_exact(RATE as usize / 10)
            .map(|c| analysis::tone_ratio(c, RATE, hz))
            .fold(1.0, f64::min)
    }

    /// The largest step between two frames: a seam that does not fit is a
    /// step no wave of the sound makes.
    fn step(s: &[f32]) -> f32 {
        s.windows(2)
            .map(|w| (w[1] - w[0]).abs())
            .fold(0.0, f32::max)
    }

    #[test]
    fn a_speed_changes_the_length_and_not_the_pitch() {
        for hz in [110.0, 440.0, 3_000.0] {
            let s = sine(hz, RATE as usize * 2);
            for speed in [0.25, 0.5, 0.75, 1.0, 1.25, 1.5, 2.0, 3.0] {
                let mut t = Tempo::new(1, RATE);
                t.set(speed, 1.0);
                let out = play(&mut t, &s, 480);
                let want = s.len() as f64 / f64::from(speed);
                assert!(
                    (out.len() as f64 - want).abs() <= 2_000.0,
                    "{hz} Hz at {speed}: {} frames, not {want}",
                    out.len()
                );
                // The last piece fades out: 20 ms and what it may move by.
                let tail = (2_400.0 / speed.min(0.5)) as usize;
                let mid = &out[4_800..out.len() - tail];
                let f = analysis::frequency(mid, RATE).unwrap();
                assert!((f - hz).abs() < hz * 0.01, "{hz} Hz at {speed}: {f} Hz");
                let pure = purity(mid, hz);
                assert!(pure > 0.999, "{hz} Hz at {speed}: {pure}");
                assert!(
                    step(mid) < 1.3 * step(&s),
                    "{hz} Hz at {speed}: {}",
                    step(mid)
                );
            }
        }
    }

    #[test]
    fn a_pitch_changes_the_tone_and_not_the_length() {
        let s = sine(440.0, RATE as usize * 2);
        for (speed, pitch) in [(1.0, 0.5), (1.0, 1.5), (1.0, 2.0), (2.0, 1.25), (0.5, 0.8)] {
            let mut t = Tempo::new(1, RATE);
            t.set(speed, pitch);
            let out = play(&mut t, &s, 480);
            let want = s.len() as f64 / f64::from(speed);
            assert!((out.len() as f64 - want).abs() <= 4_000.0, "{}", out.len());
            let mid = &out[4_800..out.len() - 4_800];
            let (f, hz) = (
                analysis::frequency(mid, RATE).unwrap(),
                440.0 * f64::from(pitch),
            );
            assert!(
                (f - hz).abs() < hz * 0.01,
                "{speed} {pitch}: {f} Hz, not {hz}"
            );
            let pure = purity(mid, hz);
            assert!(pure > 0.99, "{speed} {pitch}: {pure}");
        }
    }

    #[test]
    fn a_rate_of_its_own_moves_both_and_folds_nothing_back() {
        // 20 kHz twice as fast is no sound this rate can hold; unfiltered
        // it would come back as 8 kHz.
        let s: Vec<f32> = sine(1_000.0, 96_000)
            .iter()
            .zip(sine(20_000.0, 96_000))
            .map(|(a, b)| a + b)
            .collect();
        let mut t = Tempo::new(1, RATE);
        t.set(2.0, 2.0);
        let out = play(&mut t, &s, 480);
        assert!((out.len() as i64 - 48_000).abs() < 32, "{}", out.len());
        let mid = &out[1_000..out.len() - 1_000];
        let tone = analysis::tone_rms(mid, RATE, 2_000.0);
        let ghost = analysis::tone_rms(mid, RATE, 8_000.0);
        assert!((0.33..0.37).contains(&tone), "{tone}");
        assert!(ghost < tone / 1_000.0, "{ghost} of {tone}");
    }

    #[test]
    fn the_normal_speed_keeps_every_frame() {
        let s: Vec<f32> = (0..20_000).map(|n| (n % 977) as f32 / 977.0).collect();
        let mut t = Tempo::new(2, RATE);
        assert_eq!(play(&mut t, &s, 333), s);
    }

    #[test]
    fn a_change_while_it_plays_has_no_seam_and_loses_nothing() {
        let s = sine(300.0, 96_000);
        let mut t = Tempo::new(1, RATE);
        let (mut given, mut out, mut played) = (0, Vec::new(), 0f64);
        for (k, speed) in [1.0, 2.0, 1.0, 0.5, 1.7, 1.0].into_iter().enumerate() {
            t.set(speed, 1.0);
            for _ in 0..20 {
                let n = t.missing(480);
                t.push(s[given..given + n].iter().copied());
                given += n;
                assert_eq!(t.take(480, false, &mut out), 480);
                played += 480.0 * f64::from(speed);
            }
            // The place in the source is that of the time played at each
            // speed, within the move of one piece for each change.
            let at = given as f64 - t.held() as f64;
            let slack = (k as f64 + 1.0) * (t.reach + t.hop) as f64 * 2.0;
            assert!(
                (at - played).abs() <= slack,
                "after {k}: {at}, not {played}"
            );
        }
        assert!(step(&out) < 1.3 * step(&s), "{}", step(&out));
    }

    /// What was made at one speed stands for that speed's frames after a
    /// change: never for more than were given.
    #[test]
    fn a_change_counts_what_was_made_before_it_as_it_was() {
        for (first, then) in [(0.01, 20.0), (0.5, 4.0), (1.0, 20.0), (4.0, 0.5)] {
            let mut t = Tempo::new(1, RATE);
            t.set(first, 1.0);
            let n = t.missing(480);
            t.push(sine(440.0, n).into_iter());
            let mut out = Vec::new();
            assert_eq!(t.take(480, false, &mut out), 480);
            let before = t.held();
            t.set(then, 1.0);
            assert!(
                t.held() <= n as u64,
                "{first} to {then}: {} of {n}",
                t.held()
            );
            assert!(t.held().abs_diff(before) <= (t.reach + t.hop) as u64);
        }
    }

    #[test]
    fn speeds_and_pitches_android_refuses() {
        assert!(is_valid(1.0, 1.0) && is_valid(20.0, 1.0) && is_valid(0.01, 1.0));
        assert!(is_valid(6.0, 4.0));
        for (s, p) in [
            (0.0, 1.0),
            (-1.0, 1.0),
            (21.0, 1.0),
            (1.0, 0.0),
            (1.0, -1.0),
        ] {
            assert!(!is_valid(s, p), "{s} {p}");
        }
        assert!(!is_valid(f32::NAN, 1.0) && !is_valid(1.0, f32::NAN));
        assert!(!is_valid(f32::INFINITY, 1.0) && !is_valid(1.0, f32::INFINITY));
    }
}
