//! Builds apps inside the VM and opens the result.
//!
//! Compiling needs a lot of RAM and tools, so it runs on a separate build disk.
//! Only the finished app moves on to the small, clean VM used for testing.

use std::fs::{self, File};
use std::io::{BufWriter, Write};
use std::path::{Path, PathBuf};
use std::process::Stdio;

use anyhow::{Context, Result, bail, ensure};

use crate::apps;
use crate::config::App;
use crate::process;
use crate::ssh::quote;
use crate::vm::{Disk, Vm};

/// Build results and downloads, kept in the VM between builds.
const CACHES: &str = "--exclude=target --exclude=node_modules --exclude=.venv --exclude=.next";

impl Vm {
    fn package(&self, name: &str) -> PathBuf {
        self.dir.join("apps").join(format!("{name}.tar"))
    }

    fn app(&self, name: &str) -> Result<&App> {
        let app = self.config.apps.get(name);
        app.with_context(|| format!("no app called {name} in cabin.toml"))
    }

    /// Builds an app and keeps the finished files. Returns the log file.
    pub fn build(&self, name: &str) -> Result<PathBuf> {
        let app = self.app(name)?;
        let source = self.source(name, app)?;
        let files = source_files(&source, &app.exclude)?;
        ensure!(!files.is_empty(), "{} has no files", source.display());
        for dir in ["apps", "logs"] {
            fs::create_dir_all(self.dir.join(dir))?;
        }
        let log = self.dir.join("logs").join(format!("build-{name}.log"));

        self.up(self.config.vm.build_mb, Disk::Build)?;
        let built = self.build_in_vm(name, app, &source, &files, &log);
        // Always give the RAM back, also after a failed build.
        let stopped = self.down();
        built?;
        stopped?;
        Ok(log)
    }

    fn build_in_vm(
        &self,
        name: &str,
        app: &App,
        source: &Path,
        files: &[String],
        log: &Path,
    ) -> Result<()> {
        let mut out = File::create(log)?;
        let toolchain = include_str!("../../../guest/toolchain.sh").replace('\r', "");
        let script = format!(
            "new={}; test \"$(cat .toolchain 2>/dev/null)\" = \"$new\" && exit 0; \
             printf %s \"$new\" > toolchain.sh && bash toolchain.sh && printf %s \"$new\" > .toolchain",
            quote(&toolchain)
        );
        self.logged(&script, &mut out, log)
            .context("could not install the build tools")?;

        // Comparing contents keeps old timestamps, so unchanged code is not rebuilt.
        let script = format!(
            "set -e; rm -rf incoming; mkdir -p incoming src/{name}; tar -xf - -C incoming; \
             rsync -rpc --delete {CACHES} incoming/ src/{name}/; rm -rf incoming"
        );
        self.send(&script, |pipe| write_tar(source, files, pipe))
            .context("could not copy the source into the VM")?;

        let script = format!(
            "source ~/.cargo/env; cd src/{name} && bash -euo pipefail -c {}",
            quote(&app.build)
        );
        self.logged(&script, &mut out, log)?;

        let list: Vec<_> = app.files.iter().map(|f| quote(f)).collect();
        let package = self.package(name);
        let partial = package.with_extension("partial");
        let status = self
            .ssh(&format!("tar -C src/{name} -cf - {}", list.join(" ")))?
            .stdin(Stdio::null())
            .stdout(File::create(&partial)?)
            .status()?;
        ensure!(
            status.success(),
            "the build did not produce {:?}",
            app.files
        );
        fs::rename(partial, package)?;
        Ok(())
    }

    /// Copies a built app into the running VM and starts it.
    pub fn open(&self, name: &str) -> Result<()> {
        let app = self.app(name)?;
        let package = self.package(name);
        ensure!(package.is_file(), "run `cabin build {name}` first");
        // Stop an earlier run before its files are replaced.
        self.output(&apps::stop(name)?)?;
        let script =
            format!("set -e; rm -rf apps/{name}; mkdir -p apps/{name}; tar -xf - -C apps/{name}");
        self.send(&script, |pipe| {
            std::io::copy(&mut File::open(&package)?, pipe)?;
            Ok(())
        })?;
        let command = format!("cd apps/{name} && {}", app.run);
        self.output(&apps::launch(name, &command)?)?;
        Ok(())
    }

    /// The folder on the PC that holds the app's source.
    fn source(&self, name: &str, app: &App) -> Result<PathBuf> {
        if let Some(path) = &app.path {
            ensure!(path.is_dir(), "{} does not exist", path.display());
            return Ok(path.clone());
        }
        let repo = app.repo.as_deref().context("the app has no source")?;
        // Test Cabin's own copy, so it is safe to overwrite.
        let copy = self.dir.join("src").join(name);
        if copy.join(".git").is_dir() {
            git(&copy, &["fetch", "-q", "--depth=1", "origin", "HEAD"])?;
            git(&copy, &["reset", "-q", "--hard", "FETCH_HEAD"])?;
            git(&copy, &["clean", "-qfd"])?;
        } else {
            let status = process::command("gh")
                .args(["repo", "clone", repo])
                .arg(&copy)
                .args(["--", "-q", "--depth=1"])
                .status()
                .context("could not run the GitHub CLI")?;
            ensure!(status.success(), "could not download {repo}");
        }
        Ok(copy)
    }

