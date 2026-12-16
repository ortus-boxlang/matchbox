//! Chooses the runner a native build starts from.
//!
//! A native build is a runner (the VM without a compiler) with the program attached. This MatchBox embeds the
//! runner of its own platform. A runner for another platform (`--platform`) is downloaded once from the MatchBox
//! downloads site, checked against the sha256 in that release's `version.json`, and kept in the MatchBox home
//! (`runners/<version>/`). `--runner <file>` names a runner file directly and never touches the network.
//! [`crate::payload_check`] and the payload formats live elsewhere: this module only decides which bytes to use.

use anyhow::{Context, Result, bail};
use matchbox_vm::{bundle::hash, platform::Platform};
use std::{
    fs,
    path::{Path, PathBuf},
};

/// Where MatchBox releases are published; each release has a folder named after its version.
const DOWNLOADS: &str = "https://downloads.ortussolutions.com/ortussolutions/matchbox";

/// The runner of a native build.
pub struct Runner {
    /// The platform the runner is for; `None` for the embedded runner of a host that has no published platform.
    pub platform: Option<Platform>,
    /// The runner executable.
    pub bytes: Vec<u8>,
}

/// What `--platform` and `--runner` asked for.
#[derive(Clone, Debug, Default)]
pub struct RunnerRequest {
    /// `--platform`: the platform to build for; the host platform when absent.
    pub platform: Option<Platform>,
    /// `--runner`: a runner file to use instead of the embedded or downloaded one.
    pub file: Option<PathBuf>,
}

/// Where a platform's runner comes from, as `--list-platforms` shows it.
enum Source {
    /// Built into this MatchBox.
    Embedded,
    /// Downloaded earlier and kept in the MatchBox home.
    Cached,
    /// Downloaded the first time it is needed.
    Download,
}

/// Returns the runner a native build starts from.
///
/// # Errors
///
/// Fails when `--runner` names a file that is not an ELF, PE or Mach-O executable or is for another platform than
/// `--platform`, or when a runner has to be downloaded and cannot be: no network, an unknown release, or a
/// download that does not match its published sha256. `home` is only needed for a runner of another platform
/// (the cache): building for this machine works without it, as a library caller that has not started the runtime does.
pub fn resolve(request: &RunnerRequest, home: Option<&Path>) -> Result<Runner> {
    if let Some(file) = &request.file {
        let bytes = fs::read(file).with_context(|| format!("cannot read the runner {}", file.display()))?;
        let platform = Platform::of_executable(&bytes).with_context(|| format!("{} is not a MatchBox runner", file.display()))?;
        if let Some(wanted) = request.platform.filter(|wanted| *wanted != platform) {
            bail!("--platform {wanted} does not match the runner {}, which is for {platform}", file.display());
        }
        return Ok(Runner { platform: Some(platform), bytes });
    }
    let host = Platform::host();
    match request.platform {
        Some(platform) if Some(platform) != host => {
            let home = home.context("the MatchBox home is not available: set MATCHBOX_HOME")?;
            Ok(Runner { platform: Some(platform), bytes: cached_or_download(platform, home)? })
        }
        _ => Ok(Runner { platform: host, bytes: crate::stubs::get_stub("host")?.to_vec() }),
    }
}

/// Describes where each platform's runner comes from, one platform per line, for `--list-platforms`.
pub fn describe(home: Option<&Path>) -> String {
    let mut out = format!("{:<16}{}\n", "PLATFORM", "RUNNER");
    for platform in Platform::ALL {
        let source = if Some(platform) == Platform::host() {
            Source::Embedded
        } else if home.is_some_and(|home| cache_path(platform, home).is_file()) {
            Source::Cached
        } else {
            Source::Download
        };
        let text = match source {
            Source::Embedded => "embedded (host)".to_string(),
            Source::Cached => format!("cached ({})", build_version()),
            Source::Download => "downloads on first use".to_string(),
        };
        out.push_str(&format!("{:<16}{text}\n", platform.to_string()));
    }
    out
}

/// The version of this MatchBox build, such as `1.0.0-snapshot+355`.
fn build_version() -> &'static str {
    env!("MATCHBOX_BUILD_VERSION")
}

/// The file a platform's downloaded runner is kept in.
fn cache_path(platform: Platform, home: &Path) -> PathBuf {
    home.join("runners").join(build_version()).join(platform.runner_file())
}

/// Reads the platform's runner from the cache, downloading it into the cache first when it is not there.
fn cached_or_download(platform: Platform, home: &Path) -> Result<Vec<u8>> {
    let path = cache_path(platform, home);
    if let Ok(bytes) = fs::read(&path) {
        if Platform::of_executable(&bytes).ok() == Some(platform) {
            return Ok(bytes);
        }
        // a damaged cache entry is replaced
    }
    println!("Downloading the runner for {platform}...");
    let bytes = download_runner(DOWNLOADS, build_version(), platform, &|url| {
        matchbox_vm::plugins::download(url).map_err(anyhow::Error::msg)
    })?;
    let folder = path.parent().context("the runner cache has no folder")?;
    fs::create_dir_all(folder)?;
    let partial = folder.join(format!(".{}.partial", platform.runner_file()));
    fs::write(&partial, &bytes)?;
    fs::rename(&partial, &path)?;
    Ok(bytes)
}

