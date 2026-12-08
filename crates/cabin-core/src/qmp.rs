//! A small client for QMP, QEMU's JSON control protocol.

use std::io::{BufRead, BufReader, Read, Write};
use std::path::Path;
use std::time::Duration;

use anyhow::{Context, Result, anyhow, bail};
use serde_json::{Value, json};
use uds_windows::UnixStream;

pub struct Qmp<S: Read + Write> {
    stream: BufReader<S>,
}

impl Qmp<UnixStream> {
    /// Connects over a socket file rather than an open network port.
    pub fn connect(socket: &Path) -> Result<Self> {
        let stream = UnixStream::connect(socket).context("the VM is not running")?;
        stream.set_read_timeout(Some(Duration::from_secs(30)))?;
        Self::handshake(stream)
    }
}

impl<S: Read + Write> Qmp<S> {
    fn handshake(stream: S) -> Result<Self> {
        let mut qmp = Self {
            stream: BufReader::new(stream),
        };
        let greeting = qmp.read()?;
        if greeting.get("QMP").is_none() {
            bail!("unexpected greeting from QEMU: {greeting}");
        }
        qmp.run("qmp_capabilities", json!({}))?;
        Ok(qmp)
    }

    pub fn run(&mut self, command: &str, arguments: Value) -> Result<Value> {
        let request = json!({ "execute": command, "arguments": arguments });
        writeln!(self.stream.get_mut(), "{request}")?;
        self.stream.get_mut().flush()?;
        loop {
            let mut reply = self.read()?;
            if let Some(result) = reply.get_mut("return") {
                return Ok(result.take());
            }
            if let Some(error) = reply.get("error") {
                let text = error["desc"].as_str().unwrap_or("unknown error");
                return Err(anyhow!("QEMU refused {command}: {text}"));
            }
            // Anything else is an event, which can arrive at any time.
        }
    }

    fn read(&mut self) -> Result<Value> {
        let mut line = String::new();
        let size = self.stream.read_line(&mut line);
        if size.context("QEMU did not answer")? == 0 {
            bail!("QEMU closed the connection");
        }
        Ok(serde_json::from_str(&line)?)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    struct Fake {
        replies: Cursor<&'static str>,
        sent: Vec<u8>,
    }

    impl Read for Fake {
        fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
            self.replies.read(buf)
        }
    }

    impl Write for Fake {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            self.sent.write(buf)
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    fn fake(replies: &'static str) -> Fake {
        Fake {
            replies: Cursor::new(replies),
            sent: Vec::new(),
        }
    }

    #[test]
    fn skips_events_and_returns_results() {
        let mut qmp = Qmp::handshake(fake(concat!(
            "{\"QMP\":{}}\n",
            "{\"return\":{}}\n",
            "{\"event\":\"RESET\"}\n",
            "{\"return\":{\"status\":\"running\"}}\n"
        )))
        .unwrap();
        let status = qmp.run("query-status", json!({})).unwrap();
        assert_eq!(status["status"], "running");
        let sent = String::from_utf8(qmp.stream.get_ref().sent.clone()).unwrap();
        assert!(sent.lines().nth(1).unwrap().contains("query-status"));
    }

    #[test]
    fn reports_errors_and_hangups() {
        let mut qmp = Qmp::handshake(fake(concat!(
            "{\"QMP\":{}}\n",
            "{\"return\":{}}\n",
            "{\"error\":{\"desc\":\"nope\"}}\n"
        )))
        .unwrap();
        let error = qmp.run("x", json!({})).unwrap_err();
        assert!(error.to_string().contains("nope"));
        assert!(qmp.run("x", json!({})).is_err());
    }
}
