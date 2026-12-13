//! Bounded Standard MIDI File reader and monophonic transport for Gallery.
use crate::dlog::Src;

pub const MAX_SIZE: u32 = 128 * 1024;
const TRACKS: usize = 16;
const READ_AHEAD: usize = 4;
const END: u32 = u32::MAX;

#[derive(Clone, Copy)]
struct Track {
    pos: u32,
    end: u32,
    tick: u32,
    status: u8,
    // Avoid bouncing between flash blocks on every format 1 event.
    cache_at: u32,
    cache: [u8; READ_AHEAD],
}

const EMPTY: Track = Track { pos: 0, end: 0, tick: END, status: 0, cache_at: END, cache: [0; READ_AHEAD] };

impl Track {
    fn read(&mut self, src: &mut dyn Src, out: &mut [u8]) -> Option<()> {
        let next = self.pos.checked_add(out.len() as u32)?;
        if next > self.end || !src.read(self.pos, out) { return None; }
        self.pos = next;
        Some(())
    }

    fn byte(&mut self, src: &mut dyn Src) -> Option<u8> {
        if self.pos >= self.end { return None; }
        if self.cache_at == END || self.pos.wrapping_sub(self.cache_at) >= READ_AHEAD as u32 {
            let len = (self.end - self.pos).min(READ_AHEAD as u32) as usize;
            if !src.read(self.pos, &mut self.cache[..len]) { return None; }
            self.cache_at = self.pos;
        }
        let byte = self.cache[(self.pos - self.cache_at) as usize];
        self.pos += 1;
        Some(byte)
    }

    fn vlq(&mut self, src: &mut dyn Src) -> Option<u32> {
        let mut n = 0;
        for _ in 0..4 {
            let b = self.byte(src)?;
            n = (n << 7) | (b & 127) as u32;
            if b < 128 { return Some(n); }
        }
        None
    }

