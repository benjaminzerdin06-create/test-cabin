//! Reads the VM's live picture over VNC, through a socket file that only
//! exists on this PC. QEMU sends just the parts that changed.

use std::io::{ErrorKind, Read, Write};
use std::thread;
use std::time::Duration;

use anyhow::{Result, bail, ensure};
use uds_windows::UnixStream;

const RAW: i32 = 0;
const DESKTOP_SIZE: i32 = -223;

pub struct Screen<S: Read + Write> {
    stream: S,
    pub width: usize,
    pub height: usize,
    /// Four bytes per pixel: red, green, blue, and one that is always 255.
    pub pixels: Vec<u8>,
    complete: bool,
}

impl Screen<UnixStream> {
    /// Like `update`, but gives up and returns false once `keep` does. A still
    /// picture sends nothing, so `update` alone could wait forever.
    pub fn update_while(&mut self, keep: impl Fn() -> bool) -> Result<bool> {
        self.request()?;
        while keep() {
            let mut kind = [0];
            self.stream.set_nonblocking(true)?;
            let got = self.stream.read(&mut kind);
            self.stream.set_nonblocking(false)?;
            match got {
                Ok(0) => bail!("the VM closed its picture"),
                Ok(_) => {
                    if self.message(kind[0])? {
                        return Ok(true);
                    }
                }
                Err(e) if e.kind() == ErrorKind::WouldBlock => {
                    thread::sleep(Duration::from_millis(20));
                }
                Err(e) => return Err(e.into()),
            }
        }
        Ok(false)
    }
}

impl<S: Read + Write> Screen<S> {
    pub fn connect(mut stream: S) -> Result<Self> {
        let version: [u8; 12] = read(&mut stream)?;
        ensure!(version.starts_with(b"RFB 003."), "QEMU sent no VNC picture");
        stream.write_all(b"RFB 003.008\n")?;
        let [count] = read(&mut stream)?;
        let mut kinds = vec![0; count.into()];
        stream.read_exact(&mut kinds)?;
        ensure!(kinds.contains(&1), "the VNC picture needs a password");
        stream.write_all(&[1])?;
        ensure!(read::<4>(&mut stream)? == [0; 4], "QEMU refused the viewer");
        stream.write_all(&[1])?;

        let start: [u8; 24] = read(&mut stream)?;
        let name = u32::from_be_bytes([start[20], start[21], start[22], start[23]]);
        std::io::copy(
            &mut Read::by_ref(&mut stream).take(name.into()),
            &mut std::io::sink(),
        )?;
        // 32 bits per pixel, in the order red, green, blue, unused.
        stream.write_all(&[
            0, 0, 0, 0, 32, 24, 0, 1, 0, 255, 0, 255, 0, 255, 0, 8, 16, 0, 0, 0,
        ])?;
        stream.write_all(&[2, 0, 0, 2])?;
        stream.write_all(&RAW.to_be_bytes())?;
        stream.write_all(&DESKTOP_SIZE.to_be_bytes())?;

        let mut screen = Self {
            stream,
            width: 0,
            height: 0,
            pixels: Vec::new(),
            complete: false,
        };
        screen.resize(word(&start, 0), word(&start, 2));
        Ok(screen)
    }

    fn resize(&mut self, width: usize, height: usize) {
        self.width = width;
        self.height = height;
        self.pixels = vec![255; width * height * 4];
        self.complete = false;
    }

    /// Waits until the picture changes, and updates `pixels`.
    pub fn update(&mut self) -> Result<()> {
        self.request()?;
        loop {
            let [kind] = read(&mut self.stream)?;
            if self.message(kind)? {
                return Ok(());
            }
        }
    }

    /// Asks for the parts that changed since the last request.
    fn request(&mut self) -> Result<()> {
        let mut request = vec![3, u8::from(self.complete), 0, 0, 0, 0];
        for size in [self.width, self.height] {
            request.extend(u16::try_from(size)?.to_be_bytes());
        }
        self.stream.write_all(&request)?;
        self.complete = true;
        Ok(())
    }

    /// Reads the rest of a message. True if it held a picture.
    fn message(&mut self, kind: u8) -> Result<bool> {
        match kind {
            0 => {
                self.read_rectangles()?;
                return Ok(true);
            }
            2 => {} // A beep.
            3 => {
                let head: [u8; 7] = read(&mut self.stream)?;
                let size = u32::from_be_bytes([head[3], head[4], head[5], head[6]]);
                std::io::copy(
                    &mut Read::by_ref(&mut self.stream).take(size.into()),
                    &mut std::io::sink(),
                )?;
            }
            other => bail!("unknown VNC message {other}"),
        }
        Ok(false)
    }

    fn read_rectangles(&mut self) -> Result<()> {
        let head: [u8; 3] = read(&mut self.stream)?;
        for _ in 0..word(&head, 1) {
            let rect: [u8; 12] = read(&mut self.stream)?;
            let [x, y, width, height] = [0, 2, 4, 6].map(|at| word(&rect, at));
            match i32::from_be_bytes([rect[8], rect[9], rect[10], rect[11]]) {
                DESKTOP_SIZE => self.resize(width, height),
                RAW => {
                    ensure!(
                        x + width <= self.width && y + height <= self.height,
                        "QEMU sent a picture that does not fit"
                    );
                    for row in y..y + height {
                        let start = (row * self.width + x) * 4;
                        let line = &mut self.pixels[start..start + width * 4];
                        self.stream.read_exact(line)?;
                        line.iter_mut().skip(3).step_by(4).for_each(|a| *a = 255);
                    }
                }
                other => bail!("unknown VNC encoding {other}"),
            }
        }
        Ok(())
    }
}

fn read<const N: usize>(stream: &mut impl Read) -> Result<[u8; N]> {
    let mut bytes = [0; N];
    stream.read_exact(&mut bytes)?;
    Ok(bytes)
}

fn word(bytes: &[u8], at: usize) -> usize {
    u16::from_be_bytes([bytes[at], bytes[at + 1]]).into()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    struct Fake(Cursor<Vec<u8>>);

    impl Read for Fake {
        fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
            self.0.read(buf)
        }
    }
    impl Write for Fake {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            Ok(buf.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    fn server(update: &[u8]) -> Fake {
        let mut bytes = b"RFB 003.008\n\x01\x01\0\0\0\0".to_vec();
        bytes.extend([0, 2, 0, 1]); // 2 by 1 pixels
        bytes.extend([0; 16]);
        bytes.extend([0, 0, 0, 1, b'x']);
        bytes.extend(update);
        Fake(Cursor::new(bytes))
    }

    #[test]
    fn draws_changed_parts() {
        // A beep, then one raw rectangle that covers the right pixel.
        let update = [
            2, 0, 0, 0, 1, 0, 1, 0, 0, 0, 1, 0, 1, 0, 0, 0, 0, 10, 20, 30, 0,
        ];
        let mut screen = Screen::connect(server(&update)).unwrap();
        screen.update().unwrap();
        assert_eq!((screen.width, screen.height), (2, 1));
        assert_eq!(screen.pixels[4..], [10, 20, 30, 255]);
    }

    #[test]
    fn rejects_parts_outside_the_screen() {
        let update = [0, 0, 0, 1, 0, 2, 0, 0, 0, 1, 0, 1, 0, 0, 0, 0, 1, 2, 3, 0];
        let mut screen = Screen::connect(server(&update)).unwrap();
        assert!(screen.update().is_err());
    }
}
