//! Virtual mouse, keyboard and screen. Everything goes to QEMU's emulated
//! devices, so the apps see real hardware input and the PC's own is untouched.

use std::io::{Read, Write};
use std::path::Path;
use std::thread::sleep;
use std::time::Duration;

use anyhow::{Context, Result, bail, ensure};
use serde_json::{Value, json};

use crate::qmp::Qmp;

/// QEMU's tablet reports positions from 0 to this, whatever the screen size.
const AXIS_MAX: u32 = 0x7fff;
const PRESS: Duration = Duration::from_millis(30);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Point {
    pub x: u32,
    pub y: u32,
}

/// The VM's screen, mouse and keyboard.
pub struct Input<S: Read + Write> {
    pub qmp: Qmp<S>,
    pub width: u32,
    pub height: u32,
}

impl<S: Read + Write> Input<S> {
    pub fn screenshot(&mut self, file: &Path) -> Result<()> {
        let file = std::path::absolute(file)?;
        let name = file.to_str().context("the file name is not valid text")?;
        self.qmp
            .run("screendump", json!({ "filename": name, "format": "png" }))?;
        Ok(())
    }

    pub fn move_to(&mut self, to: Point) -> Result<()> {
        let x = axis(to.x, self.width)?;
        let y = axis(to.y, self.height)?;
        self.send(json!([
            { "type": "abs", "data": { "axis": "x", "value": x } },
            { "type": "abs", "data": { "axis": "y", "value": y } },
        ]))
    }

    /// Presses or lets go of a button where the mouse is.
    pub fn button(&mut self, button: &str, down: bool) -> Result<()> {
        self.send(json!([button_event(button, down)]))
    }

    /// `button` is left, middle or right.
    pub fn click(&mut self, at: Point, button: &str, times: u32) -> Result<()> {
        self.move_to(at)?;
        sleep(PRESS);
        for _ in 0..times {
            self.tap_button(button)?;
        }
        Ok(())
    }

    pub fn drag(&mut self, from: Point, to: Point) -> Result<()> {
        const STEPS: u32 = 20;
        self.move_to(from)?;
        sleep(PRESS);
        self.send(json!([button_event("left", true)]))?;
        let mut moved = Ok(());
        for step in 1..=STEPS {
            let between = |a: u32, b: u32| (a * (STEPS - step) + b * step) / STEPS;
            sleep(Duration::from_millis(15));
            moved = self.move_to(Point {
                x: between(from.x, to.x),
                y: between(from.y, to.y),
            });
            if moved.is_err() {
                break;
            }
        }
        sleep(PRESS);
        // Always let go, or the button would stay down for the next command.
        self.send(json!([button_event("left", false)]))?;
        moved
    }

    /// Positive scrolls down, negative scrolls up.
    pub fn scroll(&mut self, at: Point, notches: i32) -> Result<()> {
        self.move_to(at)?;
        sleep(PRESS);
        let button = if notches > 0 {
            "wheel-down"
        } else {
            "wheel-up"
        };
        for _ in 0..notches.unsigned_abs() {
            self.tap_button(button)?;
        }
        Ok(())
    }

    /// Presses a combination such as `ctrl+shift+s`.
    pub fn key(&mut self, combo: &str) -> Result<()> {
        let keys = parse_combo(combo)?;
        self.press(&keys)
    }

    /// Types text as on a US keyboard.
    pub fn type_text(&mut self, text: &str) -> Result<()> {
        // Check everything first, so a bad character types nothing at all.
        let keys: Vec<_> = text.chars().map(char_keys).collect::<Result<_>>()?;
        for combo in keys {
            self.press(&combo)?;
        }
        Ok(())
    }

    fn press(&mut self, keys: &[String]) -> Result<()> {
        let events = |down: bool, keys: Vec<&String>| -> Value {
            keys.iter()
                .map(|key| {
                    let key = json!({ "type": "qcode", "data": key });
                    json!({ "type": "key", "data": { "down": down, "key": key } })
                })
                .collect()
        };
        self.send(events(true, keys.iter().collect()))?;
        sleep(Duration::from_millis(10));
        self.send(events(false, keys.iter().rev().collect()))?;
        sleep(Duration::from_millis(10));
        Ok(())
    }

    fn tap_button(&mut self, button: &str) -> Result<()> {
        self.send(json!([button_event(button, true)]))?;
        sleep(PRESS);
        self.send(json!([button_event(button, false)]))?;
        sleep(PRESS);
        Ok(())
    }

    fn send(&mut self, events: Value) -> Result<()> {
        self.qmp
            .run("input-send-event", json!({ "events": events }))?;
        Ok(())
    }
}

