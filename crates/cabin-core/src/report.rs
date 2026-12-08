//! Records what happened during a test and turns it into a report.

use std::fmt::Write as _;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Kind {
    Start,
    /// A command that was run, such as a click.
    Action,
    /// A judgement about what the app did.
    Check,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct Step {
    /// Seconds since 1970.
    pub time: u64,
    pub kind: Kind,
    pub text: String,
    pub ok: bool,
    /// A picture in the report's folder.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub screenshot: Option<String>,
}

#[derive(Debug, Serialize)]
pub struct Summary {
    pub report: PathBuf,
    pub passed: usize,
    pub failed: usize,
}

/// Test reports, kept in `.cabin/reports`.
pub struct Reports {
    dir: PathBuf,
}

impl Reports {
    pub fn new(home: &Path) -> Self {
        Self {
            dir: home.join(".cabin").join("reports"),
        }
    }

    fn pointer(&self) -> PathBuf {
        self.dir.join("active")
    }

    /// The folder of the test that is being recorded.
    pub fn active(&self) -> Option<PathBuf> {
        let name = fs::read_to_string(self.pointer()).ok()?;
        Some(self.dir.join(name)).filter(|dir| dir.is_dir())
    }

    pub fn start(&self, name: &str) -> Result<PathBuf> {
        ensure!(
            !name.is_empty()
                && name
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_'),
            "the name may only use letters, digits, - and _"
        );
        ensure!(
            self.active().is_none(),
            "a test is already being recorded; run `cabin test finish` first"
        );
        let folder = format!("{}-{name}", now());
        let dir = self.dir.join(&folder);
        fs::create_dir_all(&dir)?;
        fs::write(self.pointer(), folder)?;
        self.add(Kind::Start, name, true, None)?;
        Ok(dir)
    }

    pub fn add(&self, kind: Kind, text: &str, ok: bool, shot: Option<String>) -> Result<()> {
        let dir = self.active().context("run `cabin test start NAME` first")?;
        let step = Step {
            time: now(),
            kind,
            text: text.to_owned(),
            ok,
            screenshot: shot,
        };
        let mut file = OpenOptions::new()
            .create(true)
            .append(true)
            .open(dir.join("steps.jsonl"))?;
        // One write, so that steps from two commands cannot mix.
        file.write_all(format!("{}\n", serde_json::to_string(&step)?).as_bytes())?;
        Ok(())
    }

    pub fn steps(dir: &Path) -> Result<Vec<Step>> {
        fs::read_to_string(dir.join("steps.jsonl"))?
            .lines()
            .map(|line| Ok(serde_json::from_str(line)?))
            .collect()
    }

    /// Ends the recording and writes `report.md`.
    pub fn finish(&self) -> Result<Summary> {
        let dir = self.active().context("no test is being recorded")?;
        let steps = Self::steps(&dir)?;
        let count = |ok: bool| {
            steps
                .iter()
                .filter(|s| s.kind == Kind::Check && s.ok == ok)
                .count()
        };
        let summary = Summary {
            report: dir.join("report.md"),
            passed: count(true),
            failed: count(false),
        };
        fs::write(&summary.report, render(&steps, &summary))?;
        fs::remove_file(self.pointer())?;
        Ok(summary)
    }
}

fn render(steps: &[Step], summary: &Summary) -> String {
    let start = steps.first().map_or(0, |s| s.time);
    let title = steps.first().map_or("test", |s| s.text.as_str());
    let mut out = format!(
        "# {title}\n\n{} checks passed, {} failed.\n",
        summary.passed, summary.failed
    );
    for step in steps {
        let time = step.time.saturating_sub(start);
        let text = step.text.replace(['\r', '\n'], " ");
        // Writing to a String cannot fail.
        let _ = match step.kind {
            Kind::Start => Ok(()),
            Kind::Action if step.ok => write!(out, "\n- {time}s `{text}`"),
            Kind::Action => write!(out, "\n- {time}s `{text}` (command failed)"),
            Kind::Check => {
                let mark = if step.ok { "PASS" } else { "FAIL" };
                write!(out, "\n\n**{mark}** ({time}s) {text}\n")
            }
        };
        if let Some(shot) = &step.screenshot {
            let _ = writeln!(out, "\n![]({shot})");
        }
    }
    out.push('\n');
    out
}

fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn records_a_test_and_writes_a_report() {
        let home = std::env::temp_dir().join(format!("cabin-report-{}", std::process::id()));
        let reports = Reports::new(&home);
        assert!(reports.add(Kind::Action, "click", true, None).is_err());
        assert!(reports.start("../x").is_err());

        reports.start("juxable").unwrap();
        assert!(reports.start("again").is_err());
        reports.add(Kind::Action, "click 1 2", true, None).unwrap();
        reports
            .add(Kind::Check, "it plays", false, Some("1.png".into()))
            .unwrap();
        let summary = reports.finish().unwrap();
        assert_eq!((summary.passed, summary.failed), (0, 1));

        let text = fs::read_to_string(&summary.report).unwrap();
        for part in ["# juxable", "`click 1 2`", "**FAIL**", "![](1.png)"] {
            assert!(text.contains(part), "{part} is missing from {text}");
        }
        assert!(reports.active().is_none());
        fs::remove_dir_all(home).unwrap();
    }
}
