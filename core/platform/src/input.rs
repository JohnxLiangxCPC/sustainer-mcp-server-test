//! Adapted from NVIDIA NOCA services/input_controller.py (Apache-2.0).
//! Copyright (c) 2026 NVIDIA CORPORATION & AFFILIATES. All rights reserved.
//! Changes: native Rust event plans, task cancellation and per-call release scope.
//! See third_party/noca/PORT.md for attribution and revision.
use crate::PlatformError::{self, Cancelled, InvalidInput, UnknownOutcome};
use std::time::{Duration, Instant};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Point {
    pub x: i32,
    pub y: i32,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Rect {
    pub x: i32,
    pub y: i32,
    pub width: i32,
    pub height: i32,
}
impl Rect {
    pub fn contains(self, p: Point) -> bool {
        p.x >= self.x
            && p.y >= self.y
            && p.x < self.x.saturating_add(self.width)
            && p.y < self.y.saturating_add(self.height)
    }
    pub fn intersect(self, other: Self) -> Option<Self> {
        let x = self.x.max(other.x);
        let y = self.y.max(other.y);
        let width = (self
            .x
            .checked_add(self.width)?
            .min(other.x.checked_add(other.width)?))
        .checked_sub(x)?;
        let height = (self
            .y
            .checked_add(self.height)?
            .min(other.y.checked_add(other.height)?))
        .checked_sub(y)?;
        (width > 0 && height > 0).then_some(Self {
            x,
            y,
            width,
            height,
        })
    }
    /// Absolute SendInput coordinates span all displays, including negative origins.
    pub fn absolute(self, p: Point) -> Result<(i32, i32), PlatformError> {
        if !self.contains(p) {
            return Err(InvalidInput);
        }
        fn scale(offset: i32, extent: i32) -> i32 {
            if extent <= 1 {
                return 0;
            }
            let span = i64::from(extent - 1);
            ((i64::from(offset) * 65535 + span / 2) / span) as i32
        }
        Ok((
            scale(p.x - self.x, self.width),
            scale(p.y - self.y, self.height),
        ))
    }
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Button {
    Left,
    Right,
    Middle,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Control {
    Button(Button),
    Key(u16),
    Unicode(u16),
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Event {
    Move(Point),
    Down(Control),
    Up(Control),
    Wheel { horizontal: bool, detents: i32 },
}
pub enum Action {
    Move(Point),
    Click(Point, Button, u8),
    Drag {
        start: Point,
        end: Point,
        button: Button,
        steps: u16,
        duration_ms: u32,
    },
    Scroll(Point, bool, i32),
    Text(String),
    Keys(Vec<String>, u32),
}
type Batches = Vec<(u32, Vec<Event>)>;

/// Explicit named keys and modifier chords. No system or shell shortcut keys.
fn key(name: &str) -> Result<u16, PlatformError> {
    let code = match name.to_ascii_lowercase().as_str() {
        "ctrl" => 17,
        "shift" => 16,
        "alt" => 18,
        "enter" => 13,
        "tab" => 9,
        "esc" => 27,
        "backspace" => 8,
        "space" => 32,
        "pageup" => 33,
        "pagedown" => 34,
        "end" => 35,
        "home" => 36,
        "left" => 37,
        "up" => 38,
        "right" => 39,
        "down" => 40,
        "insert" => 45,
        "delete" => 46,
        s if s.len() == 1 && s.as_bytes()[0].is_ascii_alphanumeric() => {
            s.as_bytes()[0].to_ascii_uppercase() as u16
        }
        s if s.starts_with('f') && s.len() <= 3 => {
            111 + s[1..]
                .parse::<u16>()
                .ok()
                .filter(|n| (1..=12).contains(n))
                .ok_or(InvalidInput)?
        }
        _ => return Err(InvalidInput),
    };
    Ok(code)
}
impl Action {
    /// Check the entire event plan before any member of a batch is sent.
    pub fn validate(&self) -> Result<(), PlatformError> {
        self.plan().map(|_| ())
    }
    fn plan(&self) -> Result<Batches, PlatformError> {
        use Event::*;
        let mut batch = Vec::new();
        match self {
            Self::Move(p) => batch.push(Move(*p)),
            Self::Click(p, b, count) if (1..=3).contains(count) => {
                batch.push(Move(*p));
                let b = Control::Button(*b);
                for _ in 0..*count {
                    batch.extend([Down(b), Up(b)]);
                }
            }
            Self::Scroll(p, h, n) if *n != 0 && n.unsigned_abs() <= 100 => {
                batch.extend([
                    Move(*p),
                    Wheel {
                        horizontal: *h,
                        detents: *n,
                    },
                ]);
            }
            Self::Drag {
                start,
                end,
                button,
                steps,
                duration_ms,
            } if (1..=128).contains(steps) && *duration_ms <= 5000 => {
                let b = Control::Button(*button);
                batch.extend([Move(*start), Down(b)]);
                let mut parts = Vec::new();
                let n = u32::from(*steps);
                if *duration_ms > 0 {
                    parts.push((0, std::mem::take(&mut batch)))
                }
                for i in 1..=n {
                    let lerp = |a: i32, b: i32| {
                        (a as f64 + (b as f64 - a as f64) * i as f64 / n as f64).round_ties_even()
                            as i32
                    };
                    batch.push(Move(Point {
                        x: lerp(start.x, end.x),
                        y: lerp(start.y, end.y),
                    }));
                    if i == n {
                        batch.push(Up(b))
                    }
                    if *duration_ms > 0 {
                        parts.push((duration_ms * i / n, std::mem::take(&mut batch)))
                    }
                }
                if !parts.is_empty() {
                    return Ok(parts);
                }
            }
            Self::Text(s)
                if !s.is_empty()
                    && s.encode_utf16().count() <= 1024
                    && !s.chars().any(char::is_control) =>
            {
                for u in s.encode_utf16() {
                    let k = Control::Unicode(u);
                    batch.extend([Down(k), Up(k)])
                }
            }
            Self::Keys(names, ms) if (1..=4).contains(&names.len()) && *ms <= 3000 => {
                let mut keys = Vec::new();
                for (i, name) in names.iter().enumerate() {
                    let code = key(name)?;
                    if keys.contains(&code) || (i + 1 != names.len() && !matches!(code, 16..=18)) {
                        return Err(InvalidInput);
                    }
                    keys.push(code);
                }
                // Disallow desktop switching, system menus and secure attention chords.
                if keys.contains(&18) && matches!(keys.last(), Some(9 | 27 | 32 | 115 | 46))
                    || keys.contains(&17) && keys.contains(&27)
                {
                    return Err(InvalidInput);
                }
                batch.extend(keys.iter().map(|k| Down(Control::Key(*k))));
                let ups = keys.into_iter().rev().map(|k| Up(Control::Key(k)));
                if *ms > 0 {
                    return Ok(vec![(0, batch), (*ms, ups.collect())]);
                }
                batch.extend(ups);
            }
            _ => return Err(InvalidInput),
        }
        Ok(vec![(0, batch)])
    }
}

/// A submitter reports the accepted prefix. Only outstanding presses are released.
/// A partial application has external effects and must never be replayed.
pub fn dispatch(
    action: &Action,
    cancelled: &dyn Fn() -> bool,
    mut check: impl FnMut(&[Event]) -> Result<(), PlatformError>,
    mut submit: impl FnMut(&[Event]) -> Result<usize, PlatformError>,
) -> Result<usize, PlatformError> {
    let plan = action.plan()?;
    let mut held = Vec::new();
    let mut count = 0;
    let started = Instant::now();
    let result = (|| {
        for (ms, events) in plan {
            let at = started + Duration::from_millis(ms.into());
            while let Some(remaining) = at.checked_duration_since(Instant::now()) {
                if cancelled() {
                    return Err(Cancelled);
                }
                std::thread::sleep(remaining.min(Duration::from_millis(10)));
            }
            if cancelled() {
                return Err(Cancelled);
            }
            check(&events)?;
            if cancelled() {
                return Err(Cancelled);
            }
            let accepted = submit(&events)?;
            for event in events.iter().take(accepted) {
                match event {
                    Event::Down(k) => held.push(*k),
                    Event::Up(k) => held.retain(|h| h != k),
                    _ => {}
                }
            }
            if accepted != events.len() {
                return Err(UnknownOutcome);
            }
            count += accepted;
        }
        Ok(count)
    })();
    if !held.is_empty() {
        let release: Vec<_> = held.into_iter().rev().map(Event::Up).collect();
        if submit(&release) != Ok(release.len()) {
            return Err(UnknownOutcome);
        }
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;
    #[test]
    fn signed_pixels_and_clipping() {
        let r = Rect {
            x: -100,
            y: 5,
            width: 201,
            height: 1,
        };
        assert_eq!(r.absolute(Point { x: -100, y: 5 }), Ok((0, 0)));
        assert_eq!(r.absolute(Point { x: 0, y: 5 }), Ok((32768, 0)));
        assert_eq!(r.absolute(Point { x: 100, y: 5 }), Ok((65535, 0)));
        assert_eq!(r.absolute(Point { x: 101, y: 5 }), Err(InvalidInput));
        assert_eq!(r.intersect(Rect { x: 100, ..r }).unwrap().width, 1);
        assert!(r.intersect(Rect { x: 101, ..r }).is_none());
    }
    #[test]
    fn unicode_order_and_rejected_chords() {
        let mut all = vec![];
        let mut run = |a| {
            dispatch(
                &a,
                &|| false,
                |_| Ok(()),
                |e| {
                    all.extend_from_slice(e);
                    Ok(e.len())
                },
            )
        };
        assert_eq!(run(Action::Text("字😀".into())), Ok(6));
        assert_eq!(
            run(Action::Keys(vec!["alt".into(), "tab".into()], 0)),
            Err(InvalidInput)
        );
        assert_eq!(run(Action::Text("a".repeat(1025))), Err(InvalidInput));
        for (pair, u) in all.chunks(2).zip("字😀".encode_utf16()) {
            assert_eq!(
                pair,
                [
                    Event::Down(Control::Unicode(u)),
                    Event::Up(Control::Unicode(u))
                ]
            );
        }
    }
    #[test]
    fn partial_submission_releases_only_accepted_prefix() {
        let mut calls = Vec::new();
        let keys = Action::Keys(vec!["ctrl".into(), "shift".into(), "a".into()], 0);
        let result = dispatch(
            &keys,
            &|| false,
            |_| Ok(()),
            |e| {
                calls.push(e.to_vec());
                Ok(2)
            },
        );
        assert_eq!(result, Err(UnknownOutcome));
        assert_eq!(calls.len(), 2);
        assert_eq!(
            calls[1],
            [Event::Up(Control::Key(16)), Event::Up(Control::Key(17))]
        );
    }
    #[test]
    fn interrupted_drag_releases_button_and_failed_cleanup_is_uncertain() {
        let drag = Action::Drag {
            start: Point { x: 1, y: 1 },
            end: Point { x: 9, y: 10 },
            steps: 4,
            duration_ms: 200,
            button: Button::Left,
        };
        for ok in [true, false] {
            let stop = Cell::new(false);
            let r = dispatch(
                &drag,
                &|| stop.get(),
                |_| Ok(()),
                |events| {
                    if stop.replace(true) {
                        assert_eq!(events, [Event::Up(Control::Button(Button::Left))]);
                        Ok(usize::from(ok))
                    } else {
                        Ok(events.len())
                    }
                },
            );
            assert_eq!(r, Err(if ok { Cancelled } else { UnknownOutcome }));
        }
    }
}
