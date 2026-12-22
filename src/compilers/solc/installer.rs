//! Solc installer - downloads and verifies static binaries.

use std::fs;
#[cfg(unix)]
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use anyhow::{Context, Result, bail, ensure};
use serde::Deserialize;
use sha2::{Digest, Sha256};
use tracing::info;

/// Serializes solc installation within the process so concurrent compilations
/// do not download and replace the same binary at once.
static INSTALL_LOCK: Mutex<()> = Mutex::new(());

/// Ensures a `solc` binary for a given version is installed.
#[derive(Clone, Debug)]
pub struct SolcInstaller {
    version: String,
    root: PathBuf,
}

impl SolcInstaller {
    pub fn new(version: impl Into<String>) -> Self {
        Self {
            version: version.into(),
            root: PathBuf::from("."),
        }
    }

    pub fn with_root(mut self, root: impl AsRef<Path>) -> Self {
        self.root = root.as_ref().to_path_buf();
        self
    }

    pub fn binary_path(&self) -> PathBuf {
        self.root
            .join(".ripfuzz/bin")
            .join(format!("solc-{}", self.version))
    }

    pub fn ensure_installed(&self) -> Result<()> {
        let _guard = INSTALL_LOCK
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        let binary_path = self.binary_path();

        // 1. Reuse the binary when it is already installed.
        if binary_path.is_file() {
            info!("using existing solc {}", self.version);
            return Ok(());
        }

        // 2. Detect the platform and fetch the release list.
        let platform = detect_platform()?;
        let list_url = format!("https://binaries.soliditylang.org/{platform}/list.json");

        info!("downloading solc {} list for {platform}", self.version);

        let mut list_resp = ureq::get(&list_url)
            .call()
            .with_context(|| format!("failed to fetch solc list for {platform}"))?;
        let list_text = list_resp
            .body_mut()
            .read_to_string()
            .context("failed to read solc list")?;

        let list: SolcList =
            serde_json::from_str(&list_text).context("failed to parse solc list")?;

        // 3. Find the release build for the requested version.
        let build = list
            .builds
            .iter()
            .find(|b| b.version == self.version)
            .with_context(|| format!("solc version {} not found for {platform}", self.version))?;

        // 4. Download the binary.
        let bin_url = format!(
            "https://binaries.soliditylang.org/{platform}/{}",
            build.path.display()
        );

        info!("downloading solc {} from {bin_url}", self.version);

        let mut bin_resp = ureq::get(&bin_url)
            .call()
            .with_context(|| format!("failed to download solc {}", self.version))?;

        let bytes = bin_resp
            .body_mut()
            .with_config()
            .limit(50 * 1024 * 1024)
            .read_to_vec()
            .context("failed to read solc binary")?;

        // 5. Verify the sha256 checksum.
        let mut hasher = Sha256::new();
        hasher.update(&bytes);
        let hash = hasher.finalize();
        let hash_hex = format!("0x{}", hex::encode(hash));
        let expected = build.sha256.to_lowercase();
        let got = hash_hex.to_lowercase();
        ensure!(
            got == expected,
            "sha256 mismatch for solc {}: expected {expected}, got {got}",
            self.version
        );

        // 6. Save the binary atomically so concurrent compilations never
        //    truncate an executable that another process is running.
        write_binary(&binary_path, &bytes)?;

        info!("saved solc {} to {}", self.version, binary_path.display());

        Ok(())
    }
}

