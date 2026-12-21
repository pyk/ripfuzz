//! `fetch` CLI command implementation.

use std::path::PathBuf;

use anyhow::Result;
use clap::Parser;
use tracing::info;

use crate::config::{Config, Dependency};
use crate::dependencies::Fetcher;
use crate::logger::Logger;

/// Fetch and install a dependency from a tarball URL.
#[derive(Debug, Parser)]
pub struct Command {
    /// Name to register the dependency under.
    #[arg(value_name = "NAME")]
    pub name: String,

    /// URL of the tar.gz archive to fetch.
    #[arg(value_name = "URL")]
    pub url: String,

    /// Path to the ripfuzz config file.
    #[arg(long, default_value = "ripfuzz.toml", value_name = "PATH")]
    pub config: PathBuf,

    /// Project root directory.
    #[arg(long, default_value = ".", value_name = "PATH")]
    pub root: PathBuf,

    /// Suppress terminal log output.
    #[arg(short = 'q', long)]
    pub quiet: bool,

    /// Log verbosity level.
    #[arg(long, default_value = "info", value_name = "LEVEL")]
    pub log_level: tracing::Level,
}

impl Command {
    pub fn run(&self) -> Result<()> {
        // 1. Initialize logging.
        Logger::new()
            .with_root(&self.root)
            .with_quiet(self.quiet)
            .with_level(self.log_level)
            .init()?;

        // 2. Load configuration relative to the project root.
        let root = self.root.clone();
        let config_path = root.join(&self.config);
        let config = Config::new().with_root(&root).load(&self.config)?;

        // 3. Download the dependency archive and hash it.
        let fetcher = Fetcher::new(&self.name, &self.url).with_root(&root);
        let download = fetcher.download()?;
        info!("dependency {} hash {}", self.name, download.hash());

        // 4. Report a changed hash instead of erroring, so re-running `fetch`
        //    against a moving URL updates the pin. The rewritten config in
        //    step 6 records the downloaded hash.
        if let Some(existing) = config.dependencies.get(&self.name)
            && existing.hash != download.hash()
        {
            info!(
                "dependency {} hash changed from {} to {}, updating {}",
                self.name,
                existing.hash,
                download.hash(),
                self.config.display()
            );
        }

        // 5. Extract the archive into `.ripfuzz/dependencies/<name>`.
        fetcher.install(&download)?;

        // 6. Record the dependency in the configured config file.
        let dependency = Dependency {
            url: self.url.clone(),
            hash: download.hash().to_owned(),
        };
        Config::record_dependency(&config_path, &self.name, dependency)?;
        info!(
            "dependency {} recorded in {}",
            self.name,
            self.config.display()
        );

        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::io::{ErrorKind, Read, Write};
    use std::net::TcpListener;
    use std::thread;
    use std::time::{Duration, Instant};

    use flate2::{Compression, write::GzEncoder};
    use multihash::Multihash;
    use sha2::{Digest, Sha256};

    use super::*;

    /// Builds a minimal tar.gz archive with one dependency source file.
    fn tarball() -> Vec<u8> {
        // 1. Build the tar archive with a single source file.
        let content = "// std\n";
        let mut builder = tar::Builder::new(Vec::new());
        let mut header = tar::Header::new_gnu();
        header.set_size(content.len() as u64);
        header.set_mode(0o644);
        header.set_cksum();
        builder
            .append_data(&mut header, "lib-main/src/std.sol", content.as_bytes())
            .unwrap();

        // 2. Gzip the tar archive.
        let mut encoder = GzEncoder::new(Vec::new(), Compression::default());
        encoder.write_all(&builder.into_inner().unwrap()).unwrap();
        encoder.finish().unwrap()
    }

    /// Serves one HTTP response with `body` and returns its URL.
    fn serve(body: Vec<u8>) -> String {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let addr = listener.local_addr().unwrap();

        // 1. Accept the request from a worker thread so the test can drive the
        //    command on the main thread.
        thread::spawn(move || {
            let deadline = Instant::now() + Duration::from_secs(5);
            let (mut stream, _) = loop {
                match listener.accept() {
                    Ok(pair) => break pair,
                    Err(err) if err.kind() == ErrorKind::WouldBlock => {
                        assert!(
                            Instant::now() < deadline,
                            "timed out waiting for fetch request"
                        );
                        thread::sleep(Duration::from_millis(10));
                    }
                    Err(err) => panic!("failed to accept request: {err}"),
                }
            };

            // 2. Read the request headers and write the archive response.
            let mut request = [0u8; 2048];
            let read = stream.read(&mut request).unwrap();
            assert!(read > 0, "request headers were empty");
            let headers = format!(
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                body.len()
            );
            stream.write_all(headers.as_bytes()).unwrap();
            stream.write_all(&body).unwrap();
            stream.flush().unwrap();
        });

        format!("http://{addr}/lib.tar.gz")
    }

    #[test]
    fn run_uses_the_configured_root_and_config_path() {
        // 1. Create a project under a non-current root with a custom config.
        let dir = tempfile::tempdir().unwrap();
        let config_path = dir.path().join("custom.toml");
        fs::write(&config_path, "[solc]\nversion = \"0.8.36\"\n").unwrap();
        let archive = tarball();
        let expected_hash = {
            let digest = Sha256::digest(&archive);
            let multihash = Multihash::<64>::wrap(0x12, &digest).unwrap();
            format!("0x{}", hex::encode(multihash.to_bytes()))
        };
        let url = serve(archive);

        // 2. Run fetch with the root and config flags.
        Command {
            name: "lib".to_owned(),
            url: url.clone(),
            config: PathBuf::from("custom.toml"),
            root: dir.path().to_path_buf(),
            quiet: true,
            log_level: tracing::Level::INFO,
        }
        .run()
        .unwrap();

        // 3. Assert extraction happened under the root and the dependency was
        //    recorded in the configured config file.
        assert!(
            dir.path()
                .join(".ripfuzz/dependencies/lib/src/std.sol")
                .is_file()
        );
        let content = fs::read_to_string(&config_path).unwrap();
        let config = Config::parse(&content).unwrap();
        assert_eq!(
            config.dependencies.get("lib"),
            Some(&Dependency {
                url,
                hash: expected_hash,
            })
        );
    }
}
