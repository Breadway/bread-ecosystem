use crate::track::Track;
use anyhow::{bail, Context, Result};
use minisign_verify::{PublicKey, Signature};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

const DEFAULT_BASE_URL: &str = "https://dl.breadway.dev";
const GITHUB_INDEX_BASE_URL: &str = "https://breadway.github.io/bread-ecosystem";
const CACHE_MAX_AGE: Duration = Duration::from_secs(24 * 3600);

/// Build the ordered index source URLs for `track`. An explicit
/// `BAKERY_INDEX_BASE_URL` overrides every track for local/staging testing
/// (e.g. serving a fake index from `python3 -m http.server`) without
/// rebuilding bakery, same pattern as `main.rs`'s `BAKERY_BIN_DIR` override.
/// Without the override, every track prefers its signed index on GitHub Pages
/// and falls back to the matching dl.breadway.dev index for old and unmigrated
/// packages.
fn index_urls_with(track: Track, base_override: Option<&str>) -> Vec<String> {
    if let Some(base) = base_override {
        return vec![match track {
            Track::Stable => format!("{base}/index.json"),
            Track::Beta | Track::Dev => format!("{base}/{}/index.json", track.as_str()),
        }];
    }
    let github_path = match track {
        Track::Stable => "index.json".to_string(),
        Track::Beta | Track::Dev => format!("{}/index.json", track.as_str()),
    };
    let dl_path = match track {
        Track::Stable => "index.json".to_string(),
        Track::Beta | Track::Dev => format!("{}/index.json", track.as_str()),
    };
    vec![
        format!("{GITHUB_INDEX_BASE_URL}/{github_path}"),
        format!("{DEFAULT_BASE_URL}/{dl_path}"),
    ]
}

fn index_urls(track: Track) -> Vec<String> {
    let override_base = std::env::var("BAKERY_INDEX_BASE_URL").ok();
    index_urls_with(track, override_base.as_deref())
}

fn sig_url(index_url: &str) -> String {
    format!("{index_url}.minisig")
}

/// The bakery index-signing public key.
///
/// The matching secret key is used offline (never on this machine, never in
/// this repo) to sign `index.json` with `minisign` as part of publishing a
/// new index; see `scripts/gen-index.sh`. Every fetch of `index.json`, and
/// every load of the on-disk cache, must verify against this key before the
/// bytes are trusted or parsed. This is the single control point: the
/// per-artifact `sha256` fields and `post_install` hook strings all live
/// inside `index.json` itself, so a valid signature transitively covers them.
const PUBKEY: &str = "RWTBR8w/IJ+jaylOv80b52DzekKbSR2CvOVGvzB0ipGBaMhJPAOiEWq8";

/// Verify `bytes` against `sig_text` (the contents of an `index.json.minisig`
/// file) using the pinned [`PUBKEY`]. Returns an error on any failure:
/// missing/malformed signature, wrong key, or a hash mismatch.
fn verify_index_signature(bytes: &[u8], sig_text: &str) -> Result<()> {
    verify_against_key(bytes, sig_text, PUBKEY)
}