/// Writes `bytes` to `path` through a unique temporary file and atomic rename.
fn write_binary(path: impl AsRef<Path>, bytes: &[u8]) -> Result<()> {
    let path = path.as_ref();

    // 1. Ensure the binary directory exists.
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).context("failed to create bin dir")?;
    }

    // 2. Write to a unique sibling temporary file so an existing executable is
    //    never truncated in place.
    let file_name = path
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("solc");
    let temp_path = path.with_file_name(format!(".{file_name}.{}.tmp", fastrand::u64(..)));

    // 3. Make the temporary file executable before publishing it.
    let result = (|| -> Result<()> {
        fs::write(&temp_path, bytes)?;

        #[cfg(unix)]
        {
            let mut perm = fs::metadata(&temp_path)?.permissions();
            perm.set_mode(0o755);
            fs::set_permissions(&temp_path, perm)?;
        }

        fs::rename(&temp_path, path)?;
        Ok(())
    })();

    // 4. Remove the temporary file when any step fails.
    if result.is_err() {
        let _ = fs::remove_file(&temp_path);
    }

    result.with_context(|| format!("failed to write {}", path.display()))
}

#[derive(Debug, Deserialize)]
struct SolcList {
    builds: Vec<SolcBuild>,
}

#[derive(Debug, Deserialize)]
struct SolcBuild {
    path: PathBuf,
    version: String,
    sha256: String,
}

fn detect_platform() -> Result<String> {
    let os = std::env::consts::OS;
    let arch = std::env::consts::ARCH;
    let platform = match (os, arch) {
        ("linux", "x86_64") => "linux-amd64",
        ("linux", "x86") => "linux-amd64",
        ("linux", "aarch64") => "linux-arm64",
        ("linux", "arm") => "linux-arm64",
        ("macos", "x86_64") => "macosx-amd64",
        ("macos", "aarch64") => "macosx-amd64",
        _ => bail!("unsupported platform {os}/{arch} for solc download"),
    };
    Ok(platform.to_owned())
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use std::fs;
    use std::io::ErrorKind;
    use std::os::unix::fs::PermissionsExt;
    use std::process::{Child, Command, Stdio};
    use std::thread;
    use std::time::{Duration, Instant};

    use super::*;

    /// Spawns the copied shell, retrying while a concurrent fork still holds a
    /// write descriptor to the executable.
    fn spawn_shell(binary: impl AsRef<Path>, ready: impl AsRef<Path>) -> Child {
        // 1. Retry a bounded number of times while the executable is busy.
        for _ in 0..50 {
            match Command::new(binary.as_ref())
                .arg("-c")
                .arg("touch \"$READY\"; read _")
                .env("READY", ready.as_ref())
                .stdin(Stdio::piped())
                .spawn()
            {
                Ok(child) => return child,
                Err(err) if err.kind() == ErrorKind::ExecutableFileBusy => {
                    thread::sleep(Duration::from_millis(10));
                }
                Err(err) => panic!("failed to spawn copied shell: {err}"),
            }
        }

        // 2. Fail loudly when the executable never becomes available.
        panic!("copied shell stayed busy for 500ms");
    }

    #[test]
    fn write_binary_replaces_a_running_executable() {
        // 1. Copy a shell binary so the test can keep it executing while
        //    replacing it.
        let dir = tempfile::tempdir().unwrap();
        let binary = dir.path().join("solc-running");
        fs::copy("/bin/sh", &binary).unwrap();
        let ready = dir.path().join("ready");
        let mut child = spawn_shell(&binary, &ready);

        // 2. Wait until the child is running the copied binary.
        let deadline = Instant::now() + Duration::from_secs(2);
        while !ready.exists() {
            assert!(Instant::now() < deadline, "child did not start");
            thread::sleep(Duration::from_millis(10));
        }

        // 3. Replace the executing binary, which fails with ETXTBSY when the
        //    destination is truncated in place.
        let replacement = b"#!/bin/sh\nexit 0\n";
        write_binary(&binary, replacement).unwrap();
        child.kill().unwrap();
        child.wait().unwrap();

        // 4. Assert the replacement is in place with executable permissions
        //    and no temporary files remain.
        assert_eq!(fs::read(&binary).unwrap(), replacement);
        let mode = fs::metadata(&binary).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o755);
        let entries: Vec<String> = fs::read_dir(dir.path())
            .unwrap()
            .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
            .filter(|name| name != "solc-running" && name != "ready")
            .collect();
        assert_eq!(entries, Vec::<String>::new());
    }
}