fn button_event(button: &str, down: bool) -> Value {
    json!({ "type": "btn", "data": { "down": down, "button": button } })
}

/// Aims at the middle of the pixel, so rounding cannot land next to it.
fn axis(pixel: u32, size: u32) -> Result<u32> {
    ensure!(
        pixel < size,
        "{pixel} is outside the screen (0 to {})",
        size - 1
    );
    Ok((2 * pixel + 1) * AXIS_MAX / (2 * size))
}

fn parse_combo(combo: &str) -> Result<Vec<String>> {
    combo
        .split('+')
        .map(|name| {
            let name = name.trim().to_lowercase();
            let mut chars = name.chars();
            if let (Some(c), None) = (chars.next(), chars.next()) {
                let keys = char_keys(c)?;
                ensure!(keys.len() == 1, "write {c:?} as shift and its base key");
                return Ok(keys[0].clone());
            }
            Ok(match name.as_str() {
                "ctrl" | "alt" | "shift" | "tab" | "esc" | "backspace" | "delete" | "insert"
                | "home" | "end" | "pgup" | "pgdn" | "up" | "down" | "left" | "right" | "menu" => {
                    name
                }
                "enter" | "return" => "ret".into(),
                "space" => "spc".into(),
                "escape" => "esc".into(),
                "pageup" => "pgup".into(),
                "pagedown" => "pgdn".into(),
                "super" | "win" | "meta" => "meta_l".into(),
                "plus" => bail!("write + as shift+="),
                _ => {
                    let number = name.strip_prefix('f').and_then(|n| n.parse::<u8>().ok());
                    ensure!(
                        number.is_some_and(|n| (1..=12).contains(&n)),
                        "unknown key {name:?}"
                    );
                    name
                }
            })
        })
        .collect()
}

/// The keys that produce a character on a US keyboard.
fn char_keys(c: char) -> Result<Vec<String>> {
    const NAMED: &[(char, char, &str)] = &[
        ('`', '~', "grave_accent"),
        ('-', '_', "minus"),
        ('=', '+', "equal"),
        ('[', '{', "bracket_left"),
        (']', '}', "bracket_right"),
        ('\\', '|', "backslash"),
        (';', ':', "semicolon"),
        ('\'', '"', "apostrophe"),
        (',', '<', "comma"),
        ('.', '>', "dot"),
        ('/', '?', "slash"),
        ('1', '!', "1"),
        ('2', '@', "2"),
        ('3', '#', "3"),
        ('4', '$', "4"),
        ('5', '%', "5"),
        ('6', '^', "6"),
        ('7', '&', "7"),
        ('8', '*', "8"),
        ('9', '(', "9"),
        ('0', ')', "0"),
    ];
    let shifted = |key: String| vec!["shift".to_owned(), key];
    Ok(match c {
        'a'..='z' => vec![c.into()],
        'A'..='Z' => shifted(c.to_ascii_lowercase().into()),
        ' ' => vec!["spc".into()],
        '\n' => vec!["ret".into()],
        '\t' => vec!["tab".into()],
        _ => match NAMED.iter().find(|(a, b, _)| c == *a || c == *b) {
            Some((plain, _, key)) if c == *plain => vec![(*key).into()],
            Some((_, _, key)) => shifted((*key).into()),
            None => bail!("{c:?} is not on a US keyboard"),
        },
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_pixel_maps_back_to_itself() {
        for size in [800, 1280, 1920, 3840] {
            for pixel in 0..size {
                assert_eq!(axis(pixel, size).unwrap() * size / AXIS_MAX, pixel);
            }
            assert!(axis(size, size).is_err());
        }
    }

    #[test]
    fn parses_combos() {
        assert_eq!(parse_combo("Ctrl+Shift+S").unwrap(), ["ctrl", "shift", "s"]);
        assert_eq!(parse_combo("alt+F4").unwrap(), ["alt", "f4"]);
        assert_eq!(parse_combo("enter").unwrap(), ["ret"]);
        for bad in ["", "ctrl+", "f13", "hyper+x", "!"] {
            assert!(parse_combo(bad).is_err(), "{bad:?} should be rejected");
        }
    }

    #[test]
    fn types_all_printable_ascii() {
        for c in ' '..='~' {
            assert!(char_keys(c).is_ok(), "{c:?}");
        }
        assert_eq!(char_keys('A').unwrap(), ["shift", "a"]);
        assert_eq!(char_keys('?').unwrap(), ["shift", "slash"]);
        assert!(char_keys('é').is_err());
    }
}