/// Downloads the runner for `platform` that belongs to the release `version`, checking it against the sha256 in
/// the release's `version.json`.
///
/// `get` fetches a URL. The release folder is named after the version without its build number, and its
/// `version.json` must describe exactly this build: a snapshot folder is replaced by every new snapshot, and a
/// runner of another build cannot read this build's programs.
///
/// # Errors
///
/// Fails when `version.json` cannot be fetched or read, describes another build, does not list the runner, or
/// when the runner cannot be fetched or does not match its sha256.
fn download_runner(
    downloads: &str,
    version: &str,
    platform: Platform,
    get: &dyn Fn(&str) -> Result<Vec<u8>>,
) -> Result<Vec<u8>> {
    let folder = format!("{downloads}/{}", version.split('+').next().unwrap_or(version));
    let info: serde_json::Value = serde_json::from_slice(&get(&format!("{folder}/version.json")).with_context(|| format!("cannot fetch {folder}/version.json"))?)
        .context("version.json is not valid JSON")?;
    let published = info["build_version"].as_str().unwrap_or_default();
    if published != version {
        bail!(
            "the published release is {published}, but this MatchBox is {version}: use --runner with a runner file of this build"
        );
    }
    let file = platform.runner_file();
    let sha256 = info["artifacts"]
        .as_array()
        .and_then(|artifacts| artifacts.iter().find(|a| a["file"] == file.as_str()))
        .and_then(|a| a["sha256"].as_str())
        .with_context(|| format!("release {version} publishes no runner for {platform}"))?;
    let bytes = get(&format!("{folder}/{file}")).with_context(|| format!("cannot download {file}"))?;
    if hash(&bytes) != sha256 {
        bail!("{file} does not match its published sha256: the download is damaged or was changed");
    }
    if Platform::of_executable(&bytes).ok() != Some(platform) {
        bail!("{file} is not a runner for {platform}");
    }
    Ok(bytes)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A tiny ELF header for aarch64, standing in for a runner.
    fn elf_aarch64() -> Vec<u8> {
        let mut elf = vec![0u8; 64];
        elf[..4].copy_from_slice(b"\x7fELF");
        elf[4] = 2;
        elf[5] = 1;
        elf[18..20].copy_from_slice(&0xb7u16.to_le_bytes());
        elf
    }

    /// A fake downloads site holding `runner` under `runner-linux-aarch64`, published as `build`.
    fn site(build: &str, runner: Vec<u8>, sha256: String) -> impl Fn(&str) -> Result<Vec<u8>> {
        let info = serde_json::json!({
            "build_version": build,
            "artifacts": [{"file": "runner-linux-aarch64", "sha256": sha256}],
        });
        move |url: &str| match url {
            "https://example.test/m/1.0.0-snapshot/version.json" => Ok(info.to_string().into_bytes()),
            "https://example.test/m/1.0.0-snapshot/runner-linux-aarch64" => Ok(runner.clone()),
            other => bail!("unexpected request for {other}"),
        }
    }

    fn linux_aarch64() -> Platform {
        "linux-aarch64".parse().unwrap()
    }

    #[test]
    fn a_runner_is_downloaded_from_the_folder_of_its_version_and_checked() {
        let runner = elf_aarch64();
        let get = site("1.0.0-snapshot+355", runner.clone(), hash(&runner));
        let bytes = download_runner("https://example.test/m", "1.0.0-snapshot+355", linux_aarch64(), &get).unwrap();
        assert_eq!(bytes, runner);
    }

    #[test]
    fn a_download_that_does_not_match_its_sha256_is_refused() {
        let runner = elf_aarch64();
        let get = site("1.0.0-snapshot+355", runner, hash(b"something else"));
        let error = download_runner("https://example.test/m", "1.0.0-snapshot+355", linux_aarch64(), &get).unwrap_err();
        assert!(error.to_string().contains("sha256"), "{error}");
    }

    #[test]
    fn a_release_of_another_build_is_refused() {
        let runner = elf_aarch64();
        let get = site("1.0.0-snapshot+356", runner.clone(), hash(&runner));
        let error = download_runner("https://example.test/m", "1.0.0-snapshot+355", linux_aarch64(), &get).unwrap_err();
        assert!(error.to_string().contains("use --runner"), "{error}");
    }

    #[test]
    fn a_runner_file_sets_the_platform_and_must_agree_with_platform() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("runner");
        fs::write(&file, elf_aarch64()).unwrap();
        let runner = resolve(&RunnerRequest { platform: None, file: Some(file.clone()) }, Some(dir.path())).unwrap();
        assert_eq!(runner.platform, Some(linux_aarch64()));
        let wrong = RunnerRequest { platform: Some("windows-x86_64".parse().unwrap()), file: Some(file) };
        assert!(resolve(&wrong, Some(dir.path())).err().unwrap().to_string().contains("does not match"));
    }

    #[test]
    fn the_runner_of_this_machine_needs_no_home_but_another_platform_does() {
        let host = resolve(&RunnerRequest::default(), None).unwrap();
        assert_eq!(host.platform, Platform::host());
        let other = Platform::ALL.into_iter().find(|p| Some(*p) != Platform::host()).unwrap();
        let error = resolve(&RunnerRequest { platform: Some(other), file: None }, None).err().unwrap();
        assert!(error.to_string().contains("MatchBox home"), "{error}");
    }

    #[test]
    fn the_listing_names_every_platform_and_marks_the_host() {
        let dir = tempfile::tempdir().unwrap();
        let text = describe(Some(dir.path()));
        for platform in Platform::ALL {
            assert!(text.contains(&platform.to_string()), "{text}");
        }
        if Platform::host().is_some() {
            assert!(text.contains("embedded (host)"), "{text}");
        }
        assert!(text.contains("downloads on first use"), "{text}");
    }
}
