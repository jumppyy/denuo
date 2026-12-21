//! Places audio packets on the shared recording timeline (counted in samples
//! since recording started), so every track stays in sync.
//!
//! Windows sends nothing while a source is silent, so gaps are filled with
//! silence; packets that run far ahead of the clock are dropped.

use std::collections::VecDeque;

use crate::util::{AAC_FRAME, AUDIO_RATE};

/// Wait this long for late packets before encoding a block (100 ms).
pub const LATENCY: i64 = AUDIO_RATE / 10;
/// A gap bigger than this (20 ms) is filled with silence.
pub const GAP: i64 = AUDIO_RATE / 50;

#[derive(Default)]
pub struct Timeline {
    /// Stereo samples, interleaved; buf[0] is sample number `buf_start`.
    buf: VecDeque<i16>,
    buf_start: i64,
    started: bool,
}

impl Timeline {
    /// Add `stereo` samples that arrived when the clock read sample `now`.
    pub fn place(&mut self, stereo: Vec<i16>, now: i64) {
        let n = (stereo.len() / 2) as i64;
        if n == 0 {
            return;
        }
        let arrival = now - n;
        if !self.started {
            self.started = true;
            self.buf.clear();
            self.buf_start = arrival;
        }
        let write_pos = self.buf_start + (self.buf.len() / 2) as i64;
        if arrival > write_pos + GAP {
            // The source was silent for a while: fill with silence.
            let pad = (arrival - write_pos) as usize * 2;
            self.buf.extend(std::iter::repeat_n(0, pad));
        } else if write_pos > now + LATENCY {
            return; // running far ahead of the clock; drop this packet
        }
        self.buf.extend(stereo);
    }

    /// Copy samples [start, start + 1024) into `out`, silence where missing.
    pub fn take(&mut self, start: i64, out: &mut [i16]) {
        out.iter_mut().for_each(|v| *v = 0);
        if !self.started {
            return;
        }
        // Drop anything older than this block.
        if self.buf_start < start {
            let drop = ((start - self.buf_start) as usize * 2).min(self.buf.len());
            self.buf.drain(..drop);
            self.buf_start += (drop / 2) as i64;
            if self.buf.is_empty() {
                self.buf_start = start;
            }
        }
        // Now buf_start >= start. Anything between start and buf_start is silence.
        let offset = (self.buf_start - start) as usize;
        if offset >= AAC_FRAME as usize {
            return;
        }
        let count = (AAC_FRAME as usize - offset).min(self.buf.len() / 2);
        for (i, v) in self.buf.drain(..count * 2).enumerate() {
            out[offset * 2 + i] = v;
        }
        self.buf_start += count as i64;
    }
}