/// Verify `bytes` against a minisign `sig_text` using an arbitrary base64
/// public key. Split out from [`verify_index_signature`] purely so tests can
/// exercise the verification logic with a throwaway keypair instead of the
/// real production key.
fn verify_against_key(bytes: &[u8], sig_text: &str, pubkey_b64: &str) -> Result<()> {
    let public_key = PublicKey::from_base64(pubkey_b64).context("public key is malformed")?;
    let signature =
        Signature::decode(sig_text).context("index.json.minisig is malformed or unreadable")?;
    public_key
        .verify(bytes, &signature, false)
        .context("index.json failed signature verification against the pinned bakery key")
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct Binary {
    pub name: String,
    pub dl_url: String,
    pub github_url: String,
    pub sha256: String,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct Service {
    pub unit: String,
    pub enable: bool,
    /// SHA-256 of the unit file artifact. Required to verify the download in
    /// `install::install_service`, same as binaries; `index.json` carries it
    /// (and is itself minisign-signed, which is what makes it trustworthy).
    pub sha256: String,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct ConfigScaffold {
    pub dir: String,
    /// Example config filename, relative to the release artifact directory.
    pub example: Option<String>,
    /// SHA-256 of the example config artifact, when `example` is set.
    /// Verified in `install::scaffold_config` the same way binaries are.
    #[serde(default)]
    pub example_sha256: Option<String>,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct Package {
    pub name: String,
    pub description: String,
    pub version: String,
    pub binaries: Vec<Binary>,
    #[serde(default)]
    pub system_deps: Vec<String>,
    #[serde(default)]
    pub optional_system_deps: Vec<String>,
    #[serde(default)]
    pub bread_deps: Vec<String>,
    #[serde(default)]
    pub services: Vec<Service>,
    pub config: Option<ConfigScaffold>,
    #[serde(default)]
    pub post_install: Vec<String>,
    /// License artifact filename (e.g. "LICENSE"), installed to
    /// `$prefix/share/licenses/<name>/LICENSE` (`~/.local/share/...` by
    /// default): the bakery equivalent of a PKGBUILD's `package()` step.
    #[serde(default)]
    pub license_file: Option<String>,
    #[serde(default)]
    pub license_file_sha256: Option<String>,
    /// Desktop entry artifact filename (e.g. "breadhelp.desktop"),
    /// installed to `$prefix/share/applications/<name>.desktop` so the
    /// app shows up in any XDG-compliant launcher.
    #[serde(default)]
    pub desktop_file: Option<String>,
    #[serde(default)]
    pub desktop_file_sha256: Option<String>,
    /// Data archive artifact filename (e.g. "content.tar.gz"), a `.tar.gz`
    /// in the release dir, extracted to `$prefix/share/<name>/` on
    /// install. For arbitrary data a package needs at runtime beyond a
    /// config example (e.g. breadhelp's guide content), where a single
    /// downloadable file + `tar` extraction is simpler than teaching
    /// bakery to mirror a whole directory tree file-by-file.
    #[serde(default)]
    pub data_archive: Option<String>,
    #[serde(default)]
    pub data_archive_sha256: Option<String>,
}

impl Package {
    /// Returns `(primary_url, github_url)` for any artifact filename in this
    /// package's release directory. Derived by stripping the filename from the
    /// first binary's URLs.
    pub fn artifact_urls(&self, filename: &str) -> Option<(String, String)> {
        let first = self.binaries.first()?;
        let dl_base = first.dl_url.rsplit_once('/')?.0;
        let gh_base = first.github_url.rsplit_once('/')?.0;
        Some((
            format!("{dl_base}/{filename}"),
            format!("{gh_base}/{filename}"),
        ))
    }
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct Index {
    pub version: String,
    pub packages: std::collections::HashMap<String, Package>,
}

impl Index {
    pub fn get(&self, name: &str) -> Option<&Package> {
        self.packages.get(name)
    }

    #[allow(dead_code)]
    pub fn all(&self) -> impl Iterator<Item = &Package> {
        self.packages.values()
    }
}

/// Dry runs use only the signed cache and never refresh it.
pub fn plan_index(track: Track, dry_run: bool) -> Result<Index> {
    if !dry_run {
        return load(true, track);
    }
    let cache = cache_path(track);
    read_and_verify_cache(&cache, &sig_cache_path(&cache), track)
        .context("dry-run requires a signed cached index; run bakery list to refresh it")
}

/// If refresh fails, only an independently verified cache is usable.
pub fn load(force_refresh: bool, track: Track) -> Result<Index> {
    let cache_path = cache_path(track);
    let sig_cache_path = sig_cache_path(&cache_path);

    if !force_refresh && cache_is_fresh(&cache_path) {
        match read_and_verify_cache(&cache_path, &sig_cache_path, track) {
            Ok(index) => return Ok(index),
            Err(err) => {
                eprintln!(
                    "  warning: cached index.json failed verification ({err:#}), re-fetching…"
                );
            }
        }
    }

    match fetch_and_cache(&cache_path, &sig_cache_path, track) {
        Ok(index) => Ok(index),
        Err(fetch_err) => {
            // A network error shouldn't be a hard failure when a valid
            // signed cache is sitting right there on disk, even if it's
            // stale (or freshness was never checked because force_refresh
            // was set); fall back to it rather than bricking the CLI.
            match read_and_verify_cache(&cache_path, &sig_cache_path, track) {
                Ok(index) => {
                    eprintln!(
                        "  warning: could not refresh {track} index ({fetch_err:#}), \
                         using possibly-stale cached index"
                    );
                    Ok(index)
                }
                Err(_) => Err(fetch_err),
            }
        }
    }
}

fn read_and_verify_cache(cache_path: &Path, sig_cache_path: &Path, track: Track) -> Result<Index> {
    let bytes = std::fs::read(cache_path).context("reading cached index")?;
    let sig_text = std::fs::read_to_string(sig_cache_path)
        .context("reading cached index.json.minisig (cache predates signing support)")?;
    verify_index_signature(&bytes, &sig_text)
        .with_context(|| format!("cached {track} index failed signature verification"))?;
    serde_json::from_slice(&bytes).context("parsing cached index")
}

fn cache_is_fresh(path: &Path) -> bool {
    std::fs::metadata(path)
        .and_then(|m| m.modified())
        .map(|t| SystemTime::now().duration_since(t).unwrap_or(CACHE_MAX_AGE) < CACHE_MAX_AGE)
        .unwrap_or(false)
}

fn fetch_verified_index(index_url: &str) -> Result<(Vec<u8>, String, Index)> {
    let bytes = fetch_bytes(index_url)?;
    let sig_text = fetch_text(&sig_url(index_url)).context(
        "fetching index.json.minisig: the index must be signed before it can be trusted",
    )?;
    verify_index_signature(&bytes, &sig_text)
        .context("freshly fetched index failed signature verification")?;
    let index = serde_json::from_slice(&bytes).context("parsing index.json")?;
    Ok((bytes, sig_text, index))
}

fn fetch_index_from_sources<F>(
    urls: &[String],
    mut fetch: F,
) -> std::result::Result<(Vec<u8>, String, Index), String>
where
    F: FnMut(&str) -> Result<(Vec<u8>, String, Index)>,
{
    let mut failures = Vec::new();
    for url in urls {
        match fetch(url) {
            Ok(result) => return Ok(result),
            Err(err) => {
                if urls.len() > 1 {
                    eprintln!(
                        "  warning: could not use index source {url} ({err:#}), trying the next source"
                    );
                }
                failures.push(format!("{url}: {err:#}"));
            }
        }
    }
    Err(failures.join("; "))
}

fn fetch_and_cache(cache_path: &Path, sig_cache_path: &Path, track: Track) -> Result<Index> {
    let urls = index_urls(track);
    match fetch_index_from_sources(&urls, fetch_verified_index) {
        Ok((bytes, sig_text, index)) => {
            bread_utils::atomic::write_atomic_bytes(cache_path, &bytes, None)
                .with_context(|| format!("writing cached {track} index"))?;
            bread_utils::atomic::write_atomic_bytes(sig_cache_path, sig_text.as_bytes(), None)
                .with_context(|| format!("writing cached {track} index signature"))?;
            Ok(index)
        }
        Err(detail) => {
            if track == Track::Stable {
                bail!("fetching stable index failed from all sources ({detail})")
            } else {
                bail!(
                    "fetching {track} index: has a {track} build been published yet? \
                     run 'bakery track set stable' to switch back ({detail})"
                )
            }
        }
    }
}

fn sig_cache_path(cache_path: &Path) -> PathBuf {
    let mut name = cache_path.file_name().unwrap_or_default().to_os_string();
    name.push(".minisig");
    cache_path.with_file_name(name)
}

fn fetch_text(url: &str) -> Result<String> {
    let bytes = fetch_bytes(url)?;
    String::from_utf8(bytes).context("response is not valid UTF-8")
}

/// Cache filename for `track`. `Stable` keeps the pre-track filename
/// (`index.json`) so an existing warm cache survives an upgrade to a
/// track-aware bakery; `Beta`/`Dev` get their own sibling files so switching
/// tracks doesn't clobber each other's cache.
pub fn cache_path(track: Track) -> PathBuf {
    let file_name = match track {
        Track::Stable => "index.json".to_string(),
        Track::Beta | Track::Dev => format!("index-{}.json", track.as_str()),
    };
    dirs::cache_dir()
        .unwrap_or_else(|| PathBuf::from("~/.cache"))
        .join("bakery")
        .join(file_name)
}

/// Both sources must match the same signed manifest digest.
pub fn fetch_binary(primary_url: &str, fallback_url: &str, expected: &str) -> Result<Vec<u8>> {
    anyhow::ensure!(!expected.is_empty(), "missing sha256 for artifact");
    let verified = |url: &str| -> Result<Vec<u8>> {
        let bytes = fetch_bytes(url)?;
        crate::download::verify_sha256(&bytes, expected)?;
        Ok(bytes)
    };
    match verified(primary_url) {
        Ok(bytes) => Ok(bytes),
        Err(e) if primary_url == fallback_url || fallback_url.is_empty() => Err(e),
        Err(primary_err) => {
            eprintln!(
                "  {}",
                crate::ui::note(&format!(
                    "primary URL failed ({primary_err:#}), trying GitHub fallback…"
                ))
            );
            verified(fallback_url).with_context(|| {
                format!(
                    "primary source failed ({primary_err:#}), and the GitHub fallback also failed"
                )
            })
        }
    }
}

/// Comfortably above any real bakery artifact: caps how much of a response
/// gets buffered into memory before any trust check runs on it.
const MAX_RESPONSE_BYTES: u64 = 256 * 1024 * 1024;

/// How often (at most) the `\r`-overwritten progress line refreshes: a
/// LAN-speed download can push way more than one chunk per 100ms, and
/// printing on every chunk would flood the terminal instead of reassuring it.
const PROGRESS_THROTTLE: Duration = Duration::from_millis(100);
const CHUNK_SIZE: usize = 64 * 1024;

/// Build the trust store for bakery's HTTPS client: the bundled Mozilla
/// roots (`webpki-roots`, the same set ureq uses by default) plus every
/// parsable root from the operating system trust store
/// (`rustls-native-certs`).
///
/// This is deliberately not ureq's `native-certs` feature: in ureq 2.12
/// that feature makes rustls replace the bundled roots with the system
/// store instead of adding to them (its `root_certs()` in rtls.rs starts
/// from an empty store when the feature is enabled, and only uses the
/// bundled roots when it is not). On a system with an empty or missing
/// native store that would break all TLS. Combining both sets here keeps
/// the bundled fallback, so verification keeps working with no system
/// store, and also trusts locally installed interception or enterprise
/// CAs that curl and the browser already accept. TLS verification stays
/// enabled either way (BSSS-001).
fn combined_root_store(
    native_certs: impl IntoIterator<Item = rustls::pki_types::CertificateDer<'static>>,
) -> rustls::RootCertStore {
    let mut roots = rustls::RootCertStore {
        roots: webpki_roots::TLS_SERVER_ROOTS.to_vec(),
    };
    let (valid, invalid) = roots.add_parsable_certificates(native_certs);
    if valid == 0 && invalid > 0 {
        eprintln!(
            "  warning: no parsable certificates in the system trust store, \
             using bundled roots only"
        );
    }
    roots
}

/// The shared HTTPS agent for all bakery fetches, verifying against
/// [`combined_root_store`]. Built once per process: loading the system
/// store reads and parses a few hundred certificates from disk.
fn http_agent() -> ureq::Agent {
    static AGENT: std::sync::OnceLock<ureq::Agent> = std::sync::OnceLock::new();
    AGENT
        .get_or_init(|| {
            let native_certs = match rustls_native_certs::load_native_certs() {
                Ok(certs) => certs,
                Err(err) => {
                    eprintln!(
                        "  warning: could not load the system trust store ({err}), \
                         using bundled roots only"
                    );
                    Vec::new()
                }
            };
            // Mirror ureq's own default rustls config (ring provider,
            // TLS 1.2 and 1.3, no client auth) with our combined roots,
            // since ureq's `native-certs` feature would replace the
            // bundled roots rather than add to them.
            let tls_config = rustls::ClientConfig::builder_with_provider(
                rustls::crypto::ring::default_provider().into(),
            )
            .with_protocol_versions(&[&rustls::version::TLS12, &rustls::version::TLS13])
            .expect("the ring provider supports TLS 1.2 and 1.3")
            .with_root_certificates(combined_root_store(native_certs))
            .with_no_client_auth();
            ureq::builder()
                .timeout_connect(std::time::Duration::from_secs(10))
                .timeout_read(if cfg!(test) {
                    std::time::Duration::from_millis(500)
                } else {
                    std::time::Duration::from_secs(30)
                })
                .timeout_write(std::time::Duration::from_secs(30))
                .tls_config(std::sync::Arc::new(tls_config))
                .build()
        })
        .clone()
}

#[test]
fn silent_server_times_out() {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    std::thread::spawn(move || {
        let _connection = listener.accept().unwrap();
        std::thread::sleep(std::time::Duration::from_secs(5));
    });
    let start = std::time::Instant::now();
    let error = fetch_bytes(&format!("http://{addr}/")).unwrap_err();
    assert!(start.elapsed().as_secs() < 4, "{error:#}");
}

fn fetch_bytes(url: &str) -> Result<Vec<u8>> {
    use std::io::{IsTerminal, Read};
    // Keep the ureq error (and its rustls source, e.g. UnknownIssuer)
    // in the anyhow chain instead of flattening it to a string, so
    // callers printing the chain with `{err:#}` show the real cause.
    let resp = http_agent().get(url).call().map_err(anyhow::Error::from)?;
    let status = resp.status();
    if status != 200 {
        bail!("HTTP {status} from {url}");
    }

    // Progress feedback only when there's a Content-Length to show progress
    // against and stderr is an actual terminal: a multi-MB binary with no
    // feedback at all looks like a hang, but piped/CI output shouldn't get
    // `\r` noise. A manual chunked read loop (instead of one `read_to_end`)
    // is what makes printing partway through the download possible, without
    // pulling in a progress-bar crate for what's meant to just be reassurance.
    let content_length: Option<u64> = resp.header("Content-Length").and_then(|v| v.parse().ok());
    // Progress is reassurance for multi-MB binaries. A 4 KB index fetch
    // drawing a 100% / 0.0 MB bar is noise, not feedback.
    const MIN_PROGRESS_BYTES: u64 = 256 * 1024;
    let show_progress =
        content_length.is_some_and(|n| n >= MIN_PROGRESS_BYTES) && std::io::stderr().is_terminal();

    let mut buf = Vec::new();
    let mut reader = resp.into_reader();
    let mut chunk = [0u8; CHUNK_SIZE];
    let mut last_print = std::time::Instant::now();
    loop {
        let n = reader.read(&mut chunk).context("reading response")?;
        if n == 0 {
            break;
        }
        buf.extend_from_slice(&chunk[..n]);
        if buf.len() as u64 > MAX_RESPONSE_BYTES {
            bail!("response from {url} exceeds the {MAX_RESPONSE_BYTES}-byte limit");
        }
        if show_progress && last_print.elapsed() >= PROGRESS_THROTTLE {
            crate::ui::print_progress(buf.len() as u64, content_length.unwrap());
            last_print = std::time::Instant::now();
        }
    }
    if show_progress {
        crate::ui::print_progress(buf.len() as u64, content_length.unwrap());
        crate::ui::finish_progress();
    }
    Ok(buf)
}

#[cfg(test)]
mod tests {
    use super::*;

    // A throwaway test-only minisign keypair, generated solely to produce
    // these fixtures (`minisign -G` then `minisign -S`). It has no
    // relationship to the real bakery signing key (PUBKEY above) and the
    // matching secret key was discarded; these are just fixed vectors to
    // exercise the verification code path deterministically.
    const TEST_PUBKEY: &str = "RWQTYQi9Fe4trQDQmbb9txWDxzUIPYs57J//A5wG9BHcZXgC8YP0Cf59";
    const TEST_DATA: &[u8] = b"{\"hello\":\"world\"}\n";
    const TEST_SIG: &str = "untrusted comment: signature from minisign secret key\n\
RUQTYQi9Fe4trXY/WBxk++476WhTqtVd3hlNWQj5h5DF8keP8sEJn22LDG2hloNgJesXt6HsTQs9uktayRVp/HB4XfC6e+rhYAs=\n\
trusted comment: timestamp:1784230084\tfile:test-data.json\thashed\n\
znmVfINB4jFDR2a4wuY8rOKlUBeSDOFjMkHYDXV3vxvAjK+r4V12ae9ZRQkfVtQ1YIEmFXbnJfbxywg+NR/1AA==\n";

    #[test]
    fn valid_signature_verifies() {
        verify_against_key(TEST_DATA, TEST_SIG, TEST_PUBKEY)
            .expect("known-good signature must verify");
    }

    #[test]
    fn tampered_bytes_fail_verification() {
        let tampered = b"{\"hello\":\"world!\"}\n".to_vec();
        assert!(verify_against_key(&tampered, TEST_SIG, TEST_PUBKEY).is_err());
    }

    #[test]
    fn wrong_key_fails_verification() {
        // PUBKEY is the real production key; unrelated to the throwaway
        // TEST_PUBKEY the fixture was signed with, so it must not verify.
        assert!(verify_against_key(TEST_DATA, TEST_SIG, PUBKEY).is_err());
    }

    #[test]
    fn malformed_signature_text_errors_cleanly() {
        assert!(verify_against_key(TEST_DATA, "not a real signature", TEST_PUBKEY).is_err());
    }

    #[test]
    fn production_pubkey_constant_is_well_formed() {
        // Guards against a future typo/truncation in the hardcoded PUBKEY:
        // it must at least parse as a valid minisign public key.
        PublicKey::from_base64(PUBKEY).expect("PUBKEY must be a valid minisign public key");
    }

    #[test]
    fn stable_cache_path_matches_pre_track_filename() {
        // Must stay exactly "index.json" so an existing warm cache from a
        // pre-track bakery binary is still used after an upgrade.
        assert_eq!(cache_path(Track::Stable).file_name().unwrap(), "index.json");
    }

    #[test]
    fn stable_sources_fall_back_when_primary_fails() {
        let urls = index_urls_with(Track::Stable, None);
        let payload = br#"{"version":"1","packages":{}}"#;
        let mut calls = Vec::new();
        let result = fetch_index_from_sources(&urls, |url| {
            calls.push(url.to_string());
            if url.contains("github.io") {
                anyhow::bail!("HTTP 404");
            }
            let index: Index = serde_json::from_slice(payload).unwrap();
            Ok((payload.to_vec(), "signature".to_string(), index))
        });
        let (_, _, index) = result.expect("dl fallback must succeed");
        assert!(index.packages.is_empty());
        assert_eq!(calls.len(), 2);
        assert!(calls[0].contains("breadway.github.io"));
        assert!(calls[1].contains("dl.breadway.dev"));
    }

    #[test]
    fn index_sources_report_all_failures() {
        let urls = index_urls_with(Track::Stable, None);
        let error = fetch_index_from_sources(&urls, |url| -> Result<(Vec<u8>, String, Index)> {
            anyhow::bail!("failed source {url}")
        })
        .unwrap_err();
        assert!(error.contains("breadway.github.io"));
        assert!(error.contains("dl.breadway.dev"));
        assert!(error.contains("failed source"));
    }

    #[test]
    fn beta_and_dev_cache_paths_are_distinct_siblings() {
        let stable = cache_path(Track::Stable);
        let beta = cache_path(Track::Beta);
        let dev = cache_path(Track::Dev);
        assert_ne!(stable, beta);
        assert_ne!(stable, dev);
        assert_ne!(beta, dev);
        assert_eq!(beta.parent(), stable.parent());
        assert_eq!(dev.parent(), stable.parent());
    }

    #[test]
    fn stable_index_prefers_github_pages_and_keeps_dl_fallback() {
        assert_eq!(
            index_urls_with(Track::Stable, None),
            vec![
                format!("{GITHUB_INDEX_BASE_URL}/index.json"),
                format!("{DEFAULT_BASE_URL}/index.json"),
            ]
        );
    }

    #[test]
    fn stable_index_override_uses_only_the_override() {
        assert_eq!(
            index_urls_with(Track::Stable, Some("http://127.0.0.1:8000")),
            vec!["http://127.0.0.1:8000/index.json".to_string()]
        );
    }

    #[test]
    fn beta_and_dev_prefer_github_pages_and_keep_dl_fallback() {
        assert_eq!(
            index_urls_with(Track::Beta, None),
            vec![
                format!("{GITHUB_INDEX_BASE_URL}/beta/index.json"),
                format!("{DEFAULT_BASE_URL}/beta/index.json"),
            ]
        );
        assert_eq!(
            index_urls_with(Track::Dev, None),
            vec![
                format!("{GITHUB_INDEX_BASE_URL}/dev/index.json"),
                format!("{DEFAULT_BASE_URL}/dev/index.json"),
            ]
        );
    }

    fn minimal_package_json() -> &'static str {
        r#"{
            "name": "breadhelp",
            "description": "test",
            "version": "1.0.0",
            "binaries": [],
            "config": null
        }"#
    }

    #[test]
    fn license_and_desktop_fields_default_to_none_on_old_shape_json() {
        // Simulates an index.json produced before license_file/desktop_file
        // existed; must not fail to parse.
        let pkg: Package = serde_json::from_str(minimal_package_json()).unwrap();
        assert!(pkg.license_file.is_none());
        assert!(pkg.license_file_sha256.is_none());
        assert!(pkg.desktop_file.is_none());
        assert!(pkg.desktop_file_sha256.is_none());
    }

    #[test]
    fn license_and_desktop_fields_roundtrip() {
        let mut pkg: Package = serde_json::from_str(minimal_package_json()).unwrap();
        pkg.license_file = Some("LICENSE".to_string());
        pkg.license_file_sha256 = Some("abc123".to_string());
        pkg.desktop_file = Some("breadhelp.desktop".to_string());
        pkg.desktop_file_sha256 = Some("def456".to_string());

        let json = serde_json::to_string(&pkg).unwrap();
        let restored: Package = serde_json::from_str(&json).unwrap();
        assert_eq!(restored.license_file.as_deref(), Some("LICENSE"));
        assert_eq!(restored.license_file_sha256.as_deref(), Some("abc123"));
        assert_eq!(restored.desktop_file.as_deref(), Some("breadhelp.desktop"));
        assert_eq!(restored.desktop_file_sha256.as_deref(), Some("def456"));
    }

    #[test]
    fn combined_root_store_keeps_bundled_roots_with_empty_native_store() {
        // Regression guard for ECO-127: dropping the bundled roots when
        // the system store is empty (what ureq's `native-certs` feature
        // does) would break all TLS on such systems.
        let store = combined_root_store(std::iter::empty());
        assert_eq!(store.len(), webpki_roots::TLS_SERVER_ROOTS.len());
        assert!(!store.is_empty());
    }

    #[test]
    fn combined_root_store_adds_native_certs_on_top_of_bundled_roots() {
        let native_certs = match rustls_native_certs::load_native_certs() {
            Ok(certs) if !certs.is_empty() => certs,
            // No usable system store on this host: nothing to combine.
            _ => return,
        };
        // Count how many native certs parse into trust anchors alone.
        let mut native_only = rustls::RootCertStore::empty();
        let (native_valid, _) = native_only.add_parsable_certificates(native_certs.iter().cloned());
        if native_valid == 0 {
            return;
        }
        let combined = combined_root_store(native_certs);
        assert_eq!(
            combined.len(),
            webpki_roots::TLS_SERVER_ROOTS.len() + native_valid,
            "combined store must hold the bundled roots plus the parsable native certs"
        );
    }
}