    /// Runs a script in the VM and writes everything it prints to the log.
    fn logged(&self, script: &str, out: &mut File, log: &Path) -> Result<()> {
        let status = self
            .ssh(&format!("exec 2>&1; {script}"))?
            .stdin(Stdio::null())
            .stdout(out.try_clone()?)
            .stderr(out.try_clone()?)
            .status()?;
        if !status.success() {
            let text = String::from_utf8_lossy(&fs::read(log)?).into_owned();
            let lines: Vec<_> = text.lines().collect();
            let tail = lines[lines.len().saturating_sub(15)..].join("\n");
            bail!("the build failed; full log in {}\n{tail}", log.display());
        }
        Ok(())
    }

    /// Runs a script in the VM and feeds its input.
    fn send(&self, script: &str, feed: impl FnOnce(&mut dyn Write) -> Result<()>) -> Result<()> {
        let mut child = self
            .ssh(script)?
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .spawn()?;
        let mut pipe = BufWriter::new(child.stdin.take().context("no input pipe")?);
        let fed = feed(&mut pipe).and_then(|()| Ok(pipe.flush()?));
        drop(pipe);
        let out = child.wait_with_output()?;
        let error = String::from_utf8_lossy(&out.stderr);
        ensure!(out.status.success(), "the VM reported: {}", error.trim());
        fed
    }
}

fn git(dir: &Path, args: &[&str]) -> Result<Vec<u8>> {
    let out = process::command("git")
        .arg("-C")
        .arg(dir)
        .args(args)
        .output()
        .context("could not run git")?;
    let error = String::from_utf8_lossy(&out.stderr);
    ensure!(out.status.success(), "git failed: {}", error.trim());
    Ok(out.stdout)
}

/// Everything git knows or would add, so unsaved work is included and ignored
/// files are not.
fn source_files(dir: &Path, exclude: &[String]) -> Result<Vec<String>> {
    let out = git(
        dir,
        &[
            "ls-files",
            "-z",
            "-co",
            "--exclude-standard",
            "--deduplicate",
        ],
    )?;
    Ok(String::from_utf8(out)?
        .split_terminator('\0')
        .filter(|file| !may_hold_secrets(file))
        .filter(|file| !exclude.iter().any(|e| Path::new(file).starts_with(e)))
        // Deleted files stay listed until the deletion is committed.
        .filter(|file| dir.join(file).is_file())
        .map(str::to_owned)
        .collect())
}

/// Passwords and keys never enter the VM, even when git does not ignore them.
fn may_hold_secrets(file: &str) -> bool {
    let name = file.rsplit('/').next().unwrap_or(file).to_lowercase();
    name.starts_with(".env")
        || name.starts_with("id_rsa")
        || name.starts_with("id_ed25519")
        || name.starts_with("credentials")
        || name == ".npmrc"
        || [".pem", ".key", ".pfx", ".p12"]
            .iter()
            .any(|end| name.ends_with(end))
}

fn write_tar(dir: &Path, files: &[String], out: &mut dyn Write) -> Result<()> {
    let mut tar = tar::Builder::new(out);
    for name in files {
        let mut file =
            File::open(dir.join(name)).with_context(|| format!("could not read {name}"))?;
        let mut header = tar::Header::new_gnu();
        header.set_size(file.metadata()?.len());
        // Windows does not store which files are programs.
        header.set_mode(0o755);
        tar.append_data(&mut header, name, &mut file)?;
    }
    tar.finish()?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn secrets_stay_on_the_pc() {
        for file in [".env", "a/.env.local", "x/id_rsa", "a/server.KEY", ".npmrc"] {
            assert!(may_hold_secrets(file), "{file}");
        }
        for file in ["src/main.rs", "src/env.ts", "keyboard.rs"] {
            assert!(!may_hold_secrets(file), "{file}");
        }
    }

    #[test]
    fn lists_and_packs_source_files() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR"));
        let files = source_files(root, &["src/vm.rs".into()]).unwrap();
        assert!(files.contains(&"src/builds.rs".to_owned()));
        assert!(!files.contains(&"src/vm.rs".to_owned()));

        let mut packed = Vec::new();
        write_tar(root, &files, &mut packed).unwrap();
        let mut archive = tar::Archive::new(packed.as_slice());
        assert_eq!(archive.entries().unwrap().count(), files.len());
    }
}