    fn queue(&mut self, src: &mut dyn Src) -> Option<()> {
        self.tick = self.tick.checked_add(self.vlq(src)?)?;
        (self.tick != END).then_some(())
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum State { Loading, Paused, Playing, Seeking, Invalid }

pub struct Player {
    tracks: [Track; TRACKS],
    // Time numerator in microseconds times ticks per quarter. Rounding
    // only at the point of comparison avoids accumulating tempo error.
    time: u64,
    tick: u32,
    tempo: u32,
    div_ms: u32,
    voices: [u16; 16],
    resume: bool,
    restart: bool,
    last: u64,
    // Song position in quarter-milliseconds (all speed steps are exact).
    pos: u32,
    pub duration: u32,
    pub speed: u8,
    pub state: State,
}

impl Player {
    pub const fn new() -> Self {
        Self { tracks: [EMPTY; TRACKS], time: 0, tick: 0, tempo: 500_000, div_ms: 0,
            voices: [0; 16], resume: false, restart: true, last: 0,
            pos: 0, duration: 0, speed: 4, state: State::Loading }
    }

    fn start(&mut self, src: &mut dyn Src, size: u32) -> Option<()> {
        let mut b = [0; 14];
        if size > MAX_SIZE || !src.read(0, &mut b) || &b[..4] != b"MThd" { return None; }
        let len = u32::from_be_bytes([b[4], b[5], b[6], b[7]]);
        let fmt = u16::from_be_bytes([b[8], b[9]]);
        let count = u16::from_be_bytes([b[10], b[11]]) as usize;
        let div = u16::from_be_bytes([b[12], b[13]]);
        if len < 6 || len > size.saturating_sub(8) || fmt > 1 || count == 0 || count > TRACKS || (fmt == 0 && count != 1)
            || !(1..0x8000).contains(&div) { return None; }
        self.tracks = [EMPTY; TRACKS];
        self.div_ms = div as u32 * 1000;
        self.time = 0;
        self.tick = 0;
        self.tempo = 500_000;
        self.voices.fill(0);
        let mut off = 8u32.checked_add(len)?;
        for track in &mut self.tracks[..count] {
            let mut b = [0; 8];
            if off > size.saturating_sub(8) || !src.read(off, &mut b) || &b[..4] != b"MTrk" { return None; }
            let pos = off + 8;
            off = pos.checked_add(u32::from_be_bytes([b[4], b[5], b[6], b[7]]))?;
            if off > size { return None; }
            *track = Track { pos, end: off, tick: 0, ..EMPTY };
            track.queue(src)?;
        }
        Some(())
    }

    fn event(&mut self, i: usize, src: &mut dyn Src) -> Option<()> {
        let t = &mut self.tracks[i];
        let first = t.byte(src)?;
        let status = if first < 128 { t.status } else { first };
        match status {
            0x80..=0xef => {
                t.status = status;
                let a = if first < 128 { first } else { t.byte(src)? };
                let op = status >> 4;
                let b = if op == 12 || op == 13 { 0 } else { t.byte(src)? };
                if a >= 128 || b >= 128 { return None; }
                let ch = status & 15;
                if self.state != State::Loading && ch != 9 {
                    let key = ((a as u16) << 4 | ch as u16) + 1;
                    if op == 8 || op == 9 {
                        if let Some(v) = self.voices.iter_mut().find(|v| **v == key) { *v = 0; }
                        if op == 9 && b != 0 {
                            // If the chord exceeds capacity, keep the higher pitches.
                            let v = self.voices.iter_mut().min()?;
                            *v = (*v).max(key);
                        }
                    } else if op == 11 && (a == 120 || a >= 123) {
                        for v in &mut self.voices {
                            if v.wrapping_sub(1) & 15 == ch as u16 { *v = 0; }
                        }
                    }
                }
            }
            0xff | 0xf0 | 0xf7 => {
                t.status = 0;
                let ty = if status == 0xff { t.byte(src)? } else { 0 };
                let len = t.vlq(src)?;
                let end = t.pos.checked_add(len)?;
                if end > t.end { return None; }
                if status == 0xff {
                    match ty {
                        0x2f if len == 0 => { t.tick = END; return Some(()); }
                        0x51 if len == 3 => {
                            let mut b = [0; 4];
                            t.read(src, &mut b[1..])?;
                            self.tempo = u32::from_be_bytes(b).max(1);
                        }
                        0x2f | 0x51 => return None,
                        _ => {}
                    }
                }
                t.pos = end;
            }
            _ => return None,
        }
        t.queue(src)
    }

    pub fn position(&self) -> u32 { (self.pos / 4).min(self.duration) }

    pub fn note(&self) -> Option<u8> {
        if self.state != State::Playing { return None; }
        let key = *self.voices.iter().max()?;
        (key != 0).then(|| ((key - 1) >> 4) as u8)
    }

    pub fn wants_play(&self) -> bool {
        self.state == State::Playing || (self.state == State::Seeking && self.resume)
    }

    pub fn suspend(&mut self) {
        if self.wants_play() { self.toggle(); }
    }

    pub fn toggle(&mut self) {
        match self.state {
            State::Playing => self.state = State::Paused,
            State::Paused if self.position() >= self.duration => self.seek(0, true),
            State::Paused => self.state = State::Playing,
            State::Seeking => self.resume = !self.resume,
            _ => {}
        }
    }

    pub fn seek(&mut self, ms: u32, play: bool) {
        if matches!(self.state, State::Loading | State::Invalid) { return; }
        let pos = ms.min(self.duration).saturating_mul(4);
        // Backward seeks re-read the tempo map and recreate the held notes.
        self.restart |= pos < self.pos;
        self.pos = pos;
        self.resume = play;
        self.state = State::Seeking;
    }

    pub fn poll(&mut self, src: &mut dyn Src, size: u32, now: u64) {
        let dt = now.saturating_sub(self.last).min(50) as u32; // Do not skip ahead after a modal or disk stall.
        self.last = now;
        if matches!(self.state, State::Invalid | State::Paused) { return; }
        if self.state == State::Playing {
            self.pos = self.pos.saturating_add(dt.saturating_mul(self.speed as u32));
        }
        if self.run(src, size).is_none() { self.state = State::Invalid; }
    }

    fn run(&mut self, src: &mut dyn Src, size: u32) -> Option<()> {
        if self.restart {
            self.start(src, size)?;
            self.restart = false;
        }
        // Return to the app between slices, even for dense or corrupt files.
        for _ in 0..16 {
            let (i, t) = self.tracks.iter().enumerate().min_by_key(|(_, t)| t.tick)?;
            if t.tick == END {
                if self.state == State::Loading {
                    self.duration = u32::try_from(self.time.div_ceil(self.div_ms as u64)).ok()?;
                    if self.duration == 0 || self.duration > u32::MAX / 4 { return None; }
                    self.restart = true;
                    self.state = State::Seeking;
                } else {
                    self.pos = self.duration * 4;
                    self.state = State::Paused;
                }
                break;
            }
            let time = self.time + (t.tick - self.tick) as u64 * self.tempo as u64;
            if self.state != State::Loading && time * 4 > self.pos as u64 * self.div_ms as u64 {
                if self.state == State::Seeking {
                    self.state = if self.resume { State::Playing } else { State::Paused };
                }
                break;
            }
            self.time = time;
            self.tick = t.tick;
            self.event(i, src)?;
        }
        Some(())
    }
}

/// TIM14 runs at 5 MHz during MIDI playback (200 MHz / 40). Fold
/// pitches outside C3..B7 by octaves; all periods fit its 16-bit ARR.
pub fn period(note: u8) -> u32 {
    const C4: [u32; 12] = [19111, 18039, 17026, 16071, 15169, 14317, 13514, 12755, 12039, 11364, 10726, 10124];
    let n = if note < 48 { 48 + note % 12 } else if note >= 108 { 96 + note % 12 } else { note };
    (C4[(n % 12) as usize] << 1) >> (n / 12 - 4)
}
