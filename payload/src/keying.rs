//! Morse text keying on a millisecond clock.
//!
//! [`TextKeyer`] turns queued ASCII text into key-down and key-up times
//! with the radio library's `MorseEncoder`: a dit is one unit of
//! `1200 / WPM` ms, a dah three, with one unit between elements, three
//! between characters and seven between words.

use heapless::Deque;
use sdr_api::MAX_CW_TEXT;
use sdr_radio_core::radio::keyer::{Element, MorseEncoder};

/// Milliseconds of one unit at 1 WPM (the PARIS standard).
const MS_PER_UNIT_AT_1WPM: u32 = 1200;

/// Sends queued text as Morse.
pub struct TextKeyer {
    queue: Deque<u8, MAX_CW_TEXT>,
    encoder: MorseEncoder,
    /// Milliseconds left of the current tone or gap.
    remaining_ms: u32,
    key: bool,
    wpm: u8,
}

impl TextKeyer {
    /// An idle keyer at `wpm`.
    pub fn new(wpm: u8) -> Self {
        TextKeyer {
            queue: Deque::new(),
            encoder: MorseEncoder::new(),
            remaining_ms: 0,
            key: false,
            wpm: wpm.max(1),
        }
    }

    /// Sets the speed; it applies from the next element.
    pub fn set_wpm(&mut self, wpm: u8) {
        self.wpm = wpm.max(1);
    }

    /// Queues `text`; `false` (and nothing queued) while earlier text is
    /// still being sent or when it is too long.
    pub fn send(&mut self, text: &[u8]) -> bool {
        if !self.is_idle() || text.len() > MAX_CW_TEXT {
            return false;
        }
        for byte in text {
            // Cannot fail: the queue is empty and holds MAX_CW_TEXT.
            let _ = self.queue.push_back(*byte);
        }
        true
    }

    /// Drops the queued text and releases the key.
    pub fn abort(&mut self) {
        self.queue.clear();
        self.encoder = MorseEncoder::new();
        self.remaining_ms = 0;
        self.key = false;
    }

    /// Characters still queued (the one being sent not included).
    pub fn pending(&self) -> usize {
        self.queue.len()
    }

    /// Whether nothing is queued or being sent.
    pub fn is_idle(&self) -> bool {
        self.queue.is_empty() && self.encoder.is_idle() && self.remaining_ms == 0 && !self.key
    }

    /// Whether the key is down.
    pub fn key_down(&self) -> bool {
        self.key
    }

    fn unit_ms(&self) -> u32 {
        MS_PER_UNIT_AT_1WPM / u32::from(self.wpm)
    }

    /// Advances one millisecond and returns the key state.
    pub fn step_ms(&mut self) -> bool {
        if self.remaining_ms > 0 {
            self.remaining_ms -= 1;
            if self.remaining_ms > 0 {
                return self.key;
            }
        }
        if self.key {
            // A tone ended: one unit of silence follows every element.
            self.key = false;
            self.remaining_ms = self.unit_ms();
            return false;
        }
        // A gap ended (or nothing was running): start what comes next.
        // Bounded: each turn consumes an element or a queued character.
        for _ in 0..=MAX_CW_TEXT {
            match self.encoder.next_element() {
                Some(element) if element.is_tone() => {
                    self.key = true;
                    self.remaining_ms = element.units() * self.unit_ms();
                    return true;
                }
                Some(gap) => {
                    self.remaining_ms = gap.units() * self.unit_ms();
                    return false;
                }
                None => match self.queue.pop_front() {
                    Some(b' ') => {
                        // After the character gap, four more units.
                        self.remaining_ms = Element::WordGap.units() * self.unit_ms();
                        return false;
                    }
                    Some(byte) => self.encoder.load(char::from(byte)),
                    None => return false,
                },
            }
        }
        false
    }
}

#[cfg(test)]
mod tests {
    extern crate std;
    use super::*;
    use std::string::String;
    use std::vec::Vec;

    /// Runs the keyer to idle and returns the keying as unit counts:
    /// positive runs are key down, negative key up.
    fn units(keyer: &mut TextKeyer, unit_ms: i32) -> Vec<i32> {
        let mut runs: Vec<i32> = Vec::new();
        let mut guard = 0;
        while !keyer.is_idle() {
            let down = keyer.step_ms();
            match runs.last_mut() {
                Some(last) if (*last > 0) == down => *last += if down { 1 } else { -1 },
                _ => runs.push(if down { 1 } else { -1 }),
            }
            guard += 1;
            assert!(guard < 1_000_000, "the keyer never went idle");
        }
        runs.iter().map(|ms| ms / unit_ms).collect()
    }

    fn pattern(runs: &[i32]) -> String {
        runs.iter()
            .map(|r| match r {
                1 => ".",
                3 => "-",
                -1 => "",
                -3 => " ",
                -7 => " / ",
                _ => "?",
            })
            .collect()
    }

    #[test]
    fn text_is_keyed_with_standard_timing() {
        let mut k = TextKeyer::new(20);
        assert!(k.is_idle());
        assert!(k.send(b"CQ DE"));
        assert_eq!(k.pending(), 5);
        let runs = units(&mut k, 60);
        // The trailing gap after the last character is part of the run.
        assert_eq!(pattern(&runs).trim(), "-.-. --.- / -.. .");
        assert!(!k.key_down());
    }

    #[test]
    fn speed_sets_the_unit() {
        let mut k = TextKeyer::new(20);
        k.set_wpm(12);
        k.send(b"E");
        let mut down = 0;
        while !k.is_idle() {
            down += u32::from(k.step_ms());
        }
        assert_eq!(down, 100, "one dit at 12 WPM is 100 ms");
        k.set_wpm(0);
        k.send(b"T");
        assert!(
            k.step_ms(),
            "a speed of 0 is taken as 1, not a division by zero"
        );
    }

    #[test]
    fn more_text_waits_until_the_queue_is_sent_and_abort_stops_it() {
        let mut k = TextKeyer::new(25);
        assert!(k.send(b"TEST"));
        assert!(!k.send(b"MORE"));
        assert!(k.step_ms());
        k.abort();
        assert!(k.is_idle() && !k.key_down() && !k.step_ms());
        assert!(!k.send(&[b'E'; MAX_CW_TEXT + 1]));
        assert!(k.send(&[b'E'; MAX_CW_TEXT]));
    }

    #[test]
    fn characters_without_a_code_are_skipped() {
        let mut k = TextKeyer::new(20);
        k.send(b"E~E");
        let runs = units(&mut k, 60);
        assert_eq!(pattern(&runs).trim(), ". .");
    }
}
